package main

// Firecracker microVMs, driven over the API socket. Guest k sits on tap k: 172.16.k.2, the host is 10.77.0.1.

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"
)

const serverAddr = "10.77.0.1:443"

type vm struct {
	k      int
	dir    string
	p      *agent
	mu     sync.Mutex
	events map[string]float64 // guest clock, ms since its boot
	l      net.Listener
}

type vmOpt struct {
	mode, agent, user string // mode: none, beside, wait
	mem               int
	env               []string
	cgroup            string // of the whole VM
	cores             string // host CPUs to pin it to
}

func agentCmd(lang string) string {
	if lang == "today" {
		return "/bench/today,run"
	}
	return "/bench/" + lang
}

func newVM(k int, o vmOpt, args ...string) *vm {
	v := &vm{k: k, dir: work(fmt.Sprintf("vm%d", k)), events: map[string]float64{}}
	must(os.RemoveAll(v.dir))
	must(os.MkdirAll(v.dir, 0o755))
	v.l = must2(net.Listen("unix", v.dir+"/v.sock_5000"))
	go func() {
		for {
			c, err := v.l.Accept()
			if err != nil {
				return
			}
			go func() {
				for s := bufio.NewScanner(c); s.Scan(); {
					if w, t, ok := strings.Cut(s.Text(), " "); ok {
						x, _ := strconv.ParseFloat(t, 64)
						v.mu.Lock()
						if _, dup := v.events[w]; !dup {
							v.events[w] = x
						}
						v.mu.Unlock()
					}
				}
			}()
		}
	}()
	line := append([]string{bin("firecracker"), "--api-sock", "api.sock"}, args...)
	if o.cores != "" {
		line = append([]string{"taskset", "-c", o.cores}, line...)
	}
	if o.cgroup != "" {
		line = append([]string{"sh", "-c", `echo $$ > "$0/cgroup.procs" && exec "$@"`, o.cgroup}, line...)
	}
	c := exec.Command(line[0], line[1:]...)
	c.Dir = v.dir
	v.p = startCmd(c)
	return v
}

func boot(k int, o vmOpt) *vm {
	if o.mem == 0 {
		o.mem = 512
	}
	if o.mode == "" {
		o.mode = "none"
	}
	args := []string{"console=ttyS0 reboot=k panic=1 pci=off quiet loglevel=1 psi=1 i8042.noaux i8042.nomux i8042.dumbkbd init=/bench/init",
		fmt.Sprintf("ip=172.16.%d.2::172.16.%d.1:255.255.255.0:sandbox:eth0:off", k, k), "MODE=" + o.mode}
	if o.mode != "none" {
		args = append(args, "AGENT="+agentCmd(o.agent), "WATCHFOR_URL=https://"+name, "WATCHFOR_TOKEN=made-up-token")
	}
	if o.user != "" {
		args = append(args, "USERCMD="+o.user)
	}
	conf := map[string]any{
		"boot-source":        map[string]any{"kernel_image_path": filepath.Join(out, "img/vmlinux"), "boot_args": strings.Join(append(args, o.env...), " ")},
		"drives":             []any{map[string]any{"drive_id": "root", "path_on_host": filepath.Join(out, "img/root.ext4"), "is_root_device": true, "is_read_only": true}},
		"machine-config":     map[string]any{"vcpu_count": 1, "mem_size_mib": o.mem},
		"network-interfaces": []any{map[string]any{"iface_id": "eth0", "host_dev_name": fmt.Sprintf("tap%d", k), "guest_mac": fmt.Sprintf("06:00:ac:10:%02x:02", k)}},
		"vsock":              map[string]any{"guest_cid": 3, "uds_path": "v.sock"},
		"entropy":            map[string]any{},
	}
	f := filepath.Join(work(""), fmt.Sprintf("vm%d.json", k))
	must(os.WriteFile(f, must2(json.Marshal(conf)), 0o644))
	return newVM(k, o, "--config-file", f)
}

func (v *vm) event(n string) (float64, bool) {
	v.mu.Lock()
	defer v.mu.Unlock()
	x, ok := v.events[n]
	return x, ok
}

// waitFor an event of the guest; d is the patience.
func (v *vm) waitFor(n string, d time.Duration) (float64, error) {
	for t := time.Now(); time.Since(t) < d; time.Sleep(time.Millisecond) {
		if x, ok := v.event(n); ok {
			return x, nil
		}
		if _, dead := v.p.ended(0); dead {
			return 0, fmt.Errorf("the VM ended: %s %s", v.p.out.String(), v.p.err.String())
		}
	}
	v.mu.Lock()
	defer v.mu.Unlock()
	return 0, fmt.Errorf("no %q in %v, seen %v", n, d, v.events)
}

// run a shell command in the guest.
func (v *vm) run(cmd string) (string, error) {
	c, err := net.DialTimeout("unix", v.dir+"/v.sock", time.Second)
	if err != nil {
		return "", err
	}
	defer c.Close()
	_ = c.SetDeadline(time.Now().Add(60 * time.Second))
	_, _ = io.WriteString(c, "CONNECT 1024\n")
	r := bufio.NewReader(c)
	if l, err := r.ReadString('\n'); err != nil || !strings.HasPrefix(l, "OK") {
		return "", fmt.Errorf("vsock: %q %v", l, err)
	}
	_, _ = io.WriteString(c, strings.ReplaceAll(cmd, "\n", " ")+"\n")
	b, err := io.ReadAll(r)
	return string(b), err
}
func (v *vm) num(cmd string) float64 {
	s, err := v.run(cmd)
	x, e2 := strconv.ParseFloat(strings.TrimSpace(s), 64)
	if err != nil || e2 != nil {
		fmt.Fprintf(os.Stderr, "guest command %q: %q %v\n", cmd, s, err)
		return -1
	}
	return x
}

func (v *vm) api(method, path string, body any) error {
	h := http.Client{Transport: &http.Transport{DialContext: func(context.Context, string, string) (net.Conn, error) { return net.Dial("unix", v.dir+"/api.sock") }, DisableKeepAlives: true}}
	req := must2(http.NewRequest(method, "http://fc"+path, bytes.NewReader(must2(json.Marshal(body)))))
	r, err := h.Do(req)
	if err != nil {
		return err
	}
	defer r.Body.Close()
	if b, _ := io.ReadAll(r.Body); r.StatusCode >= 300 {
		return fmt.Errorf("%s: %s", path, b)
	}
	return nil
}

func (v *vm) snapshot(prefix string) error {
	if err := v.api("PATCH", "/vm", map[string]any{"state": "Paused"}); err != nil {
		return err
	}
	return v.api("PUT", "/snapshot/create", map[string]any{"snapshot_type": "Full", "snapshot_path": prefix + ".state", "mem_file_path": prefix + ".mem"})
}

// restore starts a VM from a snapshot and returns when the load began.
func restore(k int, prefix string) (*vm, time.Time, error) {
	v := newVM(k, vmOpt{})
	for t := time.Now(); time.Since(t) < 2*time.Second; time.Sleep(time.Millisecond) {
		if c, err := net.Dial("unix", v.dir+"/api.sock"); err == nil {
			c.Close()
			break
		}
	}
	t := time.Now()
	err := v.api("PUT", "/snapshot/load", map[string]any{"snapshot_path": prefix + ".state", "mem_backend": map[string]any{"backend_type": "File", "backend_path": prefix + ".mem"}, "resume_vm": true,
		"network_overrides": []any{map[string]any{"iface_id": "eth0", "host_dev_name": fmt.Sprintf("tap%d", k)}}})
	return v, t, err
}

func (v *vm) stop() {
	v.p.kill()
	v.l.Close()
}

// ---- what a process in the guest costs; one shell command, so that it disturbs little

type cost struct{ pss, rss, dirty, cg, peak, cpuMS, wakeups float64 }

const costCmd = `p=$(cat /run/agent.pid); awk '/^Pss:/{p=$2}/^Rss:/{r=$2}/^Private_Dirty:/{d=$2}END{printf "%d %d %d ",p,r,d}' /proc/$p/smaps_rollup; cat /sys/fs/cgroup/agent/memory.current /sys/fs/cgroup/agent/memory.peak | tr '\n' ' '; awk '/^usage_usec/{printf "%d ",$2}' /sys/fs/cgroup/agent/cpu.stat; cat /proc/$p/task/*/status | awk '/^voluntary_ctxt/{n+=$2}END{print n}'`

func (v *vm) cost() (c cost, err error) {
	s, err := v.run(costCmd)
	if err != nil {
		return c, err
	}
	var us float64
	if n, _ := fmt.Sscan(s, &c.pss, &c.rss, &c.dirty, &c.cg, &c.peak, &us, &c.wakeups); n != 7 {
		return c, fmt.Errorf("cost: %q", s)
	}
	c.cg, c.peak, c.cpuMS = c.cg/1024, c.peak/1024, us/1000
	return c, nil
}
