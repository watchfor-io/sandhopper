package main

// Conformance: the same tests against every binary, before anything is measured. Runs on the machine itself and in
// containers (rootless podman). Result: $OUT/conformance.csv, one line per agent and test.

import (
	"bytes"
	"crypto/elliptic"
	crand "crypto/rand"
	"crypto/rsa"
	"crypto/tls"
	"encoding/pem"
	"errors"
	"flag"
	"fmt"
	"math"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
)

func init() { commands["conform"] = conform }

type agent struct {
	cmd  *exec.Cmd
	err  bytes.Buffer
	out  bytes.Buffer
	done chan struct{}
	t0   time.Time
}

func startCmd(c *exec.Cmd) *agent {
	a := &agent{cmd: leash(c), done: make(chan struct{}), t0: time.Now()}
	c.Stderr, c.Stdout = &a.err, &a.out
	must(c.Start())
	go func() { _ = c.Wait(); close(a.done) }()
	return a
}

// start runs an agent on this machine against s.
func start(lang string, s *server, env ...string) *agent {
	c := exec.Command(bin(lang))
	c.Env = append([]string{"WATCHFOR_URL=https://" + name, "WATCHFOR_ADDR=" + s.addr(), "WATCHFOR_TOKEN=made-up-token", "WATCHFOR_ID=box-1"}, env...)
	return startCmd(c)
}
func (a *agent) ended(d time.Duration) (int, bool) {
	select {
	case <-a.done:
		return a.cmd.ProcessState.ExitCode(), true
	case <-time.After(d):
		return 0, false
	}
}
func (a *agent) kill() { _ = a.cmd.Process.Kill(); <-a.done }

// container runs a shell script in a container; the agents are in /a.
func container(s *server, args []string, script string, env ...string) *agent {
	img := os.Getenv("SH_IMAGE")
	if img == "" {
		img = "docker.io/library/redis:7-alpine" // any small image with a shell
	}
	a := append([]string{"run", "--rm", "--init=false", "--pull=never", "--network=host", "-v", filepath.Join(out, "bin") + ":/a:ro", "--entrypoint=/bin/sh"}, args...)
	for _, e := range append([]string{"WATCHFOR_URL=https://" + name, "WATCHFOR_ADDR=" + s.addr(), "WATCHFOR_TOKEN=made-up-token", "WATCHFOR_ID=box-1"}, env...) {
		a = append(a, "-e", e)
	}
	return startCmd(exec.Command("podman", append(a, img, "-c", script)...))
}

var (
	always = []string{"cpu.cores", "mem.total_bytes", "mem.used_bytes", "mem.used_pct", "mem.oom_kills", "disk.used_pct", "proc.count", "proc.zombies", "proc.top_rss_bytes", "sys.uptime_s", "vm.restores"}
	rates  = []string{"cpu.usage_pct", "net.rx_bytes_per_s", "net.tx_bytes_per_s", "proc.top_cpu_pct"}
	psi    = []string{"psi.cpu_some_pct", "psi.memory_some_pct", "psi.io_some_pct"}
)

func names(b *body) []string {
	var n []string
	for _, s := range b.Samples {
		n = append(n, s.M)
	}
	sort.Strings(n)
	return n
}
func sameNames(b *body, want ...[]string) error {
	w := slices.Concat(want...)
	sort.Strings(w)
	if g := names(b); !slices.Equal(g, w) {
		return fmt.Errorf("metric names %v, want %v", g, w)
	}
	return nil
}

func procField(file, key string) float64 {
	b, _ := os.ReadFile(file)
	m := regexp.MustCompile(`(?m)^` + key + `:?\s+(\d+)`).FindSubmatch(b)
	if m == nil {
		return -1
	}
	v, _ := strconv.ParseFloat(string(m[1]), 64)
	return v
}

func answers(status string) string { return "HTTP/1.1 " + status + "\r\nContent-Length: 2\r\n\r\nno" }

type test struct {
	name string
	f    func(lang string) error
}

func near(what string, got, want, tol float64) error {
	if math.Abs(got-want) > tol {
		return fmt.Errorf("%s = %g, expected %g ± %g", what, got, want, tol)
	}
	return nil
}

var number = regexp.MustCompile(`"v":(\d+(?:\.\d{0,2}[1-9])?)[,}]`)

var tests = []test{
	{"body: exact names, JSON, number format, tags", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		a := start(l, s, "WATCHFOR_CHECK=1")
		if code, ok := a.ended(8 * time.Second); !ok || code != 0 {
			a.kill()
			return fmt.Errorf("self-check exit %d: %s", code, a.err.String())
		}
		r := s.requests()
		if len(r) != 1 || r[0].err != nil {
			return fmt.Errorf("%d requests, %v", len(r), r)
		}
		b := &r[0].body
		if strings.TrimSpace(a.out.String()) != string(r[0].raw) {
			return errors.New("the printed body is not the sent body")
		}
		hw := []string{"cpu.steal_pct", "disk.inodes_used_pct"}
		if err := sameNames(b, always, rates, psi, hw); err != nil {
			return err
		}
		if n := len(number.FindAll(r[0].raw, -1)); n != len(b.Samples)+1 { // +1: "v":1 at the start
			return fmt.Errorf("%d of %d numbers are written as the spec asks", n-1, len(b.Samples))
		}
		if b.V != 1 || b.Agent != "lab-"+l || b.Host.ID != "box-1" || b.Host.Name != "sandbox-box-1" || b.Host.Arch != "amd64" || b.Host.Tags["kind"] != "sandbox" || b.Host.Tags["why"] != "check" || len(b.Host.Tags) != 2 {
			return fmt.Errorf("head: %+v %s", b.Host, b.Agent)
		}
		labelled := map[string]bool{"disk.used_pct": true, "disk.inodes_used_pct": true, "proc.top_rss_bytes": true, "proc.top_cpu_pct": true}
		for _, x := range b.Samples {
			if (x.L != nil && !labelled[x.M]) || (x.L == nil && labelled[x.M] && x.M != "proc.top_cpu_pct") || x.T < r[0].at.Unix()-2 || x.T > r[0].at.Unix() {
				return fmt.Errorf("sample %+v", x)
			}
		}
		h := r[0].header
		for k, v := range map[string]string{":request": "POST /v1/agent/metrics HTTP/1.1", "Host": name, "Authorization": "Bearer made-up-token", "Content-Type": "application/json", "User-Agent": "watchfor-sandbox/" + l, "Content-Encoding": ""} {
			if h.Get(k) != v && !(k[0] == ':' && h[k] != nil && h[k][0] == v) {
				return fmt.Errorf("header %s: %q", k, h.Get(k))
			}
		}
		if !strings.HasPrefix(r[0].tls, "TLS 1.3 ") {
			return errors.New(r[0].tls)
		}
		return nil
	}},
	{"values agree with /proc read by the test", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		cpu := func() (busy, total float64) {
			b, _ := os.ReadFile("/proc/stat")
			for i, w := range strings.Fields(strings.SplitN(string(b), "\n", 2)[0])[1:9] {
				v, _ := strconv.ParseFloat(w, 64)
				total += v
				if i != 3 && i != 4 {
					busy += v
				}
			}
			return
		}
		b0, t0 := cpu()
		a := start(l, s, "WATCHFOR_CHECK=1")
		if code, ok := a.ended(8 * time.Second); !ok || code != 0 {
			a.kill()
			return errors.New(a.err.String())
		}
		b1, t1 := cpu()
		b := &s.requests()[0].body
		var fs syscall.Statfs_t
		must(syscall.Statfs("/", &fs))
		used := float64(fs.Blocks - fs.Bfree)
		up, _ := os.ReadFile("/proc/uptime")
		upS, _ := strconv.ParseFloat(strings.Fields(string(up))[0], 64)
		dirs, _ := filepath.Glob("/proc/[0-9]*")
		total := procField("/proc/meminfo", "MemTotal") * 1024
		memUsed := total - procField("/proc/meminfo", "MemAvailable")*1024
		return errors.Join(
			near("mem.total_bytes", b.get("mem.total_bytes"), total, 0),
			near("mem.used_bytes", b.get("mem.used_bytes"), memUsed, total*0.02),
			near("mem.used_pct", b.get("mem.used_pct"), 100*memUsed/total, 2),
			near("mem.oom_kills", b.get("mem.oom_kills"), procField("/proc/vmstat", "oom_kill"), 0),
			near("cpu.usage_pct", b.get("cpu.usage_pct"), 100*(b1-b0)/(t1-t0), 15),
			near("cpu.cores", b.get("cpu.cores"), float64(strings.Count(func() string { x, _ := os.ReadFile("/proc/stat"); return string(x) }(), "\ncpu")), 0),
			near("disk.used_pct", b.get("disk.used_pct"), 100*used/(used+float64(fs.Bavail)), 0.2),
			near("disk.inodes_used_pct", b.get("disk.inodes_used_pct"), 100*float64(fs.Files-fs.Ffree)/float64(fs.Files), 0.2),
			near("sys.uptime_s", b.get("sys.uptime_s"), upS, 2),
			near("proc.count", b.get("proc.count"), float64(len(dirs)), 25),
		)
	}},
	{"accepts valid chains: P-256, P-384, RSA, intermediates, RSA-4096 root", func(l string) error { return certTests(l, true) }},
	{"refuses: unknown CA, self-signed, wrong host, expired, not yet valid", func(l string) error { return certTests(l, false) }},
	{"refuses a certificate signed by an ordinary certificate (not a CA)", func(l string) error {
		now := time.Now()
		other := issue(theCA(), "other.lab", false, ec(elliptic.P256()), now.Add(-time.Hour), now.Add(time.Hour))
		return wantRefused(l, "", chain(issue(other, name, false, ec(elliptic.P256()), now.Add(-time.Hour), now.Add(time.Hour)), other), 0)
	}},
	{"refuses TLS 1.2; the token is not sent", func(l string) error {
		now := time.Now()
		k := must2(rsa.GenerateKey(crand.Reader, 2048))
		return errors.Join(wantRefused(l, "", goodCert(), tls.VersionTLS12), wantRefused(l, "", chain(issue(theCA(), name, false, k, now.Add(-time.Hour), now.Add(time.Hour))), tls.VersionTLS12))
	}},
	{"first push at once, second sample after 1 s, one connection", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		s.answer = func(i int, _ *request) string { // the first answer is slow: the second sample must not wait for it
			if i == 0 {
				time.Sleep(400 * time.Millisecond)
			}
			return ok200
		}
		a := start(l, s, "WATCHFOR_EVERY_MS=700")
		defer a.kill()
		r := s.wait(5, 8*time.Second)
		if len(r) < 5 {
			return fmt.Errorf("only %d pushes: %s", len(r), a.err.String())
		}
		if d := r[0].at.Sub(a.t0); d > 500*time.Millisecond {
			return fmt.Errorf("first push after %v", d)
		}
		if err := sameNames(&r[0].body, always, psi, []string{"disk.inodes_used_pct"}); err != nil {
			return err
		}
		if r[0].body.Host.Tags["why"] != "start" || r[1].body.Host.Tags["why"] != "" || r[4].conn != 0 {
			return fmt.Errorf("why %v %v, connection %d", r[0].body.Host.Tags, r[1].body.Host.Tags, r[4].conn)
		}
		return errors.Join(near("second push, s", r[1].at.Sub(a.t0).Seconds(), 1, .2), near("pace, s", r[4].at.Sub(r[1].at).Seconds()/3, .7, .1))
	}},
	{"server closed the idle connection: sent again at once, nothing lost", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		s.answer = func(i int, _ *request) string {
			if i%2 == 0 {
				go func() { time.Sleep(100 * time.Millisecond); s.reset() }()
			}
			return ok200
		}
		a := start(l, s, "WATCHFOR_EVERY_MS=1000")
		defer a.kill()
		r := s.wait(6, 10*time.Second)
		for i, x := range r {
			if len(x.body.times()) != 1 {
				return fmt.Errorf("push %d carries %d batches", i, len(x.body.times()))
			}
		}
		if len(r) < 6 || strings.Contains(a.err.String(), "not sent") {
			return fmt.Errorf("%d pushes; %s", len(r), a.err.String())
		}
		return nil
	}},
	{"backoff 1, 2, 4 s with ±20 %, up to the cap", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		s.answer = func(int, *request) string { return answers("500 Oops") }
		a := start(l, s, "WATCHFOR_EVERY_MS=60000", "WATCHFOR_BACKOFF_MAX_MS=4000")
		defer a.kill()
		r := s.wait(5, 20*time.Second)
		if len(r) < 5 {
			return fmt.Errorf("%d attempts", len(r))
		}
		var e []error
		for i, w := range []float64{1, 2, 4, 4} {
			e = append(e, near(fmt.Sprintf("pause %d, s", i+1), r[i+1].at.Sub(r[i].at).Seconds(), w, w*.2+.1))
		}
		return errors.Join(e...)
	}},
	{"500, 429, 401, 503: the batches are kept and arrive later", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		s.answer = func(i int, _ *request) string {
			if i < 4 {
				return answers([]string{"500 Oops", "429 Slow down", "401 Who", "503 Busy"}[i])
			}
			return ok200
		}
		a := start(l, s, "WATCHFOR_EVERY_MS=1000", "WATCHFOR_BACKOFF_MAX_MS=1000")
		defer a.kill()
		r := s.wait(5, 15*time.Second)
		if len(r) < 5 {
			return fmt.Errorf("%d attempts", len(r))
		}
		t, want := r[4].body.times(), int(r[4].at.Sub(a.t0).Seconds())+1
		if len(t) == 0 || t[0] != r[0].body.times()[0] || len(t) < want-1 || len(t) > want {
			return fmt.Errorf("after 4 refusals %d batches arrived, expected about %d from the first on", len(t), want)
		}
		return nil
	}},
	{"400, 413, 422: the batches are thrown away", func(l string) error {
		var e []error
		for _, st := range []string{"400 Bad", "413 Too big", "422 No"} {
			s := listen("127.0.0.1:0")
			s.answer = func(i int, _ *request) string {
				if i == 0 {
					return answers(st)
				}
				return ok200
			}
			a := start(l, s, "WATCHFOR_EVERY_MS=1000", "WATCHFOR_BACKOFF_MAX_MS=1000")
			r := s.wait(2, 5*time.Second)
			if len(r) < 2 || len(r[1].body.times()) == 0 || r[1].body.times()[0] <= r[0].body.times()[0] {
				e = append(e, errors.New(st+": the refused batch came again, or nothing did"))
			}
			a.kill()
			s.down(true)
		}
		return errors.Join(e...)
	}},
	{"server away for 25 samples: the newest 20 arrive, the oldest are dropped", func(l string) error {
		s := listen("127.0.0.1:0")
		addr := s.addr()
		a := start(l, s, "WATCHFOR_EVERY_MS=1000", "WATCHFOR_BACKOFF_MAX_MS=1000")
		defer a.kill()
		s.wait(2, 5*time.Second)
		s.down(true)
		time.Sleep(25 * time.Second)
		before := len(s.requests())
		s.up(addr)
		defer func() { s.down(true) }()
		r := s.wait(before+1, 5*time.Second)
		if len(r) <= before {
			return errors.New("nothing came after the server was back")
		}
		t := r[before].body.times()
		if len(t) == 0 {
			return errors.New("an empty body")
		}
		if len(t) != 20 || t[19] < r[before].at.Unix()-2 || t[19]-t[0] < 18 || t[19]-t[0] > 20 {
			return fmt.Errorf("%d batches over %d s, the last %d s old", len(t), t[len(t)-1]-t[0], r[before].at.Unix()-t[len(t)-1])
		}
		return nil
	}},
	{"SIGTERM: last batch with why=end, TLS goodbye, exit 0", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		a := start(l, s)
		s.wait(2, 5*time.Second)
		t := time.Now()
		_ = a.cmd.Process.Signal(syscall.SIGTERM)
		code, ok := a.ended(5 * time.Second)
		took := time.Since(t)
		time.Sleep(50 * time.Millisecond)
		r := s.requests()
		if !ok {
			a.kill()
		}
		if !ok || code != 0 || took > time.Second || len(r) != 3 || r[2].body.Host.Tags["why"] != "end" || s.ended != 1 {
			return fmt.Errorf("ended=%v exit %d after %v, %d pushes, clean goodbyes %d", ok, code, took, len(r), s.ended)
		}
		return nil
	}},
	{"SIGTERM while the server is silent: gone within 3.5 s", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		a := start(l, s)
		s.wait(2, 5*time.Second)
		s.set(func() { s.after = func(*tls.Conn, *request) { time.Sleep(20 * time.Second) } })
		_ = a.cmd.Process.Signal(syscall.SIGTERM)
		if code, ok := a.ended(3500 * time.Millisecond); !ok || code != 0 {
			a.kill()
			return fmt.Errorf("ended=%v exit %d", ok, code)
		}
		return nil
	}},
	{"a server that answers one byte at a time does not hold it for more than 5 s", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		took := make(chan time.Duration, 4)
		s.after = func(t *tls.Conn, _ *request) {
			t0 := time.Now()
			for _, b := range []byte(strings.Repeat("HTTP/1.1 200 OK and so on ", 40)) {
				if _, err := t.Write([]byte{b}); err != nil {
					break
				}
				time.Sleep(100 * time.Millisecond)
			}
			took <- time.Since(t0)
		}
		a := start(l, s)
		defer a.kill()
		select {
		case d := <-took:
			return near("gave up after, s", d.Seconds(), 5, .7)
		case <-time.After(15 * time.Second):
			return errors.New("still waiting after 15 s")
		}
	}},
	{"settings: no http://, no 256 characters, no quotes in the id", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		var e []error
		for _, bad := range []string{"WATCHFOR_URL=http://" + name, "WATCHFOR_ID=" + strings.Repeat("x", 256), "WATCHFOR_TOKEN=" + strings.Repeat("x", 256), "WATCHFOR_TOKEN=a\r\nX-Evil: 1"} {
			a := start(l, s, bad)
			if code, ok := a.ended(2 * time.Second); !ok || code != 2 {
				a.kill()
				e = append(e, fmt.Errorf("%.24q: ended=%v exit %d", bad, ok, code))
			}
		}
		a := start(l, s, `WATCHFOR_ID=a"b\c`)
		r := s.wait(1, 3*time.Second)
		a.kill()
		if len(r) != 1 || r[0].body.Host.ID != "a_b_c" {
			e = append(e, errors.New("quotes in the id"))
		}
		return errors.Join(e...)
	}},
	{"lowest CPU priority for every thread", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		a := start(l, s)
		defer a.kill()
		s.wait(2, 5*time.Second)
		tasks, _ := filepath.Glob(fmt.Sprintf("/proc/%d/task/*/stat", a.cmd.Process.Pid))
		for _, t := range tasks {
			b, _ := os.ReadFile(t)
			if f := strings.Fields(string(b[bytes.LastIndexByte(b, ')')+1:])); f[38] != "5" {
				return fmt.Errorf("a thread with scheduling class %s", f[38])
			}
		}
		if len(tasks) == 0 {
			return errors.New("not running")
		}
		return nil
	}},
	{"container: its limits, its CPU use, throttling as the kernel counts it", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		look := "grep throttled_usec /sys/fs/cgroup/cpu.stat; "
		a := container(s, []string{"--cpus=0.5", "--memory=64m"}, "while :; do :; done & "+look+"/a/"+l+"; "+look, "WATCHFOR_CHECK=1")
		if _, ok := a.ended(20 * time.Second); !ok {
			a.stop()
			return errors.New("still running")
		}
		r := s.requests()
		var t []float64 // the kernel's counter before and after; how much it grows for the same load varies a lot
		for _, m := range regexp.MustCompile(`(?m)^throttled_usec (\d+)`).FindAllStringSubmatch(a.out.String(), -1) {
			v, _ := strconv.ParseFloat(m[1], 64)
			t = append(t, v)
		}
		if len(r) != 1 || len(t) != 2 {
			return fmt.Errorf("%d pushes: %s", len(r), a.err.String())
		}
		b := &r[0].body
		if err := sameNames(b, always, rates, psi, []string{"cpu.throttled_pct"}, optional(b, "disk.inodes_used_pct")); err != nil {
			return err
		}
		if b.get("mem.used_bytes") > 64<<20 || b.all("proc.top_cpu_pct")[0].L["name"] != "sh" {
			return fmt.Errorf("used %g, busiest %v", b.get("mem.used_bytes"), b.all("proc.top_cpu_pct"))
		}
		return errors.Join(near("mem.total_bytes", b.get("mem.total_bytes"), 64<<20, 0), near("cpu.cores", b.get("cpu.cores"), .5, 0), near("cpu.usage_pct", b.get("cpu.usage_pct"), 100, 8),
			near("proc.count", b.get("proc.count"), 3, 0), near("cpu.throttled_pct", b.get("cpu.throttled_pct"), (t[1]-t[0])/1e4, 10))
	}},
	{"container: an OOM kill is counted, the agent survives", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		a := container(s, []string{"--memory=64m", "--memory-swap=64m"}, "/a/"+l+" & sleep 2; tail /dev/zero; sleep 4", "WATCHFOR_EVERY_MS=1000")
		defer a.stop()
		var seen []float64
		for t := time.Now(); time.Since(t) < 20*time.Second; time.Sleep(100 * time.Millisecond) {
			seen = seen[:0]
			for _, r := range s.requests() {
				for _, x := range r.body.all("mem.oom_kills") {
					v, _ := x.V.Float64()
					seen = append(seen, v)
				}
			}
			if len(seen) > 0 && seen[0] == 0 && seen[len(seen)-1] >= 1 {
				return nil
			}
		}
		return fmt.Errorf("counter over time: %v; %s", seen, a.err.String())
	}},
	{"container: processes and zombies are counted", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		a := container(s, nil, "for i in 1 2 3; do (sleep 0.1 & exec sleep 60) & done; sleep 1; exec /a/"+l, "WATCHFOR_EVERY_MS=1000")
		defer a.stop()
		r := s.wait(2, 20*time.Second)
		if len(r) < 2 {
			return errors.New(a.err.String())
		}
		b := &r[1].body
		return errors.Join(near("proc.zombies", b.get("proc.zombies"), 3, 0), near("proc.count", b.get("proc.count"), 7, 0))
	}},
	{"container: read-only root, the writable mount is found, its label cut to 64 bytes", func(l string) error {
		s := listen("127.0.0.1:0")
		defer s.down(true)
		path := "/" + strings.Repeat("deep", 20)
		a := container(s, []string{"--read-only", "--read-only-tmpfs=false", "--image-volume=ignore", "--tmpfs", path + ":rw,size=8m"}, "head -c 4194304 /dev/zero > "+path+"/x; exec /a/"+l, "WATCHFOR_EVERY_MS=1000")
		defer a.stop()
		r := s.wait(1, 20*time.Second)
		if len(r) < 1 || len(r[0].body.all("disk.used_pct")) != 1 {
			return errors.New("no disk value; " + a.err.String())
		}
		d := r[0].body.all("disk.used_pct")[0]
		if d.L["name"] != path[:64] {
			return fmt.Errorf("label %q", d.L["name"])
		}
		return near("disk.used_pct", r[0].body.get("disk.used_pct"), 50, 1)
	}},
	{"600 hostile answers and silent servers: alive, at most 512 kB more memory, recovers", hostileTest},
}

func optional(b *body, n string) []string {
	if len(b.all(n)) > 0 {
		return []string{n}
	}
	return nil
}

// stop ends a container the polite way first, so that podman removes it.
func (a *agent) stop() {
	_ = a.cmd.Process.Signal(syscall.SIGTERM)
	if _, ok := a.ended(3 * time.Second); !ok {
		_ = a.cmd.Process.Signal(syscall.SIGINT)
		if _, ok := a.ended(time.Second); !ok {
			id := strings.TrimSpace(a.name())
			if id != "" {
				_ = exec.Command("podman", "kill", id).Run()
			}
			a.kill()
		}
	}
}

func (a *agent) name() string {
	for i, x := range a.cmd.Args {
		if x == "--name" {
			return a.cmd.Args[i+1]
		}
	}
	return ""
}

func selfCheck(lang string, crt tls.Certificate, max uint16, env string) (code, requests int, log string) {
	s := listen("127.0.0.1:0")
	defer s.down(true)
	s.conf.Certificates = []tls.Certificate{crt}
	if max != 0 {
		s.conf.MinVersion, s.conf.MaxVersion = tls.VersionTLS12, max
	}
	var more []string
	if env != "" {
		more = append(more, env)
	}
	a := start(lang, s, append(more, "WATCHFOR_CHECK=1")...)
	code, ok := a.ended(10 * time.Second)
	if !ok {
		a.kill()
		code = -1
	}
	return code, len(s.requests()), strings.TrimSpace(a.err.String())
}
func wantRefused(lang, what string, crt tls.Certificate, max uint16) error {
	if code, n, log := selfCheck(lang, crt, max, ""); code != 1 || n != 0 { // 1 = not accepted; a crash is not a refusal
		return fmt.Errorf("%s: exit %d, %d requests with the token reached the server; %s", what, code, n, log)
	}
	return nil
}

func certTests(lang string, valid bool) error {
	now := time.Now()
	from, to := now.Add(-time.Hour), now.Add(24*time.Hour)
	p256, p384 := elliptic.P256(), elliptic.P384()
	rsaKey := func(n int) *rsa.PrivateKey { return must2(rsa.GenerateKey(crand.Reader, n)) }
	ca := theCA()
	leaf := func(by *cert, a, b time.Time) *cert { return issue(by, name, false, ec(p256), a, b) }
	if !valid {
		old := issue(ca, "old intermediate", true, ec(p256), from.Add(-48*time.Hour), from)
		return errors.Join(
			wantRefused(lang, "unknown CA with the same name", chain(leaf(issue(nil, "bench CA", true, ec(p256), from, to), from, to)), 0),
			wantRefused(lang, "self-signed", chain(leaf(nil, from, to)), 0),
			wantRefused(lang, "wrong host", chain(issue(ca, "other.lab", false, ec(p256), from, to)), 0),
			wantRefused(lang, "expired", chain(leaf(ca, from.Add(-48*time.Hour), from)), 0),
			wantRefused(lang, "not yet valid", chain(leaf(ca, to, to.Add(time.Hour))), 0),
			wantRefused(lang, "expired intermediate", chain(leaf(old, from, to), old), 0),
		)
	}
	inter := issue(ca, "intermediate", true, ec(p256), from, to)
	root := issue(nil, "public-like root", true, rsaKey(4096), from, to)
	ecCA, rsaCA := issue(root, "public-like EC CA", true, ec(p384), from, to), issue(root, "public-like RSA CA", true, rsaKey(2048), from, to)
	f := must2(os.CreateTemp(work(""), "root"))
	defer os.Remove(f.Name())
	must(pem.Encode(f, &pem.Block{Type: "CERTIFICATE", Bytes: root.der}))
	f.Close()
	var e []error
	for _, c := range []struct {
		what string
		crt  tls.Certificate
		env  string
	}{
		{"P-256", chain(leaf(ca, from, to)), ""},
		{"intermediate", chain(leaf(inter, from, to), inter), ""},
		{"RSA leaf", chain(issue(ca, name, false, rsaKey(2048), from, to)), ""},
		{"P-384 leaf", chain(issue(ca, name, false, ec(p384), from, to)), ""},
		{"RSA-4096 root, P-384 CA, P-256 leaf", chain(leaf(ecCA, from, to), ecCA), "WATCHFOR_CA=" + f.Name()},
		{"RSA-4096 root, RSA CA, RSA leaf", chain(issue(rsaCA, name, false, rsaKey(2048), from, to), rsaCA), "WATCHFOR_CA=" + f.Name()},
	} {
		if code, n, log := selfCheck(lang, c.crt, 0, c.env); code != 0 || n != 1 {
			e = append(e, fmt.Errorf("%s: exit %d %s", c.what, code, log))
		}
	}
	return errors.Join(e...)
}

func conform(a []string) {
	fs := flag.NewFlagSet("conform", flag.ExitOnError)
	only := fs.String("only", "", "part of a test's name")
	_ = fs.Parse(a)
	who := fs.Args()
	if len(who) == 0 {
		who = langs
	}
	theCA()
	res := make([]map[string]error, len(who))
	var wg sync.WaitGroup
	for i, l := range who { // the four side by side, each against servers of its own
		res[i] = map[string]error{}
		wg.Go(func() {
			for _, t := range tests {
				if strings.Contains(t.name, *only) {
					res[i][t.name] = t.f(l)
				}
			}
		})
	}
	wg.Wait()
	for _, t := range tests {
		if strings.Contains(t.name, *only) {
			for i, l := range who {
				record(l, t.name, res[i][t.name])
			}
		}
	}
}

func record(lang, test string, err error) {
	r, why := "pass", ""
	if err != nil {
		r, why = "FAIL", strings.ReplaceAll(err.Error(), "\n", "; ")
	}
	fmt.Printf("%-5s %-5s %-78s %s\n", r, lang, test, why)
	f := must2(os.OpenFile(filepath.Join(out, "conformance.csv"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644))
	fmt.Fprintf(f, "%s,%q,%s,%q\n", lang, test, r, why)
	must(f.Close())
}
