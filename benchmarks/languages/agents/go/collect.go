//go:build linux

package main

import (
	"strconv"
	"strings"
	"syscall"
	"time"
	"unsafe"
)

type collector struct {
	buf              []byte
	out              []byte
	stamp            string
	at               time.Time
	have             bool
	cg               string
	cpu              [8]uint64
	used, throttled  uint64
	rx, tx           uint64
	procs, procsNext map[int32]uint64
	restores         int
}

func newCollector() *collector {
	c := &collector{buf: make([]byte, 64<<10), procs: map[int32]uint64{}, procsNext: map[int32]uint64{}}
	if syscall.Access("/sys/fs/cgroup/memory.max", 0) == nil {
		c.cg = "/sys/fs/cgroup"
	}
	return c
}
func (c *collector) forget() { c.have = false }

// read returns the file (at most 64 KB); valid until the next read.
func (c *collector) read(p string, once bool) string {
	fd, err := syscall.Open(p, syscall.O_RDONLY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return ""
	}
	n := 0
	for n < len(c.buf) {
		k, err := syscall.Read(fd, c.buf[n:])
		if k <= 0 || err != nil {
			break
		}
		n += k
		if once {
			break
		}
	}
	syscall.Close(fd)
	return unsafe.String(&c.buf[0], n)
}

func num(s string) uint64 { // the first number after blanks and ':'
	var n uint64
	i := 0
	for i < len(s) && (s[i] == ' ' || s[i] == '\t' || s[i] == ':') {
		i++
	}
	for ; i < len(s) && s[i] >= '0' && s[i] <= '9'; i++ {
		n = n*10 + uint64(s[i]-'0')
	}
	return n
}

func field(s, key string) uint64 { // the number after key at the start of a line
	for len(s) > 0 {
		if strings.HasPrefix(s, key) {
			return num(s[len(key):])
		}
		i := strings.IndexByte(s, '\n')
		if i < 0 {
			break
		}
		s = s[i+1:]
	}
	return 0
}

func nth(s string, n int) string { // from the nth blank-separated word on
	for {
		s = strings.TrimLeft(s, " \t")
		if n == 0 || s == "" {
			return s
		}
		i := strings.IndexAny(s, " \t")
		if i < 0 {
			return ""
		}
		s, n = s[i:], n-1
	}
}

func word(s string) string { w, _, _ := strings.Cut(s, " "); return w }

func (c *collector) add(name string, v float64, label string) {
	if len(c.out) > 0 {
		c.out = append(c.out, ',')
	}
	m := int64(v * 1000)
	c.out = append(append(append(append(append(c.out, `{"t":`...), c.stamp...), `,"m":"`...), name...), `","v":`...)
	c.out = strconv.AppendInt(c.out, m/1000, 10)
	if f := m % 1000; f > 0 {
		d := [4]byte{'.', byte('0' + f/100), byte('0' + f/10%10), byte('0' + f%10)}
		c.out = append(c.out, strings.TrimRight(string(d[:]), "0")...)
	}
	if label != "" {
		label = label[:min(len(label), 64)]
		c.out = append(append(append(c.out, `,"l":{"name":"`...), clean(label)...), `"}`...)
	}
	c.out = append(c.out, '}')
}

func since(now uint64, prev *uint64) float64 {
	d := now - *prev
	if now < *prev {
		d = 0
	}
	*prev = now
	return float64(d)
}

func (c *collector) sample() []byte {
	now := time.Now()
	c.out, c.stamp = make([]byte, 0, 2048), strconv.FormatInt(now.Unix(), 10)
	dt := now.Sub(c.at).Seconds()
	have := c.have && dt > 0

	st := c.read("/proc/stat", false)
	var total, busy, steal float64
	for i := range c.cpu {
		d := since(num(nth(st, i+1)), &c.cpu[i])
		total += d
		if i != 3 && i != 4 {
			busy += d
		}
		if i == 7 {
			steal = d
		}
	}
	cores := float64(strings.Count(st, "\ncpu"))
	if c.cg == "" {
		if have && total > 0 {
			c.add("cpu.usage_pct", 100*busy/total, "")
			c.add("cpu.steal_pct", 100*steal/total, "")
		}
	} else {
		if m := c.read(c.cg+"/cpu.max", false); m != "" && m[0] != 'm' {
			cores = float64(num(m)) / float64(max(num(nth(m, 1)), 1))
		}
		s := c.read(c.cg+"/cpu.stat", false)
		u, t := since(field(s, "usage_usec"), &c.used), since(field(s, "throttled_usec"), &c.throttled)
		if have && cores > 0 {
			c.add("cpu.usage_pct", u/1e4/dt/cores, "")
			c.add("cpu.throttled_pct", t/1e4/dt, "")
		}
	}
	c.add("cpu.cores", cores, "")

	m := c.read("/proc/meminfo", false)
	limit, avail := field(m, "MemTotal")*1024, field(m, "MemAvailable")*1024
	used := limit - min(avail, limit)
	oom := uint64(0)
	if c.cg != "" {
		if v := num(c.read(c.cg+"/memory.max", false)); v > 0 && v < limit {
			limit = v
			used = num(c.read(c.cg+"/memory.current", false))
			used -= min(field(c.read(c.cg+"/memory.stat", false), "inactive_file"), used)
		}
		oom = field(c.read(c.cg+"/memory.events", false), "oom_kill ")
	} else {
		oom = field(c.read("/proc/vmstat", false), "oom_kill ")
	}
	c.add("mem.total_bytes", float64(limit), "")
	c.add("mem.used_bytes", float64(used), "")
	c.add("mem.used_pct", 100*float64(used)/float64(max(limit, 1)), "")
	c.add("mem.oom_kills", float64(oom), "")
	for _, r := range [3]string{"cpu", "memory", "io"} {
		p := "/proc/pressure/" + r
		if c.cg != "" {
			p = c.cg + "/" + r + ".pressure"
		}
		s := c.read(p, false)
		if i := strings.Index(s, "avg10="); i >= 0 {
			s = s[i+6:]
			v := float64(num(s))
			if j := strings.IndexByte(s, '.'); j >= 0 {
				v += float64(num(s[j+1:])) / 100
			}
			c.add("psi."+r+"_some_pct", v, "")
		}
	}
	c.disk()

	var rx, tx uint64
	for s := c.read("/proc/net/dev", false); s != ""; {
		var l string
		l, s, _ = strings.Cut(s, "\n")
		if n, v, ok := strings.Cut(l, ":"); ok && strings.TrimSpace(n) != "lo" {
			rx, tx = rx+num(v), tx+num(nth(v, 8))
		}
	}
	drx, dtx := since(rx, &c.rx), since(tx, &c.tx)
	if have {
		c.add("net.rx_bytes_per_s", drx/dt, "")
		c.add("net.tx_bytes_per_s", dtx/dt, "")
	}
	c.processes(have, dt)
	c.add("sys.uptime_s", float64(num(c.read("/proc/uptime", false))), "")
	c.add("vm.restores", float64(c.restores), "")
	c.at, c.have = now, true
	return c.out
}

func under(p, dir string) bool {
	return strings.HasPrefix(p, dir) && (len(p) == len(dir) || p[len(dir)] == '/')
}

func (c *collector) disk() {
	mounts := c.read("/proc/self/mounts", false)
	best, size := "", uint64(0)
	root := false
	for pass := 0; pass < 2 && !root; pass++ {
	next:
		for s := mounts; s != ""; {
			var l string
			l, s, _ = strings.Cut(s, "\n")
			p, typ, opt := word(nth(l, 1)), nth(l, 2), nth(l, 3)
			rw := strings.HasPrefix(opt, "rw")
			if pass == 0 {
				if p == "/" {
					root = rw
				}
				continue
			}
			if !rw || p == "/" {
				continue
			}
			for _, d := range [...]string{"/proc", "/sys", "/dev", "/run", "/etc"} {
				if under(p, d) {
					continue next
				}
			}
			for _, t := range [...]string{"nfs", "cifs", "smb", "fuse", "9p", "ceph"} { // a dead server would block statfs
				if strings.HasPrefix(typ, t) {
					continue next
				}
			}
			var f syscall.Statfs_t
			if syscall.Statfs(p, &f) == nil && f.Blocks*uint64(f.Bsize) > size {
				best, size = p, f.Blocks*uint64(f.Bsize)
			}
		}
	}
	if root {
		best = "/"
	}
	var f syscall.Statfs_t
	if best == "" || syscall.Statfs(best, &f) != nil || f.Blocks == 0 {
		return
	}
	u := float64(f.Blocks - f.Bfree)
	c.add("disk.used_pct", 100*u/max(u+float64(f.Bavail), 1), best)
	if f.Files > 0 {
		c.add("disk.inodes_used_pct", 100*float64(f.Files-f.Ffree)/float64(f.Files), best)
	}
}

func (c *collector) processes(have bool, dt float64) {
	d, err := syscall.Open("/proc", syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return
	}
	defer syscall.Close(d)
	var dir [4096]byte
	var names []string
	count, zombies := 0, 0
	var bigRSS, topCPU uint64
	var big, top string
	clear(c.procsNext)
	for {
		n, err := syscall.ReadDirent(d, dir[:])
		if n <= 0 || err != nil {
			break
		}
		_, _, names = syscall.ParseDirent(dir[:n], -1, names[:0])
		for _, nm := range names {
			if nm[0] < '1' || nm[0] > '9' {
				continue
			}
			s := c.read("/proc/"+nm+"/stat", true)
			i, j := strings.IndexByte(s, '('), strings.LastIndexByte(s, ')')
			if i < 0 || j < i || j+2 >= len(s) {
				continue
			}
			name, f := s[i+1:j], s[j+2:] // f starts at field 3, the state
			count++
			if f[0] == 'Z' {
				zombies++
			}
			t := nth(f, 11)
			cpu, rss := num(t)+num(nth(t, 1)), num(nth(t, 10))
			pid := int32(num(nm))
			c.procsNext[pid] = cpu
			if rss > bigRSS {
				bigRSS, big = rss, strings.Clone(name)
			}
			if was, ok := c.procs[pid]; ok && cpu > was && cpu-was > topCPU {
				topCPU, top = cpu-was, strings.Clone(name)
			}
		}
	}
	c.procs, c.procsNext = c.procsNext, c.procs
	c.add("proc.count", float64(count), "")
	c.add("proc.zombies", float64(zombies), "")
	c.add("proc.top_rss_bytes", float64(bigRSS)*float64(syscall.Getpagesize()), big)
	if have {
		c.add("proc.top_cpu_pct", float64(topCPU)/dt, top)
	}
}
