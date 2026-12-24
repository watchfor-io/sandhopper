<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/logos/sandhopper-logo-horizontal-dark-background.svg">
    <img src="brand/logos/sandhopper-logo-horizontal-primary.svg" alt="sandhopper" width="440">
  </picture>
</h1>

<p align="center"><b>Keep your sandboxes in check.</b></p>

The sandbox agent of [WatchFor](https://watchfor.io): a very small monitoring
agent that lives inside a sandbox, a microVM or a container that starts in
milliseconds, runs somebody's code and is gone.

Named after the sandhopper, a tiny animal that lives in the sand and jumps.

> **Status: design.** Nothing to install yet. The language is being chosen by
> measuring the same agent in Go, C, Rust and Zig: start time, memory, CPU,
> file size and where it runs.

For servers that stay, use [watchfor-agent](https://github.com/watchfor-io/agent).

## Rules

- **Never in the way.** It starts after the customer's work can start, runs at
  the lowest priority and never writes to disk.
- **One file.** No runtime, no libraries, no installer. Linux, x86-64 and arm64.
- **Outbound HTTPS only.** It opens no port and takes no commands.
- **Next to code nobody trusts.** Whatever it reads may be hostile, and its
  token can do one thing: send the numbers of this one sandbox.
- **Free or off.** What the kernel counts anyway is on from the first second.
  Anything that would slow the sandbox down runs only when somebody asks.
- **Snapshots are normal.** A sandbox restored from a snapshot is a new one:
  new id, new connection, no rates across the gap.

## What it will report

CPU, memory, disk, network and processes, measured against the limits of the
sandbox and not of the machine under it, plus every process killed for memory.

## What slows this sandbox down

Numbers alone do not help much, so the agent also collects what is needed to
name the cause. These are counters the kernel keeps anyway; reading them costs
the sandbox nothing it would notice.

| Seen in the sandbox | Likely cause | Suggestion |
| --- | --- | --- |
| CPU time cut off by the limit | the CPU limit | more CPUs, or fewer workers |
| Work waits for CPU, no limit reached | too many processes at once | fewer workers |
| CPU taken by the machine below | a busy machine at the provider | another size or region |
| Work waits for memory, processes killed | too little memory | more memory, and which process used it |
| Work waits for disk | slow or full disk | smaller image, cache in memory |
| Slow lookups and connections | network or a far region | a closer region, a local mirror |

### More answers that cost nothing

- **Is the size right?** "Used 310 MB of 2 GB at most: a smaller sandbox is enough."
- **Paid for doing nothing.** "7 of 10 minutes nothing ran."
- **What was killed for memory,** when, and which process was most likely the cause.
- **How fast it came up,** from the start to the first work, next to earlier runs.

### Speed test, only when asked

A separate command will measure CPU, memory, disk and network for a few
seconds and compare the result with earlier runs. It never starts by itself:
sandboxes are billed by the second, and a test slows down the work in them.
It will not be part of the agent's own file if that makes the agent heavier.

## Benchmarks

Two comparisons will live in [`benchmarks/`](benchmarks/), each with the
scripts to repeat it:

- **Languages:** the same agent in Go, C, Rust and Zig.
- **Sandbox providers:** the speed test, run the same way at each of them.

## Brand

Logos, icons and favicons are in [`brand/`](brand/), with notes on which one
goes where. Teal `#00B79C`, navy `#0B1429`, white. Small text on white takes
the darker teal `#007A68`: the logo's own teal is too light to read there.

## Not decided yet

- Language and build
- Tokens for sandboxes that live for seconds, and the server side for them
- License, and whether the repository becomes public
