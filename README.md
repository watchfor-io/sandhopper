<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/logos/sandhopper-logo-horizontal-dark-background.svg">
    <img src="brand/logos/sandhopper-logo-horizontal-primary.svg" alt="sandhopper" width="440">
  </picture>
</h1>

<p align="center"><b>Keep your sandboxes in check.</b></p>

<p align="center">
  <a href="https://github.com/watchfor-io/sandhopper/actions/workflows/ci.yml"><img src="https://github.com/watchfor-io/sandhopper/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/watchfor-io/sandhopper/releases/latest"><img src="https://img.shields.io/github/v/release/watchfor-io/sandhopper" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-blue" alt="License: Apache 2.0"></a>
</p>

<p align="center">
  <a href="https://watchfor.io/sandhopper">Every measurement, with charts</a> ·
  <a href="https://watchfor.io/docs/sandboxes">Documentation</a> ·
  <a href="https://watchfor.io/blog/how-we-built-sandhopper">How it was built</a>
</p>

The sandbox agent of [WatchFor](https://watchfor.io): a very small monitoring
agent that lives inside a sandbox, a microVM or a container that starts in
milliseconds, runs somebody's code and is gone.

Named after the sandhopper, a tiny animal that lives in the sand and jumps.

When a sandbox slows down or dies, sandhopper tells you why: out of memory and which program it was, held
back by the CPU limit, disk full, a command that failed. One file, less than 2 MB of memory, no open port.

> **Status:** version 0.2.1, young. Tried in real sandboxes at E2B, Daytona, Modal and Vercel and in
> containers with Podman. What was not tried yet says so in [docs/providers.md](docs/providers.md).

## Quick start

Is this sandbox any good? The speed test needs no account and takes about 5 seconds:

```sh
curl -fsSL https://watchfor.io/sandhopper/install.sh | sh && sandhopper test
```

To watch your sandboxes, open **Sandboxes** in [WatchFor](https://watchfor.io/sandbox-monitoring) and create a group. It gives
you a key, and your backend makes a token from it for each sandbox ([how](#keys-and-tokens)). Then, in the sandbox:

```sh
curl -fsSL https://watchfor.io/sandhopper/install.sh | sh
export WATCHFOR_TOKEN="…"
sandhopper start
```

The installer puts it into `/usr/local/bin`, or into `~/.local/bin` if you are not root. Linux on x86-64 and arm64,
nothing else needed. It installs only the file whose SHA-256 is written in it. You can take the installer
from the release on GitHub instead, and for production keep the file and its sum in your own image:
[is this the real file?](docs/verify.md) To see whether it works:

```
$ sandhopper check
sandhopper 0.2.1

  Sandbox      Modal, run-1
  Region       us-east
  CPU          1 core
  Memory       210 MB of 1 GB in use
  Disk         4 KB of 512 GB in use on /

  ✓ Token        for run-1 only, valid for 1 h 59 min
  ✓ Name lookup  ingest.watchfor.io, 18 ms
  ✓ Connection   1.8 ms
  ✓ Encryption   TLS 1.3, 13 ms
  ✓ WatchFor     took a report in 347 ms

  It works. This sandbox reports as run-1.
  Keep it reporting:  sandhopper start
```

How to start it at E2B, Daytona, Modal, Vercel, Cloudflare, Fly.io, in Docker and in Kubernetes:
[docs/providers.md](docs/providers.md).

## Commands

| Command | What it does |
| --- | --- |
| `sandhopper` | reports until stopped |
| `sandhopper start` | the same in the background |
| `sandhopper run -- command …` | runs a command, watches beside it, and reports how it ended. The command starts first, gets every signal, and its exit code comes back |
| `sandhopper check` | does it work, and if not, why |
| `sandhopper test` | how fast this sandbox is: processor, memory, disk, network. About 5 seconds, and it uses the sandbox while it runs, so it never starts by itself |
| `sandhopper token` | makes a token from a key, without network |
| `sandhopper version`, `help` | |

## Settings

All from the environment. Only the token is needed.

| Variable | Meaning |
| --- | --- |
| `WATCHFOR_TOKEN` | token to report with, or the key itself |
| `WATCHFOR_TOKEN_FILE` | file with the token, `/run/watchfor/token` if not given. It may appear or change later |
| `WATCHFOR_ID` | id of this sandbox, if the provider's own does not fit |
| `WATCHFOR_NAME`, `WATCHFOR_TEMPLATE` | names to show |
| `WATCHFOR_TAGS` | `team=agents,env=prod` |
| `WATCHFOR_REACH` | `github.com,db.internal:5432`: can the sandbox reach these? 10 at most, [see below](#can-it-reach-what-it-needs) |
| `WATCHFOR_EVERY` | seconds between reports, if WatchFor's choice is too often; 300 at most |
| `WATCHFOR_MEMORY_MB`, `WATCHFOR_CPUS` | the real size, where the provider hides it |
| `WATCHFOR_URL` | another server, `https` only |
| `HTTPS_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, `NO_COLOR` | work as usual |

The installer takes `WATCHFOR_VERSION` for another version than the newest, and `WATCHFOR_SHA256` for the sum its file must have.

## Keys and tokens

- The **key** (`wfsk_…`) stays in your backend. It signs tokens.
- A **token** (`wfs1.…`) goes into a sandbox. It can report about that one sandbox until it expires, and nothing else.
  Whoever steals it can send false numbers for one sandbox. It cannot read anything.

Making a token needs no call to WatchFor. Ten lines in your backend do it
([TypeScript and Python](docs/providers.md#the-same-everywhere)), or this command:

```sh
export WATCHFOR_KEY="wfsk_…"
sandhopper token --sandbox run-1 --ttl 2h
```

The key is read from `WATCHFOR_KEY` or from standard input, never from an argument, where every process could see it.
For your own code, which you trust, the key also works in place of a token.

## What it reports

Measured against the limits of the sandbox, not of the machine under it. What cannot be known is left out, never sent as 0.

| Seen in the sandbox | Likely cause | What helps |
| --- | --- | --- |
| A program was killed for memory, and which | too little memory | more memory, or a look at that program |
| Memory at 90 % of the limit or about to be full, told at once | the same, about to happen | the same, while there is still time |
| CPU time cut off by the limit | the CPU limit | more CPUs, or fewer workers |
| Work waits for CPU, no limit reached | too many processes at once | fewer workers |
| CPU taken by the machine below | a busy machine at the provider | another size or region |
| Work waits for disk, or the disk is full | slow or small disk | smaller image, cache in memory |
| Slow lookups and connections | network or a far region | a closer region |
| Paused, resumed, copied | | a copy reports as a sandbox of its own |

The first report goes out at once, the second after 5 seconds, then one every 15 seconds. Every field is in
[docs/protocol.md](docs/protocol.md). Of processes it sends names only, never arguments, variables or contents of files.

## Can it reach what it needs

A sandbox often has a list of addresses it may talk to, and an install or a call to a model that hangs rarely says that this
is why. Name up to 10 addresses, and sandhopper looks at them from inside:

```sh
export WATCHFOR_REACH="github.com,pypi.org,api.openai.com,db.internal:5432"
```

It looks up the name, connects and, on port 443 or with `https://`, checks the certificate. Then it closes the connection:
nothing is asked for and nothing is downloaded. The proxy settings count here, too. In an image without certificate
authorities the certificate is not judged: many programs bring their own.

- The first look is right after the first report, the next every 5 minutes, and every minute while something cannot be reached.
- A failure is looked at again after 5 seconds, so one lost packet is no outage. After a restore everything is looked at anew.
- All addresses at the same time, each for at most 5 seconds, beside the reports: an address that never answers delays nothing.

`sandhopper check` shows the same on the spot.

## What it costs the sandbox

Version 0.2.0 in a Firecracker microVM with one processor and 512 MB, medians:

| | |
| --- | --- |
| Memory, all of its processes | 1.6 MB |
| CPU, with a report every 15 seconds | 13 ms per minute, 0.02 % of one processor |
| Your program starts later by | 4 to 6 ms |
| First report accepted after the start | 14 to 17 ms |
| Back after a restore from a snapshot | 12 ms |
| File | 1.7 MB, static |

With five addresses to look at (`WATCHFOR_REACH`) it takes about 0.1 MB more memory.

How that was measured, what it is compared with, and where the numbers are weak: [benchmarks/](benchmarks/README.md#sandhopper-itself).

## Why Rust

Before sandhopper the same small agent was written four times from one page of rules, tested with the same tests and measured in
the same microVMs. Medians; the best is bold where the difference is more than noise.

| | Go | C | Rust | Zig |
| --- | --- | --- | --- | --- |
| Passed every test | yes | yes | yes | **no**: accepted a forged certificate |
| First report accepted after the start, ms | 15.0 | 13.0 | **12.0** | 12.3 |
| Delay added to the start of your program, ms | 5.4 | 1.1 | 1.5 | 0.7 |
| Back after a restore from a snapshot, ms | 11.3 | 11.1 | **9.4** | 10.9 |
| Memory (PSS) after 5 minutes, kB | 6208 | 660 | 1320 | **612** |
| CPU per minute, ms | 3.6 | 2.4 | 2.5 | **2.1** |
| File, kB | 4702 | **344** | 1393 | 416 |
| Memory safety checked by the compiler | yes | no | yes | no |

Rust is as fast as the fastest and needs a fifth of Go's memory. C is smaller still, but an agent that reads what untrusted
programs write should not depend on every length being right.

**How it was measured.** Firecracker microVMs with one processor and 512 MB, on one desktop machine, with the server on the same
machine. The variants took turns: 25 starts and 25 restores each, 3 times 5 minutes for memory and CPU. Differences of a few
milliseconds are at the edge of what such a machine can tell. arm64 was not measured, only run under emulation.

**Repeat it.** The agents, the tests, the scripts and every single value are in [`benchmarks/languages/`](benchmarks/languages/),
with [the commands](benchmarks/languages/README.md#repeat-it). It needs Linux with KVM and takes about 90 minutes. What would
change the choice is in [`benchmarks/`](benchmarks/README.md#what-would-change-the-choice).

## Security

- Whatever it reads may be hostile, and is treated so.
- It connects outwards with TLS 1.3 only, listens on nothing, and has nothing in it that would run a command from outside.
- It needs no rights and never updates itself.
- The token is taken out of the environment at the start and is in no output.
- Code with enough rights can always stop it or feed it false numbers. That is why a sandbox that goes silent is a signal of its own.

Threats and answers one by one: [docs/design.md](docs/design.md#security). Found a hole? [SECURITY.md](SECURITY.md).

## Known limits

- If a whole container is killed at once, which is what Kubernetes asks for by default and what Modal does, nothing inside can
  say so afterwards. What is left is the report from before, sent when memory was
  nearly full or about to be. It can be missing if the memory filled up within 3 seconds.
- When writing files fills a small container that has swap, the kernel can kill every process in it within milliseconds, and then
  nobody is left to report either.
- A container stopped by hand looks the same, if sandhopper was started next to its main program and memory was nearly full just
  then. As the entrypoint, `sandhopper run -- command`, it hears the stop and says goodbye.
- At Modal the limits have to be stated.
- At Daytona no report gets out on tiers 1 and 2.
- The name of a killed program is missing if it grew so fast that no sample ever saw it. The kill itself is reported.
- arm64 was tested under emulation only.

## Building and testing

`cargo test`, and [docs/building.md](docs/building.md) for the static files. The same source gives the same bytes.
For servers that stay, use [watchfor-agent](https://github.com/watchfor-io/agent).

## Brand

Logos, icons and favicons are in [`brand/`](brand/), with notes on which one
goes where. Teal `#00B79C`, navy `#0B1429`, white. Small text on white takes
the darker teal `#007A68`: the logo's own teal is too light to read there.

## License

[Apache 2.0](LICENSE). What others wrote in the file you run is in
[THIRD-PARTY.txt](THIRD-PARTY.txt). The names WatchFor and sandhopper and the
logos are not part of the license.
