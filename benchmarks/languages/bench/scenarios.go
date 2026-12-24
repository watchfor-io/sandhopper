package main

// The scenarios in microVMs. All of them are started inside scripts/ns.sh.

import (
	"flag"
	"fmt"
	"os"
	"os/exec"
	"slices"
	"strings"
	"sync"
	"time"
)

const userWork = "/usr/local/bin/node,/bench/user.js"

func init() {
	commands["cold"], commands["restore"], commands["idle"] = cold, restores, idle
	commands["busy"], commands["small"], commands["outage"] = busy, small, outage
}

func variants() []string {
	if _, err := os.Stat(bin("today")); err == nil {
		return append(slices.Clone(langs), "today")
	}
	return langs
}

func rotate[T any](v []T, i int) []T { i %= len(v); return append(slices.Clone(v[i:]), v[:i]...) }

func series(a []string, runs int) (int, int, string) {
	fs := flag.NewFlagSet("", flag.ExitOnError)
	n, first, tag := fs.Int("runs", runs, ""), fs.Int("first", 1, "number of the first run; run 0 is never kept"), fs.String("tag", "", "added to the scenario's name")
	_ = fs.Parse(a)
	return *n, *first, *tag
}

// ---- a: cold start

func cold(a []string) {
	runs, first, tag := series(a, 25)
	quiet()
	s := listen(serverAddr)
	type variant struct{ mode, lang string }
	vs := []variant{{"none", ""}}
	for _, l := range variants() {
		vs = append(vs, variant{"beside", l}, variant{"wait", l})
	}
	var t table
	keep := func(run int, v variant, m string, x float64) {
		if run > 0 {
			put("cold"+tag, strings.TrimSpace(v.lang+" "+v.mode), m, run, x)
			t.add(m+" | "+v.mode+" "+v.lang, x)
		}
	}
	from := first
	if first == 1 {
		from = 0
	}
	for run := from; run < first+runs; run++ {
		for _, v := range rotate(vs, run) {
			m := boot(0, vmOpt{mode: v.mode, agent: v.lang, user: userWork})
			_, err := m.waitFor("user-worked", 15*time.Second)
			if err == nil && v.mode != "none" {
				_, err = m.waitFor("agent-accepted", 15*time.Second)
			}
			if err != nil {
				fmt.Println("FAILED", run, v, err)
			} else {
				at := func(n string) float64 { x, _ := m.event(n); return x }
				keep(run, v, "init to user ready (ms)", at("user-ready")-at("init"))
				keep(run, v, "init to user's work done (ms)", at("user-worked")-at("init"))
				if v.mode != "none" {
					keep(run, v, "agent start to first batch accepted (ms)", at("agent-accepted")-at("agent-start"))
				}
			}
			m.stop()
			s.reset()
			time.Sleep(1100 * time.Millisecond)
		}
	}
	t.print()
}

// ---- b: restore from a snapshot

func snapshotOf(l string, s *server) string {
	prefix := work("snap-" + l)
	n := len(s.requests())
	m := boot(0, vmOpt{mode: "beside", agent: l})
	defer func() { m.stop(); s.reset() }()
	if _, err := m.waitFor("agent-accepted", 20*time.Second); err != nil {
		must(err)
	}
	if l != "today" {
		s.wait(n+2, 5*time.Second)
	}
	time.Sleep(2 * time.Second)
	must(m.snapshot(prefix))
	return prefix
}

func restores(a []string) {
	runs, first, tag := series(a, 25)
	s := listen(serverAddr)
	snaps, ids := map[string]string{}, map[string]map[string]bool{}
	for _, l := range variants() {
		snaps[l], ids[l] = snapshotOf(l, s), map[string]bool{}
	}
	quiet()
	var t table
	for run := first - 1; run < first+runs; run++ {
		for _, l := range rotate(variants(), run) {
			if l == "today" && run > first+2 { // waits for its interval, up to a minute; three runs say enough
				continue
			}
			n := len(s.requests())
			m, t0, err := restore(0, snaps[l])
			must(err)
			loaded := time.Since(t0)
			patience := 10 * time.Second
			if l == "today" {
				patience = 75 * time.Second
			}
			r := s.wait(n+1, patience)
			if len(r) <= n {
				fmt.Println("no batch after the restore:", l, run)
			} else if x := r[n]; run >= first {
				ms := float64(x.at.Sub(t0).Microseconds()) / 1000
				put("restore"+tag, l, "restore to first batch (ms)", run, ms)
				t.add("restore to first batch (ms) | "+l, ms)
				t.add("restore call itself (ms) | "+l, float64(loaded.Microseconds())/1000)
				h := x.body.Host
				if l != "today" && (h.Tags["why"] != "restore" || h.Tags["restored_from"] == "" || ids[l][h.ID]) {
					fmt.Println("WRONG", l, run, h)
				}
				ids[l][h.ID] = true
			}
			m.stop()
			s.reset()
			time.Sleep(300 * time.Millisecond)
		}
	}
	for _, l := range variants() {
		fmt.Printf("%-6s different ids after a restore: %d\n", l, len(ids[l]))
	}
	t.print()
}

// ---- all variants at the same time, each VM on physical cores of its own

func together(vs []string, round int, o func(l string) vmOpt) map[string]*vm {
	m := map[string]*vm{}
	for i, l := range rotate(vs, round) {
		x := o(l)
		x.cores = fmt.Sprint(i + 1) // one hardware thread each, never two on one core with ≥ 8 cores
		m[l] = boot(i, x)
	}
	for _, l := range vs {
		_, err := m[l].waitFor("up", 20*time.Second)
		must(err)
		if l != "none" {
			_, err = m[l].waitFor("agent-accepted", 20*time.Second)
			must(err)
		}
	}
	return m
}

func beside(every string) func(string) vmOpt {
	return func(l string) vmOpt {
		if l == "none" {
			return vmOpt{}
		}
		return vmOpt{mode: "beside", agent: l, env: []string{"WATCHFOR_EVERY_MS=" + every}}
	}
}

func idle(a []string) {
	runs, first, tag := series(a, 3)
	s := listen(serverAddr)
	var t table
	for run := first; run < first+runs; run++ {
		quiet()
		m := together(variants(), run, beside("15000"))
		time.Sleep(20 * time.Second)
		begin, t0 := map[string]cost{}, map[string]time.Time{}
		for l, v := range m {
			begin[l], t0[l] = must2(v.cost()), time.Now()
		}
		time.Sleep(5 * time.Minute)
		for l, v := range m {
			c, min := must2(v.cost()), time.Since(t0[l]).Minutes()
			for _, x := range []struct {
				n string
				v float64
			}{{"PSS (kB)", c.pss}, {"RSS (kB)", c.rss}, {"private dirty (kB)", c.dirty}, {"cgroup memory (kB)", c.cg}, {"cgroup peak (kB)", c.peak},
				{"CPU for the first 20 s (ms)", begin[l].cpuMS}, {"CPU per minute (ms)", (c.cpuMS - begin[l].cpuMS) / min}, {"wake-ups per minute", (c.wakeups - begin[l].wakeups) / min}} {
				put("idle"+tag, l, x.n, run, x.v)
				t.add(x.n+" | "+l, x.v)
			}
			v.stop()
		}
		s.reset()
	}
	t.print()
}

// ---- d: the user's work takes every CPU. The same VM works with the agent running and stopped, in turns.

const pairs = 12 // per round

func busy(a []string) {
	runs, first, tag := series(a, 1)
	s := listen(serverAddr)
	var mu sync.Mutex
	var t table
	for run := first; run < first+runs; run++ {
		quiet()
		m := together(append(variants(), "none"), run, beside("1000"))
		time.Sleep(5 * time.Second)
		var wg sync.WaitGroup
		for l, v := range m {
			wg.Go(func() {
				spin := func() float64 {
					return v.num("echo 0 > /sys/fs/cgroup/user/cgroup.procs; exec /bench/init spin 7000000000")
				}
				spin()
				for pair := range pairs {
					var with, without float64
					var c0, c1 cost
					one := func(stop bool) {
						if l != "none" {
							sig := "CONT"
							if stop {
								sig = "STOP"
							}
							_, _ = v.run("kill -" + sig + " $(cat /run/agent.pid)")
						}
						if stop {
							without = spin()
							return
						}
						if l != "none" {
							time.Sleep(1500 * time.Millisecond) // whatever piled up is sent before the clock runs
							c0, _ = v.cost()
						}
						with = spin()
						if l != "none" {
							c1, _ = v.cost()
						}
					}
					one(pair%2 == 0)
					one(pair%2 == 1)
					mu.Lock()
					n := (run-1)*pairs + pair + 1
					slow := 100 * (with/without - 1)
					put("busy"+tag, l, "slowdown of the user's work, a push per second (%)", n, slow)
					t.add("slowdown (%) | "+l, slow)
					put("busy"+tag, l, "user's work alone (ms)", n, without)
					t.add("user's work alone (ms) | "+l, without)
					if l != "none" {
						put("busy"+tag, l, "agent CPU during the user's work (ms)", n, c1.cpuMS-c0.cpuMS)
						t.add("agent CPU during the user's work (ms) | "+l, c1.cpuMS-c0.cpuMS)
					}
					mu.Unlock()
				}
			})
		}
		wg.Wait()
		for _, v := range m {
			v.stop()
		}
		s.reset()
	}
	t.print()
}

// ---- e: 128 MB and a quarter of a CPU

func small(a []string) {
	runs, first, tag := series(a, 20)
	quiet()
	s := listen(serverAddr)
	cg := os.Getenv("SLOW")
	if cg == "" {
		fmt.Println("no CPU limit possible here ($SLOW is empty)")
		os.Exit(1)
	}
	var t table
	keep := func(run int, l, m string, x float64) {
		if run > 0 {
			put("small"+tag, l, m, run, x)
			t.add(m+" | "+l, x)
		}
	}
	from := first
	if first == 1 {
		from = 0
	}
	for run := from; run < first+runs; run++ {
		for _, l := range rotate(append(variants(), "none"), run) {
			o := vmOpt{mode: "wait", agent: l, user: userWork, mem: 128, cgroup: cg}
			if l == "none" {
				o.mode = "none"
			}
			m := boot(0, o)
			_, err := m.waitFor("user-worked", 40*time.Second)
			if err != nil {
				fmt.Println("FAILED", l, run, err)
				m.stop()
				continue
			}
			at := func(n string) float64 { x, _ := m.event(n); return x }
			keep(run, l, "init to user's work done (ms)", at("user-worked")-at("init"))
			if l != "none" {
				keep(run, l, "agent start to first batch accepted (ms)", at("agent-accepted")-at("agent-start"))
				time.Sleep(1500 * time.Millisecond)
				if c, err := m.cost(); err == nil {
					total := m.num("awk '/^MemTotal/{print $2}' /proc/meminfo")
					keep(run, l, "PSS (kB)", c.pss)
					keep(run, l, "share of the guest's memory, PSS (%)", 100*c.pss/total)
					keep(run, l, "share of the guest's memory, cgroup peak (%)", 100*c.peak/total)
				} else {
					fmt.Println("FAILED", l, run, err)
				}
			}
			m.stop()
			s.reset()
			time.Sleep(1100 * time.Millisecond)
		}
	}
	t.print()
}

// ---- f: the server cannot be reached: packets disappear, nobody answers

func hole(on bool) {
	if on {
		must(exec.Command("nft", "table ip hole { chain in { type filter hook input priority 0; ip daddr 10.77.0.1 drop; }; }").Run())
	} else {
		must(exec.Command("nft", "delete table ip hole").Run())
	}
}

func outage(a []string) {
	runs, first, tag := series(a, 1)
	s := listen(serverAddr)
	var t table
	keep := func(run int, l, m string, x float64) { put("outage"+tag, l, m, run, x); t.add(m+" | "+l, x) }
	for run := first; run < first+runs; run++ {
		quiet()
		start := len(s.requests())
		m := together(variants(), run, beside("5000"))
		who := map[string]string{}
		for l, v := range m {
			who[fmt.Sprintf("172.16.%d.2", v.k)] = l
		}
		time.Sleep(30 * time.Second)
		for _, o := range []struct {
			name string
			d    time.Duration
		}{{"80 s", 80 * time.Second}, {"150 s", 150 * time.Second}} {
			before, at := map[string]cost{}, map[string]cost{}
			for l, v := range m {
				before[l] = must2(v.cost())
			}
			hole(true)
			from := time.Now()
			time.Sleep(o.d)
			for l, v := range m {
				at[l] = must2(v.cost())
			}
			hole(false)
			to := time.Now()
			time.Sleep(80 * time.Second) // the longest pause between attempts is 60 s + 20 %
			got, first := map[string]map[int64]bool{}, map[string]time.Time{}
			for _, r := range s.requests()[start:] {
				ip, _, _ := strings.Cut(r.from, ":")
				l := who[ip]
				if got[l] == nil {
					got[l] = map[int64]bool{}
				}
				if r.at.After(to) && first[l].IsZero() {
					first[l] = r.at
				}
				ts := r.body.times()
				if l == "today" {
					ts = nil
					for _, x := range r.body.Samples {
						ts = append(ts, x.T)
					}
				}
				for _, x := range ts {
					got[l][x] = true
				}
			}
			for l, v := range m {
				after := must2(v.cost())
				n := 0
				for x := range got[l] {
					if x > from.Unix() && x <= to.Unix() {
						n++
					}
				}
				keep(run, l, o.name+": samples taken in the outage that arrived", float64(n))
				keep(run, l, o.name+": PSS before (kB)", before[l].pss)
				keep(run, l, o.name+": PSS at its end (kB)", at[l].pss)
				keep(run, l, o.name+": PSS 80 s later (kB)", after.pss)
				keep(run, l, o.name+": CPU per minute (ms)", (at[l].cpuMS-before[l].cpuMS)/to.Sub(from).Minutes())
				if !first[l].IsZero() {
					keep(run, l, o.name+": first batch after the server is back (s)", first[l].Sub(to).Seconds())
				}
			}
		}
		for _, v := range m {
			v.stop()
		}
		s.reset()
	}
	t.print()
}
