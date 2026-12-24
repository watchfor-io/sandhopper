#!/usr/bin/env python3
"""The real program in real containers: as first process, with orphans, signals, a terminal, pauses and too little memory.

Needs podman, openssl and dist/ from scripts/build.sh. IMAGE is any small Linux image with sh, for example alpine."""
import contextlib, json, os, pty, re, select, signal, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
IMAGE = os.environ.get("IMAGE", "docker.io/library/alpine")
PORT = os.environ.get("PORT", "18490")
KEY = "wfsk_abcdefghijkl_" + "A" * 43  # made up
VERSION = re.search(r'^version = "(.*)"', open(ROOT + "/Cargo.toml").read(), re.M)[1]
PROGRAM = f"{os.environ.get('DIST', ROOT + '/dist')}/{VERSION}/sandhopper-linux-amd64"
work = tempfile.mkdtemp(prefix="sandhopper-container-")
names, results = [], []


def sh(*words, **more):
    return subprocess.run(words, capture_output=True, text=True, **more)


def podman(name, options, *command):
    """The words of `podman run`. Every container has its own id for the reports: its name."""
    names.append(name)
    token = sh(PROGRAM, "token", "--sandbox", name, env={"WATCHFOR_KEY": KEY}).stdout.strip()
    return ["podman", "run", "--rm", "--name", name, "--network", "host", "-v", f"{PROGRAM}:/sandhopper:ro", "-v", f"{work}/ca.pem:/ca.pem:ro",
            "-e", "SSL_CERT_FILE=/ca.pem", "-e", f"WATCHFOR_URL=https://localhost:{PORT}", "-e", f"WATCHFOR_TOKEN={token}", "--entrypoint", "/sandhopper", *options, IMAGE, *command]


def reports(name):
    with open(work + "/log") as log:
        return [r["report"] | {"at": r["at"]} for r in map(json.loads, log) if r["report"]["id"] == name]


def wait_for(name, count, seconds=15):
    end = time.time() + seconds
    while len(reports(name)) < count and time.time() < end:
        time.sleep(0.05)
    return reports(name)


def expect(what, fine, details=""):
    results.append(fine)
    print(("ok    " if fine else "WRONG ") + what + ("" if fine else f"\n      {details}"), flush=True)


def test_run_as_first_process():
    done = sh(*podman("t-code", ["-i"], "run", "--", "sh", "-c", "cat; echo no >&2; exit 3"), input="through\n")
    last = reports("t-code")[-1]
    expect("exit code, input, output and errors pass through", (done.returncode, done.stdout, done.stderr) == (3, "through\n", "no\n"), done)
    expect("the ending is reported", last["why"] == "end" and last["run"]["name"] == "sh" and last["run"]["code"] == 3, last)


def test_orphans():
    script = "for i in 1 2 3 4 5; do (sleep 0.$i &) ; done; sleep 1.5; grep -l 'State:.Z' /proc/[0-9]*/status 2>/dev/null | wc -l"
    done = sh(*podman("t-orphans", [], "run", "--", "sh", "-c", script))
    expect("run collects orphans", done.stdout.strip() == "0", done)
    subprocess.Popen(podman("t-orphans-2", []), stderr=subprocess.DEVNULL)
    wait_for("t-orphans-2", 1)
    done = sh("podman", "exec", "t-orphans-2", "sh", "-c", script)
    sh("podman", "stop", "-t", "5", "t-orphans-2")
    expect("the agent alone as first process collects orphans, too", done.stdout.strip() == "0", done)


def test_stop():
    script = 'trap "echo asked; exit 9" TERM; echo ready; while :; do sleep 0.1; done'
    c = subprocess.Popen(podman("t-term", [], "run", "--", "sh", "-c", script), stdout=subprocess.PIPE, text=True)
    c.stdout.readline()
    wait_for("t-term", 1)
    begin = time.time()
    sh("podman", "stop", "-t", "10", "t-term")
    out, code, took = c.stdout.read(), c.wait(), time.time() - begin
    last = reports("t-term")[-1]
    expect("TERM reaches the command once, its code comes back", (out, code) == ("asked\n", 9), (out, code))
    expect("the ending is reported in time", last["why"] == "end" and last["run"]["code"] == 9 and took < 3, (took, last))

    c = subprocess.Popen(podman("t-term-2", []), stderr=subprocess.PIPE, text=True)
    wait_for("t-term-2", 1)
    begin = time.time()
    sh("podman", "stop", "-t", "10", "t-term-2")
    code, took = c.wait(), time.time() - begin
    expect("the agent alone says goodbye and ends with 0", code == 0 and took < 3 and reports("t-term-2")[-1]["why"] == "end", (code, took))


def test_terminal():
    script = "n=0; trap 'n=$((n+1)); echo int $n' INT; echo ready; for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do sleep 0.1; done; exit 4"
    pid, terminal = pty.fork()
    if pid == 0:
        words = podman("t-terminal", ["-it"], "run", "--", "sh", "-c", script)
        os.execvp(words[0], words)
    out, sent, end = b"", False, time.time() + 20
    while time.time() < end:
        if select.select([terminal], [], [], 0.1)[0]:
            try:
                piece = os.read(terminal, 1000)
            except OSError:
                break
            if not piece:
                break
            out += piece
        if b"ready" in out and not sent:
            time.sleep(0.4)
            os.write(terminal, b"\x03")
            sent = True
    code = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    expect("Ctrl-C arrives exactly once and the command decides", code == 4 and out.count(b"int 1") == 1 and b"int 2" not in out, (code, out))


def test_supervisor_killed():
    c = subprocess.Popen(podman("t-killed", []), stderr=subprocess.DEVNULL)  # an agent as first process, so that the container lives on
    wait_for("t-killed", 1)
    sh("podman", "exec", "-d", "t-killed", "/sandhopper", "run", "--", "sleep", "77")
    time.sleep(1)
    sh("podman", "exec", "t-killed", "sh", "-c", "kill -9 $(pgrep -f 'sandhopper run' | head -n1)")
    time.sleep(1)
    alive = sh("podman", "exec", "t-killed", "pgrep", "-x", "sleep").stdout
    runs = [r for r in reports("t-killed") if "run" in r]
    sh("podman", "stop", "-t", "5", "t-killed")
    c.wait()
    expect("if run is killed, the command goes with it", alive == "", alive)
    expect("and that is not reported as a clean end", len(runs) == 1 and runs[0]["why"] == "event" and runs[0]["run"].get("signal") == 9, runs)


def test_memory():
    def kill(name, script):
        done = sh(*podman(name, ["--memory", "64m", "--memory-swap", "64m"], "run", "--", "sh", "-c", script))
        all = reports(name)
        return [e for r in all for e in r.get("events", []) if e["k"] == "oom_kill"], {s.get("mem_total") for r in all for s in r.get("samples", [])}, done

    # `tail` keeps a line without end in memory, so this fills it within a tenth of a second.
    for i in range(5):
        kills, totals, done = kill(f"t-memory-{i}", "sleep 1; tail /dev/zero; sleep 1; exit 5")
        expect("a sudden lack of memory: the kill is reported, the agent lives", [e["n"] for e in kills] == [1] and done.returncode == 5, (kills, done))
        expect("the limit is that of the container", totals == {64 << 20}, totals)
    done = sh(*podman("t-memory-command", ["--memory", "64m", "--memory-swap", "64m"], "run", "--", "tail", "/dev/zero"))
    end = reports("t-memory-command")[-1]
    names = [e.get("who") for r in reports("t-memory-command") for e in r.get("events", []) if e["k"] == "oom_kill"]
    expect("the command itself is killed for memory", (done.returncode, end["why"], end.get("run", {}).get("signal"), names) == (137, "end", 9, ["tail"]), (done, end))
    kills, _, done = kill("t-memory-name", "(head -c 30000000 /dev/zero; sleep 6; cat /dev/zero) | tail; sleep 1")
    expect("a process that was large for some seconds is named", [e.get("who") for e in kills] == ["tail"], (kills, done))


def test_ids():
    # With the network of the host, the host name is the host's. A key, or a token for any sandbox, leaves the id to the agent.
    token = sh(PROGRAM, "token", env={"WATCHFOR_KEY": KEY}).stdout.strip()
    seen = []
    for i in range(2):
        words = podman(f"t-id-{i}", ["-e", f"WATCHFOR_TOKEN={token}"], "check")
        words[words.index("--rm")] = "--cidfile=" + f"{work}/cid-{i}"
        done = sh(*words)
        with open(f"{work}/cid-{i}") as file:
            seen.append((file.read()[:12], re.search(r"reports as (\S+)\.", done.stdout)))
    fine = all(there and there[1] == real for real, there in seen) and seen[0][0] != seen[1][0]
    expect("containers with the network of the host are told apart, by the number podman shows", fine, seen)


def test_limits_of_the_command():
    ask = "ulimit -Hc; ulimit -Sc; ulimit -n; cat /proc/self/oom_score_adj; cut -d' ' -f19,41 /proc/self/stat; grep -E 'Sig|Cap|NoNew|Seccomp' /proc/self/status"
    options = ["--ulimit", "core=-1:-1"]
    plain = sh(*podman("t-plain", [*options, "--entrypoint", "sh"], "-c", ask)).stdout
    beside = sh(*podman("t-beside", options, "run", "--", "sh", "-c", ask)).stdout
    expect("the command has the same limits, signals and priority as without the agent", plain == beside and plain.startswith("unlimited"), (plain, beside))


def test_little_room():
    done = sh(*podman("t-few", ["--pids-limit", "2"], "run", "--", "sh", "-c", "echo fine; exit 6"))
    expect("no room for the agent: the command does not notice", (done.returncode, done.stdout) == (6, "fine\n"), done)
    options = ["--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", "--user", "12345", "--memory", "16m", "--cpus", "0.125"]
    done = sh(*podman("t-strict", options, "run", "--", "sh", "-c", "sleep 2; exit 0"))
    first = reports("t-strict")[0]["samples"][0] if reports("t-strict") else {}
    expect("read-only, without rights, an eighth of a processor", done.returncode == 0 and first.get("cores") == 0.125 and first.get("mem_total") == 16 << 20, (done, first))


def test_start():
    done = sh(*podman("t-start", ["--entrypoint", "sh"], "-c", "/sandhopper start; /sandhopper start; echo code $?; sleep 6.5; kill $(pgrep sandhopper); sleep 1; pgrep sandhopper; echo end"))
    all = reports("t-start")
    expect("a second start says that one is running", "already running" in done.stdout and "code 0" in done.stdout and done.stdout.endswith("code 0\nend\n"), done)
    expect("start, a second report after 5 s, end", [r["why"] for r in all] == ["start", "tick", "end"], [r["why"] for r in all])


def test_last_words():
    # The file system in memory is what fills it: it stays until somebody deletes it, unlike files on the disk.
    fill = "for i in $(seq 13); do dd if=/dev/zero of=/m/$i bs=1M count=9 2>/dev/null; sleep 1; done; echo full $(date +%s); sleep 7"
    script = f"/sandhopper start; dd if=/dev/zero of=/tmp/big bs=1M count=300 2>/dev/null; cat /tmp/big >/dev/null; sleep 7; echo cache $(date +%s); {fill}; rm /m/*; sleep 7; {fill}"
    options = ["--memory", "128m", "--memory-swap", "128m", "--tmpfs", "/m:rw,size=200m", "--entrypoint", "sh"]
    done = sh(*podman("t-words", options, "-c", script))
    times = [int(line.split()[1]) for line in done.stdout.splitlines() if line.startswith(("cache", "full"))]
    told = [(r, e) for r in reports("t-words") for e in r.get("events", []) if e["k"] == "mem_high"]
    full = [r["samples"][-1]["mem_used"] / r["samples"][-1]["mem_total"] for r, _ in told]
    expect("memory gets high twice: told twice, not for file cache", len(told) == 2 and len(times) == 3 and told[0][1]["t"] > times[0], (told, times, done.stderr))
    if len(told) == 2 and len(times) == 3:
        expect("with the memory of that moment", all(0.9 <= f < 0.97 for f in full), full)
        expect("before the memory is full", all(r["at"] < t + 0.5 for (r, _), t in zip(told, times[1:])), ([r["at"] for r, _ in told], times))


def test_no_limit_no_words():
    sh(*podman("t-nolimit", ["--tmpfs", "/m:rw,size=300m", "--entrypoint", "sh"], "-c", "/sandhopper start; dd if=/dev/zero of=/m/x bs=1M count=200 2>/dev/null; sleep 7"))
    all = reports("t-nolimit")
    expect("without a limit nothing is said about it", len(all) >= 2 and not any(e["k"] == "mem_high" for r in all for e in r.get("events", [])), all)


def test_busy():
    script = "sleep 1; /sandhopper start; sleep 1; for i in $(seq 100); do (while :; do :; done) & done; sleep 30"
    run = podman("t-busy", ["--entrypoint", "sh"], "-c", script)
    box = subprocess.Popen(run, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    while not (first := sh("podman", "inspect", "-f", "{{.State.Pid}}", "t-busy").stdout.strip()).strip("0"):
        time.sleep(0.05)
    os.sched_setaffinity(int(first), {max(os.sched_getaffinity(0))})  # what it starts from now on inherits this
    box.wait()
    came = [r["at"] for r in reports("t-busy")]
    gaps = [round(b - a, 1) for a, b in zip(came, came[1:])]
    expect("a hundred busy processes on one processor: the reports come in time", len(came) >= 4 and max(gaps) < 9, gaps)


def test_keeper():
    script = "/sandhopper start; sleep 2; kill -9 $(pgrep -o sandhopper); sleep 1.5; pgrep sandhopper; echo left"
    done = sh(*podman("t-keeper", ["--entrypoint", "sh"], "-c", script))
    expect("if the keeper is killed, the agent says goodbye by itself", done.stdout.endswith("\nleft\n") and reports("t-keeper")[-1]["why"] == "end", (done, reports("t-keeper")))
    script = "/sandhopper & sleep 2; kill -9 $(pgrep -n sandhopper); wait $!; echo code $?; sleep 1; pgrep sandhopper; echo left"
    done = sh(*podman("t-on-purpose", ["--entrypoint", "sh"], "-c", script))
    expect("an agent that somebody killed on purpose does not come back", "code 137\nleft\n" in done.stdout and len({r["boot"] for r in reports("t-on-purpose")}) == 1, done)


def test_pause():
    c = subprocess.Popen(podman("t-pause", []), stderr=subprocess.DEVNULL)
    before = wait_for("t-pause", 2)
    paused = sh("podman", "pause", "t-pause")
    if paused.returncode:
        print("skip  a pause: " + paused.stderr.strip())
    else:
        time.sleep(45)
        sh("podman", "unpause", "t-pause")
        time.sleep(2)
        after = reports("t-pause")[len(before):]
        kinds = [e for r in after for e in r.get("events", []) if e["k"] == "restore"]
        first = next((r for r in after if r["why"] == "restore"), {})
        fine = first.get("id") == "t-pause" and first.get("from") == "t-pause" and first["boot"] != before[0]["boot"] and len(kinds) == 1 and 30 <= kinds[0]["n"] <= 50
        expect("a pause of 45 s is a restore of the same sandbox", fine, after)
    sh("podman", "stop", "-t", "5", "t-pause")
    c.wait()


@contextlib.contextmanager
def serving():
    """A server for the reports, with a certificate for it."""
    files = {"cert": work + "/cert.pem", "key": work + "/key.pem"}
    new = ["openssl", "req", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes"]
    sh(*new, "-x509", "-days", "2", "-subj", "/CN=sandhopper tests", "-keyout", work + "/ca.key", "-out", work + "/ca.pem", check=True)
    sh(*new, "-subj", "/CN=localhost", "-keyout", files["key"], "-out", work + "/csr", check=True)
    with open(work + "/ext", "w") as ext:
        ext.write("subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\n")
    sh("openssl", "x509", "-req", "-days", "2", "-in", work + "/csr", "-CA", work + "/ca.pem", "-CAkey", work + "/ca.key", "-CAcreateserial", "-extfile", work + "/ext", "-out", files["cert"], check=True)
    os.chmod(work, 0o755)
    server = subprocess.Popen([sys.executable, os.path.dirname(os.path.abspath(__file__)) + "/server.py", PORT, work])
    try:
        time.sleep(1)
        if server.poll() is not None:
            sys.exit("the server for the reports does not start: is another test running?")
        yield
    finally:
        for name in names:
            sh("podman", "rm", "-f", "-t", "0", "--ignore", name)
        server.terminate()
        sh("rm", "-rf", work)


def main():
    with serving():
        chosen = sys.argv[1:]
        for name, test in list(globals().items()):
            if name.startswith("test_") and (not chosen or name[5:] in chosen):
                try:
                    test()
                except Exception as problem:  # the others still get their turn
                    expect(name, False, repr(problem))
    print(f"{results.count(True)} fine, {results.count(False)} wrong")
    sys.exit(not all(results))


if __name__ == "__main__":
    main()
