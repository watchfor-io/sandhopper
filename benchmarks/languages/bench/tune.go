package main

// tune compares builds of one agent on this machine: first batch (20 starts, in turns), then memory and CPU over a minute
// of pushes every second. An argument is name=binary[,ENV=value…].

import (
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

func init() { commands["tune"] = tune }

func cpuOf(pid int) (ms float64) { // of all threads, exact
	f, _ := filepath.Glob(fmt.Sprintf("/proc/%d/task/*/schedstat", pid))
	for _, x := range f {
		b, _ := os.ReadFile(x)
		ns, _ := strconv.ParseFloat(strings.Fields(string(b) + " 0")[0], 64)
		ms += ns / 1e6
	}
	return
}

func tune(a []string) {
	quiet()
	type one struct {
		name, bin string
		env       []string
	}
	var v []one
	for _, x := range a {
		n, rest, _ := strings.Cut(x, "=")
		p := strings.Split(rest, ",")
		v = append(v, one{n, p[0], p[1:]})
	}
	s := listen("127.0.0.1:0")
	var t table
	run := func(o one, every string) *agent {
		c := start(must2(filepath.Rel(filepath.Join(out, "bin"), must2(filepath.Abs(o.bin)))), s, append(o.env, "WATCHFOR_EVERY_MS="+every)...)
		return c
	}
	for i := range 21 {
		for _, o := range rotate(v, i) {
			n := len(s.requests())
			p := run(o, "60000")
			r := s.wait(n+1, 5*time.Second)
			if len(r) > n && i > 0 {
				t.add("start to first batch (ms) | "+o.name, float64(r[n].at.Sub(p.t0).Microseconds())/1000)
				time.Sleep(20 * time.Millisecond)
				t.add("CPU up to the first batch (ms) | "+o.name, cpuOf(p.cmd.Process.Pid))
			}
			p.kill()
			s.reset()
			time.Sleep(50 * time.Millisecond)
		}
	}
	var ps []*agent
	for _, o := range v {
		ps = append(ps, run(o, "1000"))
	}
	time.Sleep(5 * time.Second)
	c0 := make([]float64, len(v))
	for i, p := range ps {
		c0[i] = cpuOf(p.cmd.Process.Pid)
	}
	time.Sleep(60 * time.Second)
	for i, p := range ps {
		m := memoryOf(p.cmd.Process.Pid)
		t.add("CPU per push (ms) | "+v[i].name, (cpuOf(p.cmd.Process.Pid)-c0[i])/60)
		t.add("PSS after 65 pushes (kB) | "+v[i].name, m.pss)
		t.add("private dirty (kB) | "+v[i].name, m.dirty)
		p.kill()
	}
	t.print()
}
