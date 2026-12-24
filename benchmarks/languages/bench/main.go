// Command bench tests and measures the four agents: conformance first, then the scenarios.
// Everything it needs comes from $OUT (binaries, guest image, CA); every single run ends up in $OUT/results.csv.
package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
)

var (
	out      = os.Getenv("OUT")
	langs    = []string{"go", "c", "rust", "zig"}
	commands = map[string]func([]string){}
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "bench:", err)
		os.Exit(1)
	}
}
func must2[T any](v T, err error) T { must(err); return v }

func main() {
	if out == "" || len(os.Args) < 2 || commands[os.Args[1]] == nil {
		fmt.Fprintln(os.Stderr, "usage: OUT=dir bench ca|conform|vmconform|cold|restore|idle|busy|small|outage|sizes|where|report …")
		os.Exit(2)
	}
	must(os.MkdirAll(filepath.Join(out, "work"), 0o755))
	commands[os.Args[1]](os.Args[2:])
}

func bin(lang string) string  { return filepath.Join(out, "bin", lang) }
func work(name string) string { return filepath.Join(out, "work", name) }

func load1() float64 {
	b, _ := os.ReadFile("/proc/loadavg")
	v, _ := strconv.ParseFloat(strings.Fields(string(b) + " 0")[0], 64)
	return v
}

// quiet waits until nothing heavy runs next to the measurement, at most three minutes, and says what it found.
func quiet() {
	for range 18 {
		if load1() < 4 {
			break
		}
		time.Sleep(10 * time.Second)
	}
	fmt.Printf("load before the series: %.2f\n", load1())
}

var csvMu sync.Mutex

// put writes one measured value: scenario, variant, metric with its unit, run number, value, load of the machine.
func put(scenario, variant, metric string, run int, v float64) {
	csvMu.Lock()
	defer csvMu.Unlock()
	f := must2(os.OpenFile(filepath.Join(out, "results.csv"), os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644))
	fmt.Fprintf(f, "%q,%q,%q,%d,%s,%.2f\n", scenario, variant, metric, run, strconv.FormatFloat(v, 'f', -1, 64), load1())
	must(f.Close())
}

func quantile(v []float64, p float64) float64 {
	s := append([]float64(nil), v...)
	sort.Float64s(s)
	x := p * float64(len(s)-1)
	i := int(x)
	if i+1 >= len(s) {
		return s[len(s)-1]
	}
	return s[i] + (x-float64(i))*(s[i+1]-s[i])
}

type table struct {
	order []string
	v     map[string][]float64
}

func (t *table) add(key string, v float64) {
	if t.v == nil {
		t.v = map[string][]float64{}
	}
	if t.v[key] == nil {
		t.order = append(t.order, key)
	}
	t.v[key] = append(t.v[key], v)
}
func (t *table) print() {
	sort.SliceStable(t.order, func(i, j int) bool { return metricOf(t.order[i]) < metricOf(t.order[j]) })
	for _, k := range t.order {
		v := t.v[k]
		fmt.Printf("%-74s n=%-3d median %10.2f  p95 %10.2f  min %10.2f  max %10.2f\n", k, len(v), quantile(v, .5), quantile(v, .95), quantile(v, 0), quantile(v, 1))
	}
}
func metricOf(k string) string { _, m, _ := strings.Cut(k, " | "); return m }

// die with us, whatever happens
func leash(c *exec.Cmd) *exec.Cmd {
	c.SysProcAttr = &syscall.SysProcAttr{Pdeathsig: syscall.SIGKILL}
	return c
}
