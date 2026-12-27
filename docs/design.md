# How sandhopper is built, and why

Two rules decide everything: the agent must never be in the way of the work in the sandbox, and it lives next to code that nobody trusts.
[protocol.md](protocol.md) says what goes over the wire. This page is about the inside.

## Processes and threads

```
sandhopper            keeper ── agent
sandhopper start      keeper ── agent                (detached)
sandhopper run -- X   keeper ─┬ X                    (started first)
                              └ agent
```

| Part | Does | File |
|---|---|---|
| **Keeper** | Sleeps. Passes signals on, collects dead children, starts the agent again if the kernel killed it for memory. With `run` it also starts the command and gives back its exit code | `keeper.rs`, `run.rs` |
| **Agent, main thread** | Waits, measures, decides what to send and when | `agent.rs`, `collect.rs`, `report.rs` |
| **Agent, second thread** | Owns the one connection. A name lookup or a dead network can hold it up; measuring goes on | `post.rs`, `net.rs` |
| **Agent, threads for a moment** | Only with `WATCHFOR_REACH`: one for each address while it is looked at, 8 seconds at most. None is started while memory is full | `reach.rs` |

`report.rs` has no clock, no network and no files. It is told the time and the answers, so every rule about waiting, repeating and dropping is tested without waiting.

The command of `run` is started before the agent does anything. Its input, output and errors are its own: the agent only writes to its standard error, and never waits for anybody to read that.

## Never in the way

- The agent steps back behind other programs (`SCHED_BATCH`, 5 steps lower): it never interrupts one that runs, and gets less if somebody else wants the processor, too. Not `SCHED_IDLE`, the lowest there is: beside 100 busy programs on one processor such an agent got no turn for 77 seconds, and a sandbox that was only busy looked dead.
- It never writes to disk. Only `sandhopper test` does, because somebody asked, and it removes its file.
- Memory is bounded: 120 samples and 32 events at most, files of at most 64 KB, at most 2,000 processes, answers of at most 64 KB. When the server is away for long, the oldest samples go first.
- One connection, kept open. In between, the agent sleeps until the next planned moment.
- What the kernel does not count anyway, it does not measure. Nothing is traced or started, and nothing is probed but the addresses somebody named in `WATCHFOR_REACH`.

## When memory runs out

"Why did my sandbox die" is the question people have most often, and the moment it is decided is the worst one for an agent.

The kernel kills the largest process of the group. Until that one has given its memory back, whoever is left and asks for a page can be next, and for some milliseconds the agent may be the largest that is left. Four things keep the news from getting lost:

1. **The agent asks for no memory when there is none.** It holds `memory.current` and `memory.events` open and has read them once, so that reading them again needs nothing new. With less than 2 MB free, a sample consists of memory in use and the limit, and a report waits up to 10 seconds. File cache counts as free, except what has yet to be written to the disk: the kernel cannot drop that. Its pages are locked once they are touched (where the limit for locked memory allows it), so they are not swapped out and need not come back at the wrong moment.
2. **If it is killed anyway, the keeper starts it again**, as soon as there is room. The keeper touches nothing while it waits. It has given back the parts of the program it no longer needs and holds about 0.6 MB, less than a shell, because the kernel picks the largest. If the command of `run` ends while no agent is there, the keeper waits up to 10 seconds for room to start one: nobody else could say how it ended. An agent that somebody killed on purpose does not come back: only a kill that the kernel has counted as one for memory counts.
3. **A kill is known only when the server has confirmed it.** One page of memory, shared with the keeper, holds the number of confirmed kills and the largest process of the last sample. The next agent starts from there, reports what is missing, and names the process if it is gone or going. The agent's own deaths are taken off the count.
4. **It speaks before it is too late.** See below.

One case is lost in spite of all this. If writing files has filled a small container that has swap, the kernel can kill every process in it within milliseconds, the first one included.

The agent does not make itself harder to kill, and does not make the command easier to kill. Both would mean that the kernel spares the agent and kills something of yours.

### Last words

Sometimes nobody is left to tell. If `memory.oom.group` is 1, the kernel kills everything in the container at once; Kubernetes sets that by default on nodes with cgroup v2 ([how to change it](providers.md#kubernetes)). Modal takes the whole sandbox away when its memory is full. So when memory in use reaches 90 % of the limit, the agent sends a report at once, with the event `mem_high` and the sample of that moment. If the sandbox then goes silent, its last report says why. It is told again only after memory was below 80 %.

A program can fill the last part faster than a report travels. So the agent tells it earlier, from 50 % on, if at its present pace the memory would be full within 3 seconds. That is a guess about the future: it is told at most once a minute, and a report with less in use takes it back.

`climb.rs` decides when to look. Between two samples it reads one or two files that are open already, about 20 microseconds with waking up:

| Memory | Next look |
|---|---|
| calm, nearly empty | after 1.8 seconds |
| calm, from about 40 % in use | after 1 second |
| growing | after half of the time that is left until 90 %, down to 0.25 seconds |
| high already | after 5 seconds, to see when it is low again |
| limit not known | never |

It does not use the kernel's pressure alarms: gVisor has none, and with them the agent would need two ways to do one thing. A program that fills the memory in less than about 3 seconds can be faster than the next look and the report. Then the kill is all there is to report, where somebody is left to do it. Tried with containers of 256 MB that are killed whole, three for every pace: told in time at 20, 40 and 80 MB per second, never at 160.

An event waits until 5 seconds after the last report, so that a storm of them is one request. This one waits 1 second, but not twice within 15 seconds.

## Real limits

A container sees the files of the machine under it: 750 GB and 48 processors in a sandbox with 1 GB and one. So the control group is asked first (version 2, then version 1) and `/proc` last; it is right in a virtual machine. The tightest limit on the way up counts.

A number that cannot be known is left out and never sent as 0. gVisor, for example, has no counters for memory kills, pressure or disk traffic. `WATCHFOR_MEMORY_MB` and `WATCHFOR_CPUS` state a size that the provider hides.

## Sleep, wake, copy

Nobody tells a program that its machine was frozen. The agent notices by itself:

| Sign | What it means |
|---|---|
| The time of day went ahead of the clock that counts sleep | a machine that was frozen and whose host set the time right |
| The clock with sleep went ahead of the one without | the machine slept |
| A planned moment is long past, and the thread was not waiting for a processor | a container that was frozen |
| `/dev/vmclock0` counts on, or the provider writes its id file again | a restored machine |

An alarm on the wall clock goes off when the time of day is set, so a wake-up is noticed within a fraction of a second and not at the next report.

After it: a new connection, certificate authorities and token read again, a new `boot`, all rates start over. No rate is ever calculated across a gap. If the provider's id is another one, this is a copy and reports as a sandbox of its own, with `from` naming the original. Without an id from the provider the copy calls itself `<id>/<8 characters>`.

## Security

**Assumed:** the code in the sandbox is hostile, may run as the same user or as root, chooses names of processes and files, may send any signal, and reads everything the agent can read. The network is hostile. The server is trusted by its certificate and still not believed.

| Threat | Answer |
|---|---|
| The token is stolen | It can do one thing: report about this one sandbox until it expires. It cannot read, change or reach anything else. The key stays outside |
| The token is seen by accident | It is taken out of the environment at the start, so child processes do not inherit it. It is in no output, log, argument or error text. The agent's memory cannot be read by other processes of the same user (`PR_SET_DUMPABLE` 0), and it is wiped when it is no longer needed. Whoever is root can still read it |
| Somebody listens or answers instead of the server | TLS 1.3 only, certificates checked against the system's authorities, or a built-in list if there is none. No switch turns that off, and `http://` is refused |
| A hostile answer | Size, time, headers and JSON are bounded. The only things taken from it are the seconds until the next report, a reason from a fixed list, and for `check` one https address |
| The server is taken over | There is no command in the protocol, and nothing in the agent that would run one. It has no way to update itself |
| `WATCHFOR_REACH` names an address it should not | The sandbox connects, as any program in it could, and says nothing there but the greeting of TLS. The server is told whether that worked, never what was answered |
| The download is changed | The installer has the sums of the files in it and takes no address without TLS. How to be sure of the installer too: [verify.md](verify.md) |
| Hostile names and files | Parsers take bytes, have no way to panic on them, and are tested with broken input. Only names of processes are sent, never arguments, environment or contents of files |
| Something connects to the agent | It listens on nothing |
| Somebody uses it to get rights | It needs none, runs as whoever starts it, and is not setuid |

**Not solved, and it cannot be from inside:** code with enough rights can stop the agent, or feed it false numbers. What it says is a statement by the sandbox and not a proof. That is why going silent is a signal of its own. A process that holds the agent's lock can also keep `start` from starting; `check` shows then that no reports arrive.

`unsafe` is allowed in one module, `sys.rs`, which wraps the system calls that the standard library does not have, and in the C `main`. Everywhere else the compiler refuses it. `unwrap`, `expect`, `panic!` and indexing are findings of the linter, which the build treats as errors.

## Dependencies

Four crates by name, each pinned with all it needs in `Cargo.lock`:

| Crate | For |
|---|---|
| `rustls` | TLS |
| `ring` | the cryptography under it, and signing tokens |
| `libc` | declarations of system calls |
| `zeroize` | wiping secrets |

HTTP and JSON are written by hand: the agent sends one kind of request and reads two small objects.

## Tests

| What | Where |
|---|---|
| Parsers, limits, waking up, reports, tokens; on files captured in E2B, Daytona, Modal and Vercel, and on broken input | `cargo test --lib` |
| Against a TLS server on this machine that is slow, silent, rude, broken or lies | `tests/reporting.rs` |
| Every byte that is asked for is given back: thousands of reports, connections and samples | `tests/leaks.rs` |
| Exit codes, signals, orphans, pause, no room, no rights, in real containers | `tests/container/test.py` |
| Out of memory in 72 ways: six programs, three limits, with and without swap, `run` and `start`, each as often as you like | `tests/container/memory.py` |
| The installer, in several images, against a server that misbehaves or was changed | `tests/install/run.sh` |
