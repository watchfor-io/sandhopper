package main

// The other side: a CA made on the spot and an HTTPS server that remembers everything and can misbehave on demand.

import (
	"bufio"
	"bytes"
	"context"
	"crypto"
	"crypto/ecdsa"
	"crypto/elliptic"
	crand "crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/json"
	"encoding/pem"
	"io"
	"math/big"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const name = "ingest.lab"

type cert struct {
	crt *x509.Certificate
	key crypto.Signer
	der []byte
}

var serial atomic.Int64

func init() { serial.Store(time.Now().UnixNano()) }

func ec(c elliptic.Curve) crypto.Signer { return must2(ecdsa.GenerateKey(c, crand.Reader)) }

// issue makes a certificate; by == nil: self-signed.
func issue(by *cert, cn string, isCA bool, key crypto.Signer, from, to time.Time) *cert {
	t := &x509.Certificate{SerialNumber: big.NewInt(serial.Add(1)), Subject: pkix.Name{CommonName: cn}, NotBefore: from, NotAfter: to, BasicConstraintsValid: true, IsCA: isCA, KeyUsage: x509.KeyUsageDigitalSignature}
	if isCA {
		t.KeyUsage = x509.KeyUsageCertSign
	} else {
		t.DNSNames, t.ExtKeyUsage = []string{cn}, []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth}
	}
	parent, signer := t, key
	if by != nil {
		parent, signer = by.crt, by.key
	}
	der := must2(x509.CreateCertificate(crand.Reader, t, parent, key.Public(), signer))
	return &cert{must2(x509.ParseCertificate(der)), key, der}
}

func chain(leaf *cert, rest ...*cert) tls.Certificate {
	c := tls.Certificate{Certificate: [][]byte{leaf.der}, PrivateKey: leaf.key}
	for _, r := range rest {
		c.Certificate = append(c.Certificate, r.der)
	}
	return c
}

func init() {
	commands["ca"] = func([]string) { // a private CA for this run; the agents are built with its certificate inside
		dir := filepath.Join(out, "pki")
		must(os.MkdirAll(dir, 0o700))
		ca := issue(nil, "bench CA", true, ec(elliptic.P256()), time.Now().Add(-time.Hour), time.Now().Add(30*24*time.Hour))
		must(os.WriteFile(dir+"/ca.pem", pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: ca.der}), 0o644))
		must(os.WriteFile(dir+"/ca.key", pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: must2(x509.MarshalPKCS8PrivateKey(ca.key))}), 0o600))
	}
}

var theCA = sync.OnceValue(func() *cert {
	kp := must2(tls.LoadX509KeyPair(filepath.Join(out, "pki/ca.pem"), filepath.Join(out, "pki/ca.key")))
	return &cert{must2(x509.ParseCertificate(kp.Certificate[0])), kp.PrivateKey.(crypto.Signer), kp.Certificate[0]}
})

func goodCert() tls.Certificate {
	return chain(issue(theCA(), name, false, ec(elliptic.P256()), time.Now().Add(-time.Hour), time.Now().Add(24*time.Hour)))
}

// ---- what an agent sends -------------------------------------------------------

type sample struct {
	T int64             `json:"t"`
	M string            `json:"m"`
	V json.Number       `json:"v"`
	L map[string]string `json:"l"`
}
type body struct {
	V     int    `json:"v"`
	Agent string `json:"agent"`
	Host  struct {
		ID   string            `json:"id"`
		Name string            `json:"name"`
		Tags map[string]string `json:"tags"`
		Arch string            `json:"arch"`
	} `json:"host"`
	Samples []sample `json:"samples"`
}

func (b *body) all(metric string) (r []sample) {
	for _, s := range b.Samples {
		if s.M == metric {
			r = append(r, s)
		}
	}
	return
}
func (b *body) get(metric string) float64 {
	v := -1.0
	for _, s := range b.all(metric) {
		v, _ = s.V.Float64()
	}
	return v
}
func (b *body) times() (r []int64) { // one per batch
	for _, s := range b.all("sys.uptime_s") {
		r = append(r, s.T)
	}
	return
}

type request struct {
	at     time.Time
	conn   int
	from   string
	tls    string
	header http.Header
	raw    []byte
	body   body
	err    error
}

// ---- the server ------------------------------------------------------------------

const ok200 = "HTTP/1.1 200 OK\r\nDate: Thu, 24 Dec 2026 12:00:00 GMT\r\nContent-Type: application/json\r\nContent-Length: 14\r\n\r\n{\"accepted\":1}"

type server struct {
	l      net.Listener
	conf   *tls.Config
	mu     sync.Mutex
	reqs   []*request
	conns  map[net.Conn]bool
	nconns int
	ended  int                            // connections that ended with a TLS close_notify
	cut    int                            // connections that ended without one
	answer func(i int, r *request) string // the raw answer to request i; "" closes the connection
	first  func(c net.Conn, k int) bool   // sees connection k before TLS; true: handled
	after  func(t *tls.Conn, r *request)  // instead of an answer
	seen   func(r *request)               // called for every request
}

func listen(addr string) *server {
	s := &server{conf: &tls.Config{Certificates: []tls.Certificate{goodCert()}, MinVersion: tls.VersionTLS13, CurvePreferences: []tls.CurveID{tls.X25519, tls.CurveP256}}, conns: map[net.Conn]bool{}}
	s.up(addr)
	return s
}
func (s *server) up(addr string) {
	lc := net.ListenConfig{}
	lc.SetMultipathTCP(false)
	l, err := lc.Listen(context.Background(), "tcp", addr)
	must(err)
	s.l = l
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			s.mu.Lock()
			k := s.nconns
			s.nconns++
			s.conns[c] = true
			first := s.first
			s.mu.Unlock()
			go func() {
				if first == nil || !first(c, k) {
					s.serve(c, k)
				}
				c.Close()
				s.mu.Lock()
				delete(s.conns, c)
				s.mu.Unlock()
			}()
		}
	}()
}
func (s *server) addr() string { return s.l.Addr().String() }

// down closes the door; reset: and every open connection, without a goodbye.
func (s *server) down(reset bool) {
	s.l.Close()
	if reset {
		s.reset()
	}
}
func (s *server) reset() {
	s.mu.Lock()
	defer s.mu.Unlock()
	for c := range s.conns {
		_ = c.(*net.TCPConn).SetLinger(0)
		c.Close()
	}
}

func (s *server) serve(c net.Conn, k int) {
	t := tls.Server(c, s.conf)
	_ = t.SetDeadline(time.Now().Add(10 * time.Second))
	if t.Handshake() != nil {
		return
	}
	_ = t.SetDeadline(time.Time{})
	st := t.ConnectionState()
	facts := tls.VersionName(st.Version) + " " + tls.CipherSuiteName(st.CipherSuite) + " " + st.CurveID.String()
	br := bufio.NewReaderSize(t, 128<<10)
	for {
		h, err := http.ReadRequest(br)
		if err != nil {
			s.mu.Lock()
			if err == io.EOF {
				s.ended++
			} else {
				s.cut++
			}
			s.mu.Unlock()
			return
		}
		raw, err := io.ReadAll(h.Body)
		r := &request{at: time.Now(), conn: k, from: c.RemoteAddr().String(), tls: facts, header: h.Header, raw: raw, err: err}
		h.Header.Set("Host", h.Host)
		h.Header.Set(":request", h.Method+" "+h.URL.Path+" "+h.Proto)
		if err == nil {
			d := json.NewDecoder(bytes.NewReader(raw))
			r.err = d.Decode(&r.body)
		}
		s.mu.Lock()
		i := len(s.reqs)
		s.reqs = append(s.reqs, r)
		a, after, seen := ok200, s.after, s.seen
		if s.answer != nil {
			a = s.answer(i, r)
		}
		s.mu.Unlock()
		if seen != nil {
			seen(r)
		}
		if after != nil {
			after(t, r)
			return
		}
		if a == "" {
			return
		}
		if _, err := io.WriteString(t, a); err != nil || strings.Contains(a, "Connection: close") {
			return
		}
	}
}

func (s *server) requests() []*request {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]*request(nil), s.reqs...)
}

// wait for n requests, at most d.
func (s *server) wait(n int, d time.Duration) []*request {
	for t := time.Now(); time.Since(t) < d; time.Sleep(5 * time.Millisecond) {
		if r := s.requests(); len(r) >= n {
			return r
		}
	}
	return s.requests()
}
func (s *server) set(f func()) { s.mu.Lock(); f(); s.mu.Unlock() }

func init() {
	commands["serve"] = func(a []string) { // the ingest alone, for scripts
		s := listen(a[0])
		s.seen = func(r *request) {
			println(r.tls, r.header.Get("User-Agent"), r.body.Host.Arch, len(r.raw), len(r.body.Samples))
		}
		select {}
	}
}
