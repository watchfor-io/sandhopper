package main

// Tables for the README out of results.csv, conformance.csv and where.csv.

import (
	"encoding/csv"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

func init() { commands["report"] = report }

func rows(file string) [][]string {
	f, err := os.Open(filepath.Join(out, file))
	if err != nil {
		return nil
	}
	defer f.Close()
	r := csv.NewReader(f)
	r.FieldsPerRecord = -1
	r.LazyQuotes = true
	return must2(r.ReadAll())
}

type line struct {
	title, scenario, metric, suffix string // suffix: the variant is "<language><suffix>"
	digits                          int
	minusNone                       string // subtract the median of this reference variant
	high                            bool   // more is better
}

var lines = []line{
	{"**a. Cold start.** Delay added to the user's work, agent beside it, ms", "cold", "init to user's work done (ms)", " beside", 1, "none", false},
	{"Delay added when the start waits for the first batch, ms", "cold", "init to user's work done (ms)", " wait", 1, "none", false},
	{"First batch accepted after the agent's start, nothing else running, ms", "cold", "agent start to first batch accepted (ms)", " wait", 1, "", false},
	{"The same with the user's work running, ms", "cold", "agent start to first batch accepted (ms)", " beside", 1, "", false},
	{"The same with a round trip of 20 ms, nothing else running, ms", "cold (20 ms round trip)", "agent start to first batch accepted (ms)", " wait", 1, "", false},
	{"Delay added by waiting, round trip of 20 ms, ms", "cold (20 ms round trip)", "init to user's work done (ms)", " wait", 1, "none", false},
	{"**b. Restore from a snapshot.** Load call to first batch with the new id, ms", "restore", "restore to first batch (ms)", "", 1, "", false},
	{"**c. Idle, a push every 15 s, after 5 min.** PSS, kB", "idle", "PSS (kB)", "", 0, "", false},
	{"RSS, kB", "idle", "RSS (kB)", "", 0, "", false},
	{"Private dirty memory, kB", "idle", "private dirty (kB)", "", 0, "", false},
	{"Peak of its cgroup, page cache included, kB", "idle", "cgroup peak (kB)", "", 0, "", false},
	{"CPU for the first 20 s, ms", "idle", "CPU for the first 20 s (ms)", "", 1, "", false},
	{"CPU per minute, ms", "idle", "CPU per minute (ms)", "", 1, "", false},
	{"Wake-ups per minute", "idle", "wake-ups per minute", "", 0, "", false},
	{"**d. Busy sandbox.** Slowdown of the user's work, a push every second, %", "busy", "slowdown of the user's work, a push per second (%)", "", 2, "", false},
	{"CPU taken from the user's work, a push every second, ms per 12 s", "busy", "agent CPU during the user's work (ms)", "", 1, "", false},
	{"**e. Small sandbox, 128 MB, ¼ CPU.** First batch accepted, ms", "small", "agent start to first batch accepted (ms)", "", 0, "", false},
	{"Share of the memory, PSS, %", "small", "share of the guest's memory, PSS (%)", "", 2, "", false},
	{"Share of the memory, cgroup peak, %", "small", "share of the guest's memory, cgroup peak (%)", "", 2, "", false},
	{"**f. Server unreachable for 80 s, a sample every 5 s.** Samples from that time that arrived afterwards", "outage", "80 s: samples taken in the outage that arrived", "", 0, "", true},
	{"The same for 150 s; the agents keep 20", "outage", "150 s: samples taken in the outage that arrived", "", 0, "", true},
	{"PSS before, kB", "outage", "80 s: PSS before (kB)", "", 0, "", false},
	{"PSS at the end of the 150 s, kB", "outage", "150 s: PSS at its end (kB)", "", 0, "", false},
	{"CPU per minute while unreachable, ms", "outage", "150 s: CPU per minute (ms)", "", 1, "", false},
	{"First batch after the server is back, s", "outage", "150 s: first batch after the server is back (s)", "", 0, "", false},
	{"**Hostile server.** PSS after 600 bad answers, kB", "hostile", "PSS after 600 hostile answers (kB)", "", 0, "", false},
	{"**g. File.** Size, kB", "file", "size (bytes)", "", 0, "", false},
	{"gzip -9, kB", "file", "gzip -9 (bytes)", "", 0, "", false},
	{"zstd -19, kB", "file", "zstd -19 (bytes)", "", 0, "", false},
	{"Size for arm64, kB", "file", "size arm64 (bytes)", "", 0, "", false},
	{"Build from nothing, s", "file", "build from nothing (s)", "", 1, "", false},
	{"Compiler and what else the build needs, unpacked, MB", "file", "toolchain (MB)", "", 0, "", false},
	{"Lines of our code", "file", "lines of code", "", 0, "", false},
	{"The same in kB", "file", "source (bytes)", "", 0, "", false},
	{"Packages of others in the binary", "file", "third-party packages", "", 0, "", false},
}

// no winner here: the differences are smaller than what two complete series differ by, or chance decides
var noWinner = map[string]bool{
	"init to user's work done (ms)": true, "slowdown of the user's work, a push per second (%)": true,
	"small agent start to first batch accepted (ms)": true, "80 s: samples taken in the outage that arrived": true,
	"150 s: samples taken in the outage that arrived": true, "150 s: first batch after the server is back (s)": true,
}

func report([]string) {
	data := map[string][]float64{}
	for _, r := range rows("results.csv") {
		v, _ := strconv.ParseFloat(r[4], 64)
		k := r[0] + "|" + r[1] + "|" + r[2]
		data[k] = append(data[k], v)
	}
	who := append(langs, "today")
	fmt.Println("| Scenario | n | Go | C | Rust | Zig | WatchFor host agent (Go) |\n|---|---|---|---|---|---|---|")
	for _, l := range lines {
		best, med, p95, n := -1, make([]float64, len(who)), make([]float64, len(who)), 0
		for i, w := range who {
			v := data[l.scenario+"|"+w+l.suffix+"|"+l.metric]
			// the host agent keeps its own interval (busy) and compresses its body, which the test server does not count (outage)
			if w == "today" && (l.scenario == "busy" || strings.Contains(l.metric, "that arrived")) {
				v = nil
				delete(data, l.scenario+"|"+w+l.suffix+"|"+l.metric)
			}
			if len(v) == 0 {
				continue
			}
			base, div := 0.0, 1.0
			if l.minusNone != "" {
				base = quantile(data[l.scenario+"|"+l.minusNone+"|"+l.metric], .5)
			}
			if strings.HasSuffix(l.metric, "(bytes)") {
				div = 1000
			}
			med[i], p95[i] = quantile(v, .5)/div-base, quantile(v, .95)/div-base
			if i < 4 {
				n = max(n, len(v))
				if best < 0 || (med[i] < med[best]) != l.high && med[i] != med[best] {
					best = i
				}
			}
		}
		fmt.Printf("| %s | %d |", l.title, n)
		for i, w := range who {
			if len(data[l.scenario+"|"+w+l.suffix+"|"+l.metric]) == 0 {
				fmt.Print(" – |")
				continue
			}
			f := func(x float64) string { return strconv.FormatFloat(x, 'f', l.digits, 64) }
			s := f(med[i])
			if i < 4 && best >= 0 && f(med[best]) == s && !noWinner[l.metric] && !noWinner[l.scenario+" "+l.metric] {
				s = "**" + s + "**"
			}
			if n > 2 {
				s += " (" + f(p95[i]) + ")"
			}
			fmt.Printf(" %s |", s)
		}
		fmt.Println()
	}
	for _, file := range []string{"conformance.csv", "where.csv"} {
		fmt.Println()
		if file == "where.csv" {
			fmt.Println("| Runs where | Go | C | Rust | Zig |\n|---|---|---|---|---|")
		} else {
			fmt.Println("| Test | Go | C | Rust | Zig |\n|---|---|---|---|---|")
		}
		var order []string
		m := map[string]map[string]string{}
		for _, r := range rows(file) {
			lang, test := r[0], r[1]
			if file == "where.csv" {
				lang, test = r[1], r[0]
			}
			if m[test] == nil {
				m[test] = map[string]string{}
				order = append(order, test)
			}
			m[test][lang] = r[2]
			if r[2] == "FAIL" || r[2] == "FAILS" {
				m[test][lang] = "**" + r[2] + "**"
			}
		}
		for _, t := range order {
			fmt.Printf("| %s | %s | %s | %s | %s |\n", t, m[t]["go"], m[t]["c"], m[t]["rust"], m[t]["zig"])
		}
	}
}
