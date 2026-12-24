#!/usr/bin/env python3
"""memory.py [runs]: programs that run out of memory in every way, each so many times (3 if not said).

The kernel looks for somebody to kill whenever a page is asked for and none is left, and for a moment after a kill that is
still so. The agent must not be the one who asks then, or it dies right after the program and nobody learns why.
Expected every time: the exit code comes back, and the server has the kill and the ending."""
import collections, concurrent.futures, itertools, subprocess, sys
from test import podman, reports, serving, sh

PROGRAMS = {
    "doubles": "sleep 1; a=x; while :; do a=$a$a; sleep 0.1; done",
    "grows": "(while head -c 3000000 /dev/zero; do sleep 0.05; done) | tail",
    "jumps": "sleep 1; tail /dev/zero",
    "grandchild": "sleep 1; sh -c 'sh -c \"tail /dev/zero\"; exit $?'; exit $?",
    "at once": "exec tail /dev/zero",
    "file cache": "sleep 0.5; dd if=/dev/zero of=/tmp/big bs=1M count=600 2>/dev/null; cat /tmp/big >/dev/null; tail /dev/zero",
}


def once(job):
    try:
        return attempt(job)
    except subprocess.TimeoutExpired:
        sh("podman", "rm", "-f", "-t", "0", f"t-oom-{job[0]}")
        return job[1], ["does not end"], False, 0


def attempt(job):
    number, (memory, swap, program, way) = job
    name = f"t-oom-{number}"
    options = ["--memory", f"{memory}m", "--memory-swap", f"{memory + swap}m", "--cpus", "1"]
    script = PROGRAMS[program]
    if way == "run":
        done = sh(*podman(name, options, "run", "--", "sh", "-c", script), timeout=90)
    else:
        done = sh(*podman(name, [*options, "--entrypoint", "sh", "-e", f"SCRIPT={script}"], "-c", '/sandhopper start; sh -c "$SCRIPT"; code=$?; echo alive; sleep 6; exit $code'), timeout=90)
        if "alive" not in done.stdout:
            # The kernel went on and killed the first process of the container, too: here that is a shell, not the agent.
            return (memory, swap, program, way), ["the whole container was killed"], False, 0
    all = reports(name)
    kills = [e for r in all for e in r.get("events", []) if e["k"] == "oom_kill"]
    wrong = []
    if done.returncode != 137:
        wrong.append(f"exit code {done.returncode}")
    if not sum(e["n"] for e in kills):
        wrong.append("no kill reported")
    if way == "run":
        ending = all[-1].get("run", {}) if all and all[-1]["why"] == "end" else {}
        if ending.get("signal") != 9 and ending.get("code") != 137:
            wrong.append(f"ending {ending}")
    return (memory, swap, program, way), wrong, any(e.get("who") for e in kills), sum(e["n"] for e in kills)


def main():
    runs = int(sys.argv[1]) if len(sys.argv) > 1 else 3
    only = sys.argv[2:]
    cases = [c for c in itertools.product([64, 128, 512], [0, 64], PROGRAMS, ["run", "start"]) if not only or c[2] in only]
    total, bad, named, reasons = collections.Counter(), collections.Counter(), collections.Counter(), collections.defaultdict(collections.Counter)
    with serving():
        # Not more than about 3 GB at a time.
        for size in (64, 128, 512):
            jobs = [(f"{size}-{i}", c) for i, c in enumerate(c for c in cases if c[0] == size for _ in range(runs))]
            with concurrent.futures.ThreadPoolExecutor(4 if size == 512 else 8) as pool:
                for case, wrong, name, _ in pool.map(once, jobs):
                    total[case] += 1
                    bad[case] += bool(wrong)
                    named[case] += name
                    reasons[case].update(wrong)
    for case in cases:
        memory, swap, program, way = case
        print(f"{'WRONG' if bad[case] else 'ok   '} {memory:4} MB, {swap:2} MB swap, {program:10}, {way:5}: {total[case] - bad[case]} of {total[case]} fine, {named[case]} with a name", dict(reasons[case]) or "")
    print(f"{sum(total.values()) - sum(bad.values())} fine, {sum(bad.values())} wrong")
    sys.exit(bool(sum(bad.values())))


main()
