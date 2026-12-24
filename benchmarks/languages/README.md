# One small agent in four languages: Go, C, Rust, Zig

The same monitoring agent, written four times from one page of rules ([SPEC.md](SPEC.md)), then tested and measured side by side.
It lives inside a sandbox (a microVM or a container), reads CPU, memory, pressure, disk, network and processes from the kernel, and
sends them over HTTPS every 15 seconds. The question: which language costs the sandbox least, and runs everywhere without trouble?

## Result

**Rust.** It passed every test. It starts and recovers from a snapshot as fast as the fastest, holds 1.3 MB of memory (Go: 6.2 MB),
and code that sits next to untrusted programs gets memory safety from the compiler.

- **C** passed every test, needs 0.7 MB and has the smallest file (344 kB), but each parser in it is guarded by our care alone. That buys
  0.7 MB of memory compared with Rust.
- **Zig** needs the least memory (0.6 MB) and CPU, but its TLS library accepts a forged certificate chain (see below). Until that is
  fixed it cannot be used.
- **Go** passed every test and is the easiest to build and to look after. It pays with 5 MB more memory, a file 3.4 times as
  large and about eight times as many wake-ups.
- **The language matters less than the design.** The existing WatchFor host agent, also Go but made for servers, needs 18 MB and
  51 ms to its first batch. The small Go agent needs 6 MB and 15 ms. Most of the gain is there; Rust adds the rest.

What would change this answer is [at the end](#what-would-change-the-answer).

## Scenarios

Median, 95th percentile in brackets, n = runs per language. The best of the four is bold; no bold means that the differences are noise or
chance. The last column is a reference: a bigger program that does more. "–": not measured or not comparable. 1 kB = 1000 bytes for files,
1024 for memory.

| Scenario | n | Go | C | Rust | Zig | WatchFor host agent (Go) |
|---|---|---|---|---|---|---|
| **a. Cold start.** Delay added to the user's work, agent beside it, ms | 25 | 5.4 (14.5) | 1.1 (4.3) | 1.5 (7.9) | 0.7 (4.7) | 4.0 (30.0) |
| Delay added when the start waits for the first batch, ms | 25 | 7.1 (11.3) | 3.3 (10.7) | 2.1 (7.1) | 2.9 (8.3) | 48.5 (70.5) |
| First batch accepted after the agent's start, nothing else running, ms | 25 | 15.0 (18.5) | 13.0 (16.5) | **12.0** (15.7) | 12.3 (15.6) | 51.3 (56.0) |
| The same with the user's work running, ms | 25 | 168.0 (225.2) | **35.1** (56.4) | 39.6 (80.7) | 35.3 (59.7) | 255.6 (261.3) |
| The same with a round trip of 20 ms, nothing else running, ms | 25 | 95.6 (99.2) | 93.3 (94.9) | **92.2** (92.7) | 92.6 (96.2) | 132.6 (168.6) |
| Delay added by waiting, round trip of 20 ms, ms | 25 | 102.8 (137.8) | 97.5 (137.6) | 98.7 (128.4) | 97.4 (105.6) | 140.7 (264.6) |
| **b. Restore from a snapshot.** Load call to first batch with the new id, ms | 25 | 11.3 (13.5) | 11.1 (14.7) | **9.4** (11.0) | 10.9 (14.0) | 28002.2 (28002.3) |
| **c. Idle, a push every 15 s, after 5 min.** PSS, kB | 3 | 6208 (6291) | 660 (664) | 1320 (1324) | **612** (616) | 18440 (18530) |
| RSS, kB | 3 | 6212 (6295) | 664 (668) | 1324 (1328) | **620** (624) | 18444 (18534) |
| Private dirty memory, kB | 3 | 1872 (1955) | 324 (328) | **116** (116) | 208 (212) | 9172 (9255) |
| Peak of its cgroup, page cache included, kB | 3 | 7152 (7202) | 1008 (1008) | 1948 (1948) | **1004** (1004) | 21136 (21186) |
| CPU for the first 20 s, ms | 3 | 8.1 (8.9) | 5.2 (5.3) | **3.9** (4.0) | 4.2 (4.5) | 41.6 (42.4) |
| CPU per minute, ms | 3 | 3.6 (3.9) | 2.4 (2.7) | 2.5 (2.6) | **2.1** (2.3) | 11.7 (12.9) |
| Wake-ups per minute | 3 | 60 (76) | **8** (8) | **8** (8) | **8** (8) | 70 (117) |
| **d. Busy sandbox.** Slowdown of the user's work, a push every second, % | 24 | 0.09 (1.39) | 0.05 (0.98) | 0.05 (1.09) | -0.10 (0.87) | – |
| CPU taken from the user's work, a push every second, ms per 12 s | 24 | 9.4 (10.1) | 6.9 (7.8) | 6.8 (8.0) | **5.9** (6.7) | – |
| **e. Small sandbox, 128 MB, ¼ CPU.** First batch accepted, ms | 20 | 66 (70) | 62 (67) | 60 (65) | 38 (65) | 180 (266) |
| Share of the memory, PSS, % | 20 | 5.65 (5.77) | 0.62 (0.62) | 1.22 (1.24) | **0.57** (0.57) | 14.67 (14.79) |
| Share of the memory, cgroup peak, % | 20 | 6.37 (6.48) | 1.03 (1.03) | 1.79 (1.80) | **0.98** (0.99) | 16.52 (16.76) |
| **f. Server unreachable for 80 s, a sample every 5 s.** Samples from that time that arrived afterwards | 2 | 13 | 13 | 13 | 12 | – |
| The same for 150 s; the agents keep 20 | 2 | 18 | 16 | 16 | 17 | – |
| PSS before, kB | 2 | 6218 | 664 | 1322 | **608** | 17372 |
| PSS at the end of the 150 s, kB | 2 | 6328 | 756 | 1358 | **720** | 18436 |
| CPU per minute while unreachable, ms | 2 | 8.2 | 5.5 | 5.5 | **4.9** | 10.4 |
| First batch after the server is back, s | 2 | 10 | 20 | 22 | 15 | 20 |
| **Hostile server.** PSS after 600 bad answers, kB | 1 | 6924 | 780 | 1560 | **768** | – |
| **g. File.** Size, kB | 1 | 4702 | **344** | 1393 | 416 | 10334 |
| gzip -9, kB | 1 | 1990 | **176** | 752 | 186 | 4158 |
| zstd -19, kB | 1 | 1727 | **161** | 691 | 165 | 3522 |
| Size for arm64, kB | 1 | 4326 | **306** | 1152 | 358 | – |
| Build from nothing, s | 3 | **4.4** (4.4) | 12.8 (13.2) | 15.5 (16.0) | 15.9 (16.5) | – |
| Compiler and what else the build needs, unpacked, MB | 1 | **282** | 463 | 1374 | 412 | – |
| Lines of our code | 1 | 732 | **440** | 685 | 803 | – |
| The same in kB | 1 | **18** | 24 | 28 | 30 | – |
| Packages of others in the binary | 1 | **0** | 1 | 11 | **0** | – |

How to read it:

- **Cold start, delay:** C, Rust and Zig are equal within the noise. The user's work takes about 211 ms, and two complete series on the same
  day differed by up to 5 ms in this row. Go was 4 to 5 ms behind the best in both.
- **First batch while the user's work runs:** the agent has the lowest priority and gets the CPU only when the user's process waits.
  C, Rust and Zig fit into the first gaps. Go needs more CPU time and mostly ends up behind the user's work.
- **20 ms round trip:** four round trips (address lookup of the fresh VM, TCP, TLS 1.3, request) make 80 of the 92–96 ms. The network
  decides here, not the language.
- **Busy sandbox:** even with a push every second the slowdown cannot be told from zero. The control without any agent shows the same
  spread. The honest number is the CPU time: 6 to 10 ms in 12 s, which is 0.05 to 0.08 %. At the normal rate it is a fifteenth of that.
- **¼ CPU:** the limit works in steps of 100 ms, so a start takes either about 11 ms or about 63 ms, whatever the language. The median only
  says which of the two came up more often.
- **Unreachable server:** in the 80 s nothing was lost. An attempt that hangs for 5 s delays the next sample, so 12 or 13 were taken instead of
  16. In the 150 s the buffer of 20 was full and dropped the oldest, as the rules ask; some of the 20 are from after the outage. When the
  first batch arrives depends on the pause between attempts, which has a random part.
- **Restore:** the host agent does not notice a restore. It keeps the id of the snapshot, so two copies look like one machine, and
  its next batch comes 28 s later.

## Tests

One set of tests for all four, run before anything was measured. A failed test stays in the table.

| Test | Go | C | Rust | Zig |
|---|---|---|---|---|
| VM: exact names, one CPU, the guest's memory, a random id | pass | pass | pass | pass |
| VM: three clones of a snapshot: new id each, restored_from, no rates | pass | pass | pass | pass |
| VM: host name found through the name server of resolv.conf | pass | pass | pass | pass |
| VM: resolv.conf with a search line and no newline at its end | pass | pass | pass | **FAIL** |
| VM: no name server, no such name, silent or lying name server: clean error | pass | pass | pass | pass |
| body: exact names, JSON, number format, tags | pass | pass | pass | pass |
| values agree with /proc read by the test | pass | pass | pass | pass |
| accepts valid chains: P-256, P-384, RSA, intermediates, RSA-4096 root | pass | pass | pass | pass |
| refuses: unknown CA, self-signed, wrong host, expired, not yet valid | pass | pass | pass | pass |
| refuses a certificate signed by an ordinary certificate (not a CA) | pass | pass | pass | **FAIL** |
| refuses TLS 1.2; the token is not sent | pass | pass | pass | pass |
| first push at once, second sample after 1 s, one connection | pass | pass | pass | pass |
| server closed the idle connection: sent again at once, nothing lost | pass | pass | pass | pass |
| backoff 1, 2, 4 s with ±20 %, up to the cap | pass | pass | pass | pass |
| 500, 429, 401, 503: the batches are kept and arrive later | pass | pass | pass | pass |
| 400, 413, 422: the batches are thrown away | pass | pass | pass | pass |
| server away for 25 samples: the newest 20 arrive, the oldest are dropped | pass | pass | pass | pass |
| SIGTERM: last batch with why=end, TLS goodbye, exit 0 | pass | pass | pass | pass |
| SIGTERM while the server is silent: gone within 3.5 s | pass | pass | pass | pass |
| a server that answers one byte at a time does not hold it for more than 5 s | pass | pass | pass | pass |
| settings: no http://, no 256 characters, no quotes in the id | pass | pass | pass | pass |
| lowest CPU priority for every thread | pass | pass | pass | pass |
| container: its limits, its CPU use, throttling as the kernel counts it | pass | pass | pass | pass |
| container: an OOM kill is counted, the agent survives | pass | pass | pass | pass |
| container: processes and zombies are counted | pass | pass | pass | pass |
| container: read-only root, the writable mount is found, its label cut to 64 bytes | pass | pass | pass | pass |
| 600 hostile answers and silent servers: alive, at most 512 kB more memory, recovers | pass | pass | pass | pass |

**The two failures of Zig 0.17.1** are both in its standard library, not in the agent:

1. *A certificate signed by an ordinary certificate is accepted.* Anyone who owns a normal certificate under a CA the agent trusts can
   sign one for the server's name with it. The agent then sends its data and its token to them. This is known upstream
   ([issue 37353](https://codeberg.org/ziglang/zig/issues/37353)).
2. *An `/etc/resolv.conf` without a newline at its end* gives `ResolvConfParseFailed`, so the host name is not found.

**What the tests found in our own code** (fixed in all versions measured here):

- All four sent an empty body after a refused batch.
- Go started its one-second timer too late and did not shorten long labels.
- C used twice the CPU on a machine with many processes, and its memory grew with every new connection, from 0.7 to 5.8 MB after 2000 of them.
  Neither is the fault of the language or of mbedTLS: the C library that `zig cc` 0.17 links is partly rewritten in Zig. Its `strspn` measures the
  whole rest of the string at every call, and its `malloc` kept the memory although every byte had been freed. The agent now splits words itself and
  mbedTLS works in a fixed pool; both problems are gone. A build with musl's own library was not tested. Only a long test shows such a thing.

## Where it runs

| Runs where | Go | C | Rust | Zig |
|---|---|---|---|---|
| Debian 12 container (glibc) | works | works | works | works |
| Ubuntu 20.04 container (old userland) | works | works | works | works |
| Alpine container (musl) | works | works | works | works |
| scratch-like container (no shell) | works | works | works | works |
| read-only root, user 12345, no capabilities | works | works | works | works |
| no /etc/ssl | works | works | works | works |
| container limited to 16 MB and 8 processes | works | works | works | works |
| no /sys/fs/cgroup, no /proc/pressure | works | works | works | works |
| arm64 (qemu-user) | works | works | works | works |

All eight files (four languages, x86-64 and arm64) are static: no libc, no loader, nothing to install. The CA is inside the binary.

Oldest Linux kernel, **read in the documentation, not tested**: Go 3.2. Zig builds for 5.10 and later by default. Rust names only the
musl version (1.2.5) for this target, no kernel. For C it depends on musl and the agent's own calls. The kernels used here were 6.1 and 7.0.


## Strengths and weak spots

### Go

- **For:** TLS, certificates and name lookup are in the standard library, kept by one team. No packages of others. Memory-safe. One command
  builds for arm64. Easiest to find people for.
- **Against:** the runtime: 6 MB instead of about 1, several threads, 60 to 80 wake-ups a minute instead of 8. Two thirds of the memory are the file
  itself, mapped. Garbage collector settings brought private memory from 3.7 to 2.4 MB; there is little left to gain.
- **Upkeep:** a new build for every security release of Go that touches crypto/tls.

### C

- **For:** the smallest file, the least memory together with Zig, and one library that is made for small devices.
- **Against:** no memory safety. The agent parses process names chosen by untrusted programs and answers from the network; one wrong length is a
  hole. 600 hostile answers did not break it, which is evidence and not proof. mbedTLS needed the most setup: a hand-picked configuration of about 50
  lines, an option marked experimental for the random numbers, and a memory pool because of the `malloc` problem above.
- **Upkeep:** mbedTLS 3.6 gets security fixes until March 2027, so a move to 4.1 (until March 2029) would come first. No post-quantum key
  exchange in 3.6. Licence Apache-2.0 or GPL-2.0-or-later.

### Rust

- **For:** memory safety without a runtime, the least private memory of all (0.1 MB), fast start. rustls itself forbids `unsafe`. The agent has 8
  `unsafe` blocks, all around system calls.
- **Against:** 11 packages of others in the binary. One of them, ring, is C and assembler inside, so a C compiler is needed as well, also for
  arm64 (here `zig cc` does it). The largest toolchain: 1.4 GB unpacked for both architectures, with `zig cc`.
- **Upkeep:** watch the packages (`cargo audit` or similar, not run here). ring has no post-quantum key exchange and rustls now marks it as
  deprecated for that reason; the alternative, aws-lc-rs, is bigger and was not measured. Licences: MIT, Apache-2.0, ISC, BSD-3-Clause.

### Zig

- **For:** the least memory and CPU time, a file nearly as small as C's, one toolchain that also cross-compiles C. TLS in the standard library.
- **Against:** the certificate hole above. Version 0.17: language and library still change with every release. The small build has no bounds checks;
  `ReleaseSafe` keeps them for twice the size. The client also offers TLS 1.2 and cannot be told not to; the agent checks afterwards.
- **Upkeep:** we would have to follow the TLS code ourselves, or patch it.

## What would change the answer

- **Nobody wants to look after Rust.** Then Go. 5 MB is 1 % of a 512 MB sandbox and 4 % of a 128 MB one, and everything else is close.
- **Sandboxes of 32 MB or less, or thousands on one machine.** Then the 0.7 MB that C saves may matter, with a memory-safe parser as a condition.
- **Zig fixes the check of CA certificates and reaches 1.0.** Then measure again.
- **Post-quantum key exchange becomes a requirement.** Go has it now (switched off here so that all four do the same). Rust would need the other crypto library, and new numbers.

## How it was measured

**Machine.** Intel Core i9-9900K (8 cores, 16 threads, governor `powersave`, turbo on), 60 GB RAM, Linux 7.0.0-56-generic, KVM on
bare metal. It is a desktop, not a lab machine: other programs kept one to two threads busy all the time. The 1-minute load is in the last column
of `results.csv` for every single value. Its median was 1.5 to 2.7 (of 16 threads), at most 6.3; the busy scenario makes its own load of about 7.
An earlier complete series with the same Go, Rust and Zig files agreed within 1 ms for the first batch, 5 ms for the delays and 1 % for memory.

**MicroVMs.** Firecracker 1.18.0, guest kernel 6.1.188 from Firecracker's CI (`psi=1`), 1 vCPU, 512 MB, read-only ext4 root made from the public
image `node:24-bookworm-slim`, tap network, virtio entropy device. PID 1 is a small static C program (`guest/init.c`). It reports
events over vsock with the guest's clock.

**The user's work** is a Node.js process: it starts, says "ready", calculates for about 100 ms and ends (`guest/user.js`).

**Order.** Variants take turns and the starting one changes with every round. The first round is thrown away, there are 1.1 s
between VMs. Long scenarios run in parallel, each VM pinned to a hardware thread of its own; the threads change with every round.

| Scenario | How |
|---|---|
| a. cold start | "Beside": the agent and the user's work start together, the agent with the lowest priority (`SCHED_IDLE`). "Waits": the user's work starts after the first accepted batch. Delay = median of the end of the user's work minus the same without an agent |
| 20 ms round trip | the same with `netem delay 20ms` on the way into the guest |
| b. restore | the agent runs for about 3 s, then a full snapshot, then many VMs from it. From the API call that loads the snapshot to the arrival of the first batch at the server |
| c. idle | 5 minutes with a push every 15 s; `smaps_rollup`, `cpu.stat` and `memory.peak` of the agent's cgroup, voluntary context switches |
| d. busy | a fixed calculation of about 12 s on the only CPU, 12 pairs per round: once with the agent running, once with the same agent stopped (`SIGSTOP`). A push every second, 15 times the normal rate, to see anything at all |
| e. small | 128 MB and a CPU limit of 25 % for the whole VM |
| f. outage | all packets to the server are dropped for 80 s and for 150 s, a sample every 5 s, 20 are kept |
| g. file | size, `gzip -9`, `zstd -19`; build with empty caches, three times |
| h. runs where | containers with podman (rootless, crun); arm64 with qemu-user. That says "works" and nothing about speed |

**The server** is a Go program (crypto/tls) on the same machine with a P-256 certificate signed by a CA made for the run.

### Versions and flags

| | Compiler | Flags | TLS |
|---|---|---|---|
| Go | go 1.27.1 | `CGO_ENABLED=0 -trimpath -tags netgo,osusergo -ldflags "-s -w"`; GC at 50 %, one collection after every push, `GOMAXPROCS(1)` | crypto/tls without net/http |
| C | zig cc 0.17.1 (clang), musl with parts rewritten in Zig | `-O2 -flto -static -s --gc-sections` | mbedTLS 3.6.8, only what is needed (`agent_mbedtls.h`), its memory in a fixed pool |
| Rust | rustc 1.100.1, musl | `opt-level=s`, fat LTO, one codegen unit, `panic=abort`, strip | rustls 0.23.49 with ring 0.17.14 |
| Zig | zig 0.17.1, no libc | `ReleaseSmall`, single-threaded, strip | `std.crypto.tls` |

Builds that were tried and not taken (on the machine itself, 20 starts each):

| Build | Result |
|---|---|
| Go without the extra collections | the same speed, private memory 3.2 MB instead of 2.4 MB (3.7 MB with the standard GC setting) |
| Go without inlining | 7 % smaller file, 10 % slower start |
| Go with `debug.FreeOSMemory` after every push | 0.2 MB less private memory |
| C with `-Os` | 241 kB instead of 342 kB, first batch 2.2 ms later |
| C with the P-256 driver / the Everest X25519 code of mbedTLS | 4.8 ms slower / 0.4 ms faster |
| Rust with `opt-level` z / 3 | 12 kB smaller and 0.3 ms slower / 233 kB bigger and equal |
| Zig with `ReleaseSafe` | 812 kB instead of 416 kB, the same speed, bounds checks stay in |

## Not measured, and where the numbers are weak

- **Weakest point:** one desktop machine with a normal desktop running, and the server on the same machine. Memory, sizes and tests do not suffer
  from that. Differences of a few milliseconds do.
- Idle: 3 rounds of 5 minutes; busy: 2 rounds of 12 pairs; outage: 2 rounds. Nothing ran for hours or days, so a slow leak would not be seen.
- arm64 ran only under qemu-user: it works, its speed and memory are unknown.
- gVisor, Kata Containers, old kernels, nested virtualisation and real cloud sandboxes: not tested.
- Only one kind of user process (Node.js). Few processes in the guest; with hundreds of them the scan of `/proc` costs more in every language.
- Host name lookup in the timed runs goes through `/etc/hosts`; a real name server adds its own time.
- The body is sent uncompressed. gzip would add code to C and Rust.
- Four agents, one author: each one could be tuned further by a specialist of that language.
- The throttling counter of the kernel (`throttled_usec`) varied between 0 and 50 % for the same load on the 7.0 kernel. The agents report what
  the kernel says; `nr_throttled` was steadier.

## Repeat it

Needs Linux with KVM and cgroup v2, rootless podman, pasta, nft, tc, mke2fs, zstd, qemu-user, Firecracker 1.18, a guest kernel with
vsock, `IP_PNP` and `vmclock`, and the compilers above.

```sh
export OUT=/some/empty/folder MBEDTLS=/path/to/mbedtls-3.6.8 QEMU_ARM64=/path/to/qemu-aarch64
mkdir -p $OUT/bin $OUT/img; cp firecracker $OUT/bin/; cp vmlinux $OUT/img/
podman pull docker.io/library/redis:7-alpine   # any small image with a shell; the images of where.sh are named there
(cd agents/rust && cargo fetch)
scripts/build.sh                 # a CA for this run, the harness, the four agents
PULL= scripts/image.sh           # the guest, from a public container image
$OUT/bench conform               # tests on the machine and in containers
scripts/vm.sh vmconform          # tests in microVMs
scripts/vms.sh                   # all microVM scenarios, about 90 minutes
scripts/where.sh; scripts/sizes.sh
$OUT/bench report                # the tables above
```

[results.csv](results.csv) has every single value behind the scenario table: scenario, variant, metric, run, value, load of the machine. The trials of
other builds were only printed (`bench tune`) and are not in it.
The variant `today` is the WatchFor host agent, `none` is no agent. [conformance.csv](conformance.csv) and [where.csv](where.csv) hold the test results.
The reference column needs the WatchFor host agent (`TODAY`, `TODAY_CONFIG` for `scripts/image.sh`); without it the column stays empty.
