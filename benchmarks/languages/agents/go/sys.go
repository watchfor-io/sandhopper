//go:build linux

package main

import (
	"encoding/binary"
	"os"
	"syscall"
	"time"
	"unsafe"
)

func setIdle(tid int) syscall.Errno {
	var param int32
	_, _, e := syscall.Syscall(syscall.SYS_SCHED_SETSCHEDULER, uintptr(tid), 5, uintptr(unsafe.Pointer(&param)))
	return e
}

type pollfd struct {
	fd      int32
	ev, rev int16
}

// watchGeneration reports a restored snapshot: the hypervisor bumps a counter in the vmclock page and wakes poll(2).
func watchGeneration(ch chan<- struct{}) {
	f, err := os.Open("/dev/vmclock0")
	if err != nil {
		return
	}
	p, err := syscall.Mmap(int(f.Fd()), 0, os.Getpagesize(), syscall.PROT_READ, syscall.MAP_SHARED)
	if err != nil {
		return
	}
	gen := func() uint64 { return binary.LittleEndian.Uint64(p[104:]) + binary.LittleEndian.Uint64(p[16:]) }
	seen, polls := gen(), true
	for {
		if polls {
			t := time.Now()
			pf := pollfd{int32(f.Fd()), 1, 0}
			n, _, _ := syscall.Syscall6(syscall.SYS_PPOLL, uintptr(unsafe.Pointer(&pf)), 1, 0, 0, 0, 0)
			if n > 0 {
				var b [256]byte
				_, _ = syscall.Read(int(f.Fd()), b[:]) // clears the readiness
			}
			if gen() == seen && time.Since(t) < time.Millisecond {
				polls = false // an old driver answers at once
			}
		} else {
			time.Sleep(every)
		}
		if n := gen(); n != seen {
			seen = n
			ch <- struct{}{}
		}
	}
}
