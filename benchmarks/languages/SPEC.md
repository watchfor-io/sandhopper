# SPEC: the sandbox agent, one behaviour for Go, C, Rust and Zig

One process, one timer, one connection. Linux only (x86-64, arm64). It never writes to disk.

## Settings (environment only)

| Variable | Default | Meaning |
|---|---|---|
| WATCHFOR_URL | https://ingest.lab | `https://host[:port]`. Anything else than https: exit 2 |
| WATCHFOR_ADDR | – | `ip:port` to connect to instead of resolving the host. The certificate is still checked against the host of the URL |
| WATCHFOR_TOKEN | – | bearer token |
| WATCHFOR_ID | 16 random hex characters | sandbox id |
| WATCHFOR_CA | – | PEM file that replaces the CA built into the binary |
| WATCHFOR_EVERY_MS | 15000 | interval |
| WATCHFOR_BACKOFF_MAX_MS | 60000 | cap of the backoff |
| WATCHFOR_CHECK | – | `1`: self-check. Two samples one second apart, print the JSON body to stdout, one push, exit 0 if accepted and 1 if not |

Host, token and id: at most 255 characters each (longer: exit 2).

## Life

1. `sched_setscheduler(SCHED_IDLE)` for every thread. If that is refused: nice 19. Errors are ignored.
2. Ignore SIGPIPE. SIGTERM and SIGINT ask for a clean stop.
3. First sample at once, push it with `why=start`.
4. Second sample one second after the start (rates need two), then one every interval.
5. A log line on stderr when the first batch is accepted: `batch accepted <ms> ms after the start`. Every failed push logs `not sent: <reason>`.
6. SIGTERM: one last sample, one push attempt with `why=end` and a deadline of 2 s, TLS close_notify, exit 0.

## Restore of a snapshot

`/dev/vmclock0` present: map its first page; the generation is `u64 at 104 + u64 at 16` (little endian). `poll(2)` on the device
together with the timer. When the generation changed: log `restored`, close the connection, new random id, keep the old one as
`restored_from`, forget the counters (no rates over the gap), sample and push at once with `why=restore`.
If poll answers at once without a change (old driver): stop polling it and compare the page at each wake-up.
All randomness comes from `getrandom(2)` at the time of use. No random state of our own may survive a restore.

## Samples (value rounded down to 3 decimals, no trailing zeros)

Files are read to the end, at most 64 KB. `cg` = `/sys/fs/cgroup` when `/sys/fs/cgroup/memory.max` exists (a container), else none. R = only when there is a sample before.

| Name | Source |
|---|---|
| cpu.usage_pct (R), cpu.steal_pct (R) | `/proc/stat` line 1, first 8 numbers; idle + iowait are not busy. With cg: usage from `cpu.stat` usage_usec / cores, and cpu.throttled_pct (R) from throttled_usec instead of steal |
| cpu.cores | number of `cpuN` lines; with cg and a `cpu.max` limit: quota / period |
| mem.total_bytes, mem.used_bytes, mem.used_pct | MemTotal, MemTotal − MemAvailable. With cg and a limit below MemTotal: `memory.max`, `memory.current` − inactive_file |
| mem.oom_kills | `/proc/vmstat` oom_kill; with cg: `memory.events` oom_kill |
| psi.cpu_some_pct, psi.memory_some_pct, psi.io_some_pct | first `avg10=` of `/proc/pressure/*` (cg: `*.pressure`), left out if missing |
| disk.used_pct, disk.inodes_used_pct, label = mount point | the writable mount: `/` if it is mounted rw, else the largest rw mount of `/proc/self/mounts` outside /proc /sys /dev /run /etc (first one wins a tie; network and FUSE file systems are left out, a dead server would block statfs). used = blocks − bfree, of used + bavail. Inodes only if the file system counts them |
| net.rx_bytes_per_s (R), net.tx_bytes_per_s (R) | `/proc/net/dev`, all but `lo` |
| proc.count, proc.zombies | `/proc/<pid>/stat` |
| proc.top_rss_bytes, label = name | largest resident set |
| proc.top_cpu_pct (R), label = name | most CPU ticks since the last sample, in % of one CPU (100 ticks/s). No process used any: 0, no label |
| sys.uptime_s | `/proc/uptime`, whole seconds |
| vm.restores | restores seen so far |

## Body

`{"v":1,"agent":"lab-<language>","host":{"id":"…","name":"sandbox-<id>","tags":{"kind":"sandbox"[,"restored_from":"…"][,"why":"…"]},"arch":"amd64|arm64"},"samples":[{"t":<unix s>,"m":"<name>","v":<number>[,"l":{"name":"<label>"}]},…]}`

Labels are cut to 64 bytes. In labels and settings any byte outside 0x20–0x7e and `"` and `\` becomes `_`.
**No compression**: C would need another library. gzip is looked at separately.

## Sending

- HTTP/1.1 `POST /v1/agent/metrics` with Host, Authorization, Content-Type, User-Agent `watchfor-sandbox/<language>`, Content-Length. One connection, kept alive.
- TLS 1.3 only. Certificate chain, dates and host name are checked. Key exchange X25519 (P-256 allowed), AES-128-GCM and ChaCha20-Poly1305 (AES-256-GCM allowed). Signatures ECDSA P-256, P-384 and RSA (PKCS#1 in chains, PSS), so that today's public CAs work. No session resumption.
- Buffer: 20 batches in memory, oldest dropped. A push sends all of them in one body.
- One push attempt: at most 5 s for connect, handshake, write and answer together (name lookup may add its own time).
- Answer: status line and headers together at most 8 KB, body at most 64 KB (thrown away). No valid `HTTP/1.x NNN`, too long, truncated: error, connection closed. No Content-Length, or `Connection: close`: the status counts, then the connection is closed.
- 2xx: the buffer is empty again. 400, 413, 422: the batches are thrown away (sending them again cannot help). Everything else: keep them.
- A failure on a connection that was used before is tried once more on a new connection at once.
- Backoff after a failed push: 1 s, 2 s, 4 s … up to the cap, ±20 %. While it lasts, new samples only go to the buffer. When it ends, push; with an empty buffer nothing is sent until the next sample.
