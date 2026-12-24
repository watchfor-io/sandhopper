//go:build linux

// The sandbox agent in Go. Behaviour: ../../SPEC.md
package main

import (
	"bytes"
	"crypto/rand"
	_ "embed"
	"encoding/hex"
	"net"
	"os"
	"os/signal"
	"runtime"
	"runtime/debug"
	"strconv"
	"strings"
	"syscall"
	"time"
)

//go:embed ca.pem
var builtinCA []byte

var (
	host, port, addr, token, id, parent string
	every, backoffMax                   time.Duration
	check                               bool
	began                               = time.Now()
)

func say(s string) { os.Stderr.WriteString("watchfor-sandbox: " + s + "\n") }
func die(s string) { say(s); os.Exit(2) }

func clean(s string) string { // what may stand between quotes in JSON
	return strings.Map(func(r rune) rune {
		if r < 0x20 || r > 0x7e || r == '"' || r == '\\' {
			return '_'
		}
		return r
	}, s)
}

func randomID() string {
	var b [8]byte
	_, _ = rand.Read(b[:])
	return hex.EncodeToString(b[:])
}

func envMS(k string, d int) time.Duration {
	if v, err := strconv.Atoi(os.Getenv(k)); err == nil && v > 0 {
		d = v
	}
	return time.Duration(d) * time.Millisecond
}

func settings() {
	u := os.Getenv("WATCHFOR_URL")
	if u == "" {
		u = "https://ingest.lab"
	}
	h, ok := strings.CutPrefix(u, "https://")
	if !ok {
		die("WATCHFOR_URL must start with https://")
	}
	h, _, _ = strings.Cut(h, "/")
	host, port, _ = strings.Cut(h, ":")
	if port == "" {
		port = "443"
	}
	token, id, addr = os.Getenv("WATCHFOR_TOKEN"), clean(os.Getenv("WATCHFOR_ID")), os.Getenv("WATCHFOR_ADDR")
	if host == "" || len(host) > 255 || len(token) > 255 || len(id) > 255 || strings.ContainsAny(token, "\r\n") {
		die("host, token and id: 1 to 255 characters")
	}
	if id == "" {
		id = randomID()
	}
	every, backoffMax = envMS("WATCHFOR_EVERY_MS", 15000), envMS("WATCHFOR_BACKOFF_MAX_MS", 60000)
	check = os.Getenv("WATCHFOR_CHECK") == "1"
	if addr == "" {
		addr = net.JoinHostPort(host, port)
	}
}

func main() {
	if os.Getenv("GOGC") == "" {
		debug.SetGCPercent(gcPercent)
	}
	runtime.GOMAXPROCS(1)
	polite()
	settings()
	term := make(chan os.Signal, 1)
	signal.Notify(term, syscall.SIGTERM, syscall.SIGINT)
	signal.Ignore(syscall.SIGPIPE)
	s := &sender{}
	if ca := os.Getenv("WATCHFOR_CA"); ca != "" {
		b, err := os.ReadFile(ca)
		if err != nil {
			die(err.Error())
		}
		builtinCA = b
	}
	c := newCollector()
	if check {
		c.sample()
		time.Sleep(time.Second)
		s.keep(c.sample())
		b := s.request("check")
		os.Stdout.Write(b[bytes.Index(b, []byte("\r\n\r\n"))+4:])
		os.Stdout.WriteString("\n")
		if !s.push("check", 5*time.Second) {
			os.Exit(1)
		}
		s.close()
		return
	}
	s.keep(c.sample())
	s.push("start", 5*time.Second)
	restored := make(chan struct{}, 1)
	go watchGeneration(restored)
	tick := time.NewTimer(max(time.Until(began.Add(time.Second)), 1))
	retry := time.NewTimer(time.Hour)
	for {
		runtime.GC()
		if s.wait > 0 {
			retry.Reset(s.wait)
		}
		select {
		case <-restored:
			s.drop()
			parent, id = id, randomID()
			c.forget()
			c.restores++
			say("restored, new id " + id + ", was " + parent)
			s.wait = 0
			s.keep(c.sample())
			s.push("restore", 5*time.Second)
			tick.Reset(every)
		case <-tick.C:
			tick.Reset(every)
			s.keep(c.sample())
			if s.wait == 0 || !time.Now().Before(s.retryAt) {
				s.push("", 5*time.Second)
			}
		case <-retry.C:
			if s.wait > 0 {
				s.push("", 5*time.Second)
			}
		case <-term:
			s.keep(c.sample())
			s.push("end", 2*time.Second)
			s.close()
			return
		}
		if s.wait == 0 {
			retry.Stop()
		} else {
			s.wait = max(time.Until(s.retryAt), 1)
		}
	}
}

// polite puts every thread in SCHED_IDLE: it runs when nobody else wants the CPU. New threads inherit it.
func polite() {
	d, _ := os.ReadDir("/proc/self/task")
	for _, t := range d {
		tid, _ := strconv.Atoi(t.Name())
		if setIdle(tid) != 0 {
			_ = syscall.Setpriority(syscall.PRIO_PROCESS, tid, 19)
		}
	}
}
