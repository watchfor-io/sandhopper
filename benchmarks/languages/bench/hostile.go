package main

// A server that wants to break its client: 25 kinds of bad answers in a fixed order, then servers that say nothing.

import (
	"crypto/tls"
	"errors"
	"fmt"
	"io"
	"math/rand/v2"
	"net"
	"os"
	"regexp"
	"strconv"
	"strings"
	"sync/atomic"
	"time"
)

type memory struct{ rss, pss, dirty, fds float64 }

func memoryOf(pid int) (m memory) {
	b, _ := os.ReadFile(fmt.Sprintf("/proc/%d/smaps_rollup", pid))
	kb := func(k string) float64 {
		x := regexp.MustCompile(`(?m)^` + k + `:\s+(\d+)`).FindSubmatch(b)
		if x == nil {
			return -1
		}
		v, _ := strconv.ParseFloat(string(x[1]), 64)
		return v
	}
	fds, _ := os.ReadDir(fmt.Sprintf("/proc/%d/fd", pid))
	return memory{kb("Rss"), kb("Pss"), kb("Private_Dirty"), float64(len(fds))}
}

func hostileTest(l string) error {
	s := listen("127.0.0.1:0")
	defer s.down(true)
	a := start(l, s, "WATCHFOR_EVERY_MS=1000", "WATCHFOR_BACKOFF_MAX_MS=20")
	defer a.kill()
	if len(s.wait(4, 10*time.Second)) < 4 {
		return errors.New("did not start: " + a.err.String())
	}
	before := memoryOf(a.cmd.Process.Pid)
	var bad, silent atomic.Int64
	until := func(n *atomic.Int64, want int64, d time.Duration) error {
		for t := time.Now(); n.Load() < want; time.Sleep(10 * time.Millisecond) {
			if _, ok := a.ended(0); ok {
				return fmt.Errorf("DIED after %d hostile answers: %v %s", bad.Load(), a.cmd.ProcessState, a.err.String()[max(0, a.err.Len()-300):])
			}
			if time.Since(t) > d {
				return fmt.Errorf("stuck after %d hostile answers and %d silences", bad.Load(), silent.Load())
			}
		}
		return nil
	}
	s.set(func() {
		s.first = func(c net.Conn, _ int) bool { hostile(c, s.conf, int(bad.Add(1))-1); return true }
	})
	s.reset()
	many := int64(600)
	if n, _ := strconv.Atoi(os.Getenv("HOSTILE")); n > 0 { // a longer run, to tell a leak from a plateau
		many = int64(n)
	}
	for step := min(many, 200); step <= many; step += 200 {
		if err := until(&bad, step, 3*time.Minute); err != nil {
			return err
		}
		if os.Getenv("HOSTILE") != "" {
			fmt.Printf("%s: %d hostile answers, PSS %g kB\n", l, step, memoryOf(a.cmd.Process.Pid).pss)
		}
	}
	after := memoryOf(a.cmd.Process.Pid)
	s.set(func() { s.first = func(net.Conn, int) bool { silent.Add(1); time.Sleep(8 * time.Second); return true } }) // no handshake
	if err := until(&silent, 2, 30*time.Second); err != nil {
		return err
	}
	s.set(func() {
		s.first = nil
		s.after = func(*tls.Conn, *request) { silent.Add(1); time.Sleep(8 * time.Second) } // a request, no answer
	})
	if err := until(&silent, 4, 40*time.Second); err != nil {
		return err
	}
	n := 0
	s.set(func() { s.after = nil; n = len(s.reqs) })
	if len(s.wait(n+4, 20*time.Second)) < n+4 {
		return errors.New("did not come back to a good server")
	}
	end := memoryOf(a.cmd.Process.Pid)
	put("hostile", l, "PSS before (kB)", 1, before.pss)
	put("hostile", l, "PSS after 600 hostile answers (kB)", 1, after.pss)
	put("hostile", l, "PSS at the end (kB)", 1, end.pss)
	put("hostile", l, "RSS at the end (kB)", 1, end.rss)
	if end.fds > before.fds {
		return fmt.Errorf("open files grew from %g to %g", before.fds, end.fds)
	}
	if end.pss > before.pss+512 {
		return fmt.Errorf("memory grew from %g to %g kB", before.pss, end.pss)
	}
	return nil
}

func hostile(c net.Conn, conf *tls.Config, k int) {
	if n, err := strconv.Atoi(os.Getenv("HOSTILE_KIND")); err == nil { // only one kind of answer
		k = k*25 + n
	}
	r := rand.New(rand.NewPCG(uint64(k), 7))
	_ = c.SetDeadline(time.Now().Add(4 * time.Second))
	junk := func(n int) []byte {
		b := make([]byte, n)
		for i := range b {
			b[i] = byte(r.Uint32())
		}
		return b
	}
	raw := make([]byte, 4096)
	hello := func() int { n, _ := c.Read(raw); return n }
	switch kind := k % 25; kind { // before or instead of a handshake
	case 0: // not TLS at all
		hello()
		_, _ = c.Write(junk(1 + r.IntN(3000)))
		return
	case 1: // closed without a word
		return
	case 2: // reset
		_ = c.(*net.TCPConn).SetLinger(0)
		return
	case 3: // a TLS record that promises more than comes
		hello()
		_, _ = c.Write([]byte{22, 3, 3, 0x40, 0x00, 2, 0, 0x3f})
		return
	case 4: // a ServerHello of junk
		hello()
		_, _ = c.Write(append([]byte{22, 3, 3, 0, 126, 2, 0, 0, 122}, junk(122)...))
		return
	case 5: // an alert
		hello()
		_, _ = c.Write([]byte{21, 3, 3, 0, 2, 2, 40})
		return
	case 6: // plain HTTP on the TLS port
		hello()
		_, _ = io.WriteString(c, "HTTP/1.1 400 Bad Request\r\n\r\n")
		return
	case 7, 8: // a real handshake, cut off or changed in the middle
		a, b := net.Pipe()
		go func() { _ = tls.Server(b, conf).Handshake() }()
		n := hello()
		go func() { _, _ = a.Write(raw[:n]) }()
		_ = a.SetDeadline(time.Now().Add(200 * time.Millisecond))
		var o []byte
		buf := make([]byte, 4096)
		for {
			n, err := a.Read(buf)
			o = append(o, buf[:n]...)
			if err != nil {
				break
			}
		}
		if len(o) > 20 {
			if kind == 7 {
				o = o[:20+r.IntN(len(o)-20)]
			} else {
				for range 3 {
					o[r.IntN(len(o))] ^= byte(1 + r.IntN(255))
				}
			}
		}
		_, _ = c.Write(o)
		a.Close()
		b.Close()
		return
	}
	t := tls.Server(c, conf)
	defer t.Close()
	buf := make([]byte, 128<<10)
	for n := 0; !strings.HasSuffix(string(buf[:n]), "]}"); { // the request, to its end
		m, err := t.Read(buf[n:])
		if err != nil {
			return
		}
		n += m
	}
	w := func(s string) { _, _ = io.WriteString(t, s) }
	switch k % 25 {
	case 9:
		_, _ = t.Write(junk(1 + r.IntN(6000)))
	case 10:
		w("HTTP/1.1 200 OK\r\nContent-Le")
	case 11: // headers without an end
		for range 200 {
			w("X-Filler: " + strings.Repeat("a", 90) + "\r\n")
		}
	case 12:
		w("HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999\r\n\r\nabc")
	case 13:
		w("HTTP/1.1 200 OK\r\nContent-Length: -5\r\n\r\nabc")
	case 14:
		w("HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nonly this")
	case 15:
		w("HTTP/1.1 999 What\r\nContent-Length: 0\r\n\r\n")
	case 16:
		w("HTTP/1.1 2x0 OK\r\n\r\n")
	case 17:
		w("HTTP/1.1 503 Busy\r\nContent-Length: 4\r\n\r\nbusy")
	case 18:
		w("HTTP/1.1 200 OK\r\n\x00\x00\x00: \x00\r\nContent-Length: 0x10\r\n\r\n")
	case 19:
		w("\r\n\r\n")
	case 20:
		for _, b := range []byte("HTTP/1.1 500 Slow") {
			_, _ = t.Write([]byte{b})
		}
	case 21: // junk inside the encrypted stream
		_, _ = c.Write(append([]byte{23, 3, 3, 0, 200}, junk(200)...))
	case 22: // a reset in the middle of the answer
		w("HTTP/1.1 500 Oops\r\nContent-Length: 5000\r\n\r\npart")
		_ = c.(*net.TCPConn).SetLinger(0)
	case 23: // a body longer than allowed
		w("HTTP/1.1 500 Big\r\nContent-Length: 70000\r\n\r\n" + strings.Repeat("b", 70000))
	case 24:
		w("HTTP/9")
	}
}
