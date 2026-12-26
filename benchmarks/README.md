# Benchmarks

## Why Rust

Before sandhopper there were four small agents that do the same: read the kernel's counters and send them over TLS every 15 seconds.
One each in Go, C, Rust and Zig, tested with the same tests and measured in the same microVMs. All of it is in [`languages/`](languages/):
the four agents, the tests, the scripts, every single value.

Medians; the best is bold where the difference is more than noise.

| | Go | C | Rust | Zig |
|---|---|---|---|---|
| Passed every test | yes | yes | yes | **no**: its TLS library accepted a forged certificate |
| Memory (PSS) after 5 minutes, kB | 6208 | 660 | 1320 | **612** |
| First report accepted after the start, ms | 15.0 | 13.0 | **12.0** | 12.3 |
| Delay added to the start of the user's work, ms | 5.4 | 1.1 | 1.5 | 0.7 |
| Back after a restore from a snapshot, ms | 11.3 | 11.1 | **9.4** | 10.9 |
| CPU per minute, ms | 3.6 | 2.4 | 2.5 | **2.1** |
| File, kB | 4702 | **344** | 1393 | 416 |
| Memory safety checked by the compiler | yes | no | yes | no |

**Rust**, because it is as fast as the fastest, needs a fifth of Go's memory, and an agent that reads what untrusted programs write should not
depend on every length being right. C saves another 0.7 MB and pays for it with exactly that care.

### What would change the choice

- **Nobody wants to look after Rust.** Then Go: 5 MB more is 1 % of a sandbox with 512 MB.
- **Sandboxes of 32 MB or less, or thousands on one machine.** Then the 0.7 MB may matter.
- **Zig fixes the check of certificates and reaches 1.0.** Then measure again.
- **Post-quantum key exchange becomes a requirement.** Go has it now. Rust would need another crypto library, and new numbers.

### How far to trust it

One desktop machine with a normal desktop running, and the server on the same machine. Memory, sizes and tests do not suffer from that,
differences of a few milliseconds do. arm64 ran only under emulation. More of this in [`languages/README.md`](languages/README.md).

## sandhopper itself

Version 0.2.0, the released file, in the same microVMs on 2026-12-26. Next to it, in turns: nothing at all, the small Rust agent from
above, and version 0.1.4, which could not look at addresses yet. No list of addresses was set.

| Medians | No agent | Small Rust agent | sandhopper 0.2.0 | sandhopper 0.1.4 |
|---|---|---|---|---|
| Start to the user's program ready, agent started beside it, ms | 70.1 | 72.3 | 75.2 | 74.0 |
| The same, started with `sandhopper run -- …`, ms | – | – | 74.3 | 76.8 |
| Start to the user's program done, beside, ms | 211.9 | 216.5 | 220.8 | 217.8 |
| The same with `sandhopper run -- …`, ms | – | – | 220.1 | 219.7 |
| First report accepted, nothing else running, ms | – | 11.7 | 13.6 | 14.1 |
| First report accepted while the user's program starts, ms | – | 41.1 | **16.6** | 16.2 |
| Restore from a snapshot to the first report, ms | – | 10.3 | 11.8 | 11.8 |
| Memory (PSS) after 5 minutes, all processes, kB | – | 1316 | 1684 | 1596 |
| Memory charged to its group, kB | – | 1704 | 2384 | 2380 |
| CPU per minute, ms | – | 7.1 | 13.0 | 12.7 |
| Wake-ups per minute | – | 8 | 49 | 48 |
| File, kB | – | 1393 | 1681 | 1649 |

What it says:

- **Your program starts 4 to 6 ms later** than without an agent. Single starts differ by more than that: 205 to 242 ms until the program was done, without any agent.
- **The check of addresses costs nothing until it is used:** 32 kB of file, no more CPU. Five addresses take about 0.1 MB of memory.
- **Looking at the memory often costs 3 ms of CPU a minute** and 23 wake-ups (0.1.4 against 0.1.3, 2026-12-25). That is what it costs to
  have the last words out in time when memory fills up within seconds.
- **It costs more than the small agent it grew from:** 0.4 MB, 6 ms of CPU a minute. For that it survives a lack of memory, names what was
  killed, notices copies and gives back exit codes.
- **Its first report does not wait for the user's program.** Before 0.1.3 it ran with the lowest priority the kernel has (`SCHED_IDLE`), as the
  small agent does. In the series of 2026-12-24 that took 33.4 ms instead of 16.2, the user's program gained nothing that can be measured, and
  a sandbox with 100 busy programs on one processor heard nothing from its agent for 77 seconds.

Weak spots:

- CPU times depend on how the machine clocks itself: the same small Rust agent took 2.5, 5.1, 7.1 and 7.1 ms a minute in four series.
  Compare within one table only.
- 25 starts and 25 restores, but only 3 rounds of 5 minutes for memory and CPU.
- Version 0.1.3 with 128 MB and a quarter of a processor (10 starts): the user's program was done after 0.9 to 2.6 s, with and without an
  agent. Nothing can be concluded from that about the time. sandhopper took 1.6 MB there, 1.5 % of the memory.

**Repeat it.** [`sandhopper/changes.patch`](sandhopper/changes.patch) turns the harness of the comparison into this one.
[`sandhopper/results-0.2.0.csv`](sandhopper/results-0.2.0.csv) has every single value (`hopper` is 0.2.0, `idle` is 0.1.4),
[`sandhopper/results-0.1.4.csv`](sandhopper/results-0.1.4.csv) those of the day before (`hopper` is 0.1.4, `idle` is 0.1.3), and
[`sandhopper/results.csv`](sandhopper/results.csv) the first ones (`hopper` is 0.1.3, `idle` the one with the lowest priority).

```sh
cp -r languages /some/folder/bench-vm; cd /some/folder/bench-vm; patch -p1 < …/benchmarks/sandhopper/changes.patch
# prepare OUT and run scripts/build.sh as described in languages/README.md, then:
cp …/dist/0.2.0/sandhopper-linux-amd64 $OUT/bin/hopper; cp another-version $OUT/bin/idle
PULL= scripts/image.sh
export TOKEN=$(WATCHFOR_KEY=wfsk_abcdefghijkl_$(printf 'A%.0s' $(seq 43)) $OUT/bin/hopper token)   # a made-up key
scripts/vm.sh cold -runs 25; scripts/vm.sh restore -runs 25; scripts/vm.sh idle -runs 3; scripts/vm.sh small -runs 10
```

## When memory runs out

`tests/container/memory.py 20` on the released file: six programs that run out of memory in different ways, with 64, 128 and 512 MB, with and
without 64 MB of swap, beside the agent and under `run`, each 20 times. Fine means: the exit code came back and the kill was reported.

| Program | Fine | Named |
|---|---|---|
| doubles a string | 240 of 240 | 240 |
| grows by up to 60 MB a second | 240 of 240 | 240 |
| takes everything at once, after a second | 240 of 240 | 49 |
| the same, started by a program that was started by another | 240 of 240 | 53 |
| takes everything at once, at the start | 240 of 240 | 150 |
| fills the disk cache first | **215 of 240** | 162 |

- All 25 failures had swap. In the 3 that were looked at in the kernel's log, the kernel had killed every process in the container, the first
  one included.
- A name needs a sample in which the program was large. One that takes everything within a fraction of a second is killed before that, so
  only the kill itself is reported.

## Rules for everything that lands here

- **Repeatable.** The script, the exact versions and the machine are next to the numbers.
- **The same work.** Every contender does the same thing and is checked for it before it is timed.
- **Median and spread,** never the best run alone.
- **The weak spots too.** What did not work, and what was not measured.
