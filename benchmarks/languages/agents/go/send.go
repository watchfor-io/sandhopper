//go:build linux

package main

import (
	"bytes"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"net"
	"runtime"
	"strconv"
	"strings"
	"time"
)

const gcPercent = 50

type sender struct {
	conn     *tls.Conn
	used     bool // an answer already came over this connection
	kept     [][]byte
	accepted bool
	backoff  time.Duration
	wait     time.Duration // > 0: a push failed, the next try is at retryAt
	retryAt  time.Time
	req      []byte
	in       [8192]byte
}

func (s *sender) keep(b []byte) {
	if len(s.kept) == 20 {
		s.kept = append(s.kept[:0], s.kept[1:]...)
	}
	s.kept = append(s.kept, b)
}
func (s *sender) drop() { // without a word: after a restore the peer has forgotten us
	if s.conn != nil {
		s.conn.NetConn().Close()
		s.conn = nil
	}
}
func (s *sender) close() {
	if s.conn != nil {
		_ = s.conn.SetDeadline(time.Now().Add(time.Second))
		_ = s.conn.Close()
		s.conn = nil
	}
}

func (s *sender) request(why string) []byte {
	n := 0
	for _, k := range s.kept {
		n += len(k) + 1
	}
	head := `{"v":1,"agent":"lab-go","host":{"id":"` + id + `","name":"sandbox-` + id + `","tags":{"kind":"sandbox"`
	if parent != "" {
		head += `,"restored_from":"` + parent + `"`
	}
	if why != "" {
		head += `,"why":"` + why + `"`
	}
	head += `},"arch":"` + runtime.GOARCH + `"},"samples":[`
	h := "POST /v1/agent/metrics HTTP/1.1\r\nHost: " + host + "\r\nAuthorization: Bearer " + token +
		"\r\nContent-Type: application/json\r\nUser-Agent: watchfor-sandbox/go\r\nContent-Length: " + strconv.Itoa(len(head)+n-1+2) + "\r\n\r\n"
	if cap(s.req) < len(h)+len(head)+n+2 {
		s.req = make([]byte, 0, len(h)+len(head)+n+2)
	}
	b := append(append(s.req[:0], h...), head...)
	for i, k := range s.kept {
		if i > 0 {
			b = append(b, ',')
		}
		b = append(b, k...)
	}
	return append(b, "]}"...)
}

func (s *sender) push(why string, limit time.Duration) bool {
	if len(s.kept) == 0 {
		s.wait = 0
		return false
	}
	body := s.request(why)
	again := s.used && s.conn != nil && why != "end"
	code, err := s.send(body, time.Now().Add(limit))
	if err != nil && again {
		code, err = s.send(body, time.Now().Add(limit))
	}
	if err == nil && code/100 == 2 {
		s.kept, s.backoff, s.wait = s.kept[:0], 0, 0
		if !s.accepted {
			s.accepted = true
			say("batch accepted " + strconv.FormatFloat(float64(time.Since(began).Microseconds())/1000, 'f', 2, 64) + " ms after the start")
		}
		return true
	}
	if err == nil {
		err = errors.New("answered " + strconv.Itoa(code))
		if code == 400 || code == 413 || code == 422 {
			s.kept = s.kept[:0]
		}
	}
	say("not sent: " + err.Error())
	s.backoff = min(max(s.backoff*2, time.Second), backoffMax)
	var r [1]byte
	_, _ = rand.Read(r[:])
	s.wait = s.backoff*4/5 + s.backoff*2/5*time.Duration(r[0])/255
	s.retryAt = time.Now().Add(s.wait)
	return false
}

func (s *sender) send(req []byte, deadline time.Time) (code int, err error) {
	defer func() {
		if err != nil || code/100 != 2 {
			s.drop()
		}
	}()
	if s.conn == nil {
		roots := x509.NewCertPool()
		if !roots.AppendCertsFromPEM(builtinCA) {
			return 0, errors.New("no CA certificate")
		}
		c, err := (&net.Dialer{Deadline: deadline}).Dial("tcp", addr)
		if err != nil {
			return 0, err
		}
		s.used = false
		s.conn = tls.Client(c, &tls.Config{MinVersion: tls.VersionTLS13, ServerName: host, RootCAs: roots, SessionTicketsDisabled: true,
			CurvePreferences: []tls.CurveID{tls.X25519, tls.CurveP256}, DynamicRecordSizingDisabled: true})
	}
	_ = s.conn.SetDeadline(deadline)
	if _, err := s.conn.Write(req); err != nil { // the first write does the handshake
		return 0, err
	}
	n, end := 0, -1
	for end < 0 {
		if n == len(s.in) {
			return 0, errors.New("answer too long")
		}
		k, err := s.conn.Read(s.in[n:])
		if err != nil {
			return 0, err
		}
		n += k
		end = bytes.Index(s.in[:n], []byte("\r\n\r\n"))
	}
	h := string(s.in[:end+2])
	if len(h) < 14 || h[:7] != "HTTP/1." || h[8] != ' ' || (h[12] != ' ' && h[12] != '\r') {
		return 0, errors.New("not HTTP")
	}
	if code, err = strconv.Atoi(h[9:12]); err != nil || code < 100 {
		return 0, errors.New("not HTTP")
	}
	left, closing := -1, false
	for _, l := range strings.Split(h, "\r\n")[1:] {
		k, v, _ := strings.Cut(l, ":")
		v = strings.TrimSpace(v)
		switch {
		case strings.EqualFold(k, "content-length"):
			if left, err = strconv.Atoi(v); err != nil || left < 0 || left > 64<<10 {
				return 0, errors.New("bad Content-Length")
			}
		case strings.EqualFold(k, "connection") && strings.EqualFold(v, "close"), strings.EqualFold(k, "transfer-encoding"):
			closing = true
		}
	}
	if left >= 0 && !closing {
		for left -= n - end - 4; left > 0; left -= n {
			if n, err = s.conn.Read(s.in[:min(left, len(s.in))]); err != nil {
				return 0, err
			}
		}
	}
	s.used = true
	if left != 0 || closing {
		s.close()
	}
	return code, nil
}
