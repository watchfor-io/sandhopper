package main

// Conformance tests that need a machine of their own: restored snapshots, name lookup, an ordinary small VM.

import (
	"crypto/elliptic"
	"encoding/binary"
	"errors"
	"fmt"
	"net"
	"strings"
	"sync/atomic"
	"time"
)

func init() { commands["vmconform"] = vmconform }

const other = "ingest.example" // known to the name server only

// resolver is a DNS server with one answer. how: ok, silent, nxdomain, junk.
type resolver struct {
	c   net.PacketConn
	how atomic.Value
	n   atomic.Int64
}

func dns() *resolver {
	r := &resolver{c: must2(net.ListenPacket("udp4", "10.77.0.1:53"))}
	r.how.Store("ok")
	go func() {
		b := make([]byte, 1500)
		for {
			n, from, err := r.c.ReadFrom(b)
			if err != nil {
				return
			}
			r.n.Add(1)
			end := 12
			for end < n && b[end] != 0 {
				end += int(b[end]) + 1
			}
			end += 5
			if end > n {
				continue
			}
			qtype := binary.BigEndian.Uint16(b[end-4:])
			a := append([]byte(nil), b[:end]...)
			a[2], a[3] = 0x81, 0x80
			clear(a[6:12])
			switch r.how.Load() {
			case "silent":
				continue
			case "nxdomain":
				a[3] = 0x83
			case "junk":
				a = append(a, 0xc0, 0xff, 0xc0, 0xff, 1, 2, 3)
				a[7] = 40
			default:
				if qtype == 1 {
					a[7] = 1
					a = append(a, 0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 77, 0, 1)
				}
			}
			_, _ = r.c.WriteTo(a, from)
		}
	}()
	return r
}

func vmTests(l string, s *server, d *resolver) map[string]error {
	res := map[string]error{}
	do := func(name string, f func() error) { res[name] = f(); s.set(func() { s.reqs = nil }); s.reset() }

	do(vmNames[0], func() error {
		m := boot(0, vmOpt{mode: "beside", agent: l, env: []string{"WATCHFOR_EVERY_MS=2000"}})
		defer m.stop()
		r := s.wait(3, 10*time.Second)
		if len(r) < 3 {
			return errors.New("no batches")
		}
		b := &r[2].body
		if b.Host.Arch != "amd64" || len(b.Host.ID) != 16 {
			return fmt.Errorf("host %+v", b.Host)
		}
		return errors.Join(sameNames(b, always, rates, psi, []string{"cpu.steal_pct"}, optional(b, "disk.inodes_used_pct")), near("cpu.cores", b.get("cpu.cores"), 1, 0), near("vm.restores", b.get("vm.restores"), 0, 0),
			near("mem.total_bytes", b.get("mem.total_bytes"), m.num("awk '/^MemTotal/{print $2*1024}' /proc/meminfo"), 0))
	})
	do(vmNames[1], func() error {
		prefix := snapshotOf(l, s)
		old := s.requests()[0].body.Host.ID
		seen := map[string]bool{old: true}
		for i := range 3 { // three clones of one snapshot
			n := len(s.requests())
			m, _, err := restore(0, prefix)
			if err != nil {
				return err
			}
			r := s.wait(n+1, 5*time.Second)
			m.stop()
			s.reset()
			if len(r) <= n {
				return errors.New("no batch after the restore")
			}
			h, b := r[n].body.Host, &r[n].body
			if seen[h.ID] || len(h.ID) != 16 || h.Tags["restored_from"] != old || h.Tags["why"] != "restore" {
				return fmt.Errorf("clone %d: %+v, the snapshot had %s", i, h, old)
			}
			seen[h.ID] = true
			if err := errors.Join(sameNames(b, always, psi, optional(b, "disk.inodes_used_pct")), near("vm.restores", b.get("vm.restores"), 1, 0)); err != nil {
				return err
			}
		}
		return nil
	})
	lookup := func(resolvConf, how string, want bool) error {
		d.how.Store(how)
		m := boot(0, vmOpt{})
		defer m.stop()
		if _, err := m.waitFor("up", 10*time.Second); err != nil {
			return err
		}
		if resolvConf != "" {
			if _, err := m.run("printf '" + resolvConf + "' > /run/r; mount --bind /run/r /etc/resolv.conf"); err != nil {
				return err
			}
		}
		out, err := m.run("WATCHFOR_CHECK=1 WATCHFOR_TOKEN=x WATCHFOR_URL=https://" + other + " timeout 30 /bench/" + l + " 2>&1 >/dev/null; echo exit=$?")
		if err != nil {
			return err
		}
		out = strings.TrimSpace(strings.ReplaceAll(out, "\n", " "))
		if ok := strings.HasSuffix(out, "exit=0"); ok != want || (!want && !strings.HasSuffix(out, "exit=1")) {
			return errors.New(out)
		}
		return nil
	}
	do(vmNames[2], func() error { return lookup("", "ok", true) })
	do(vmNames[3], func() error { return lookup("# made by hand\\nsearch lab\\nnameserver 10.77.0.1", "ok", true) })
	do(vmNames[4], func() error {
		return errors.Join(lookup("", "nxdomain", false), lookup("", "junk", false), lookup("", "silent", false), lookup("# empty\\n", "ok", false))
	})
	return res
}

var vmNames = []string{
	"VM: exact names, one CPU, the guest's memory, a random id",
	"VM: three clones of a snapshot: new id each, restored_from, no rates",
	"VM: host name found through the name server of resolv.conf",
	"VM: resolv.conf with a search line and no newline at its end",
	"VM: no name server, no such name, silent or lying name server: clean error",
}

func vmconform(who []string) {
	if len(who) == 0 {
		who = langs
	}
	s := listen(serverAddr)
	now := time.Now()
	two := chain(issue(theCA(), other, false, ec(elliptic.P256()), now.Add(-time.Hour), now.Add(time.Hour)))
	s.conf.Certificates = append(s.conf.Certificates, two)
	d := dns()
	for _, l := range who {
		r := vmTests(l, s, d)
		for _, n := range vmNames {
			record(l, n, r[n])
		}
	}
}
