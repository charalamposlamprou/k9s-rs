#!/usr/bin/env python3
"""Head-to-head benchmark of three Kubernetes TUIs: k9s-rs, k9s and sofka.

    uv run --with pyte --with psutil scripts/bench-tui.py [options]

The method follows the one sofka published in docs/benchmark-k9s.md
(re-implemented here, no code shared):

Terminal and environment
    Every launch gets its own pty, 180 columns x 50 rows, TERM=xterm-256color,
    and a scrubbed environment: only PATH, HOME, KUBECONFIG, TERM and the locale (LANG, LC_ALL, LC_CTYPE) survive;
    every K9S_*, SOFKA_* and K9SRS_* variable is dropped; K9SRS_NO_UPDATE_CHECK=1
    is set; XDG_CONFIG_HOME, XDG_DATA_HOME, XDG_STATE_HOME and XDG_CACHE_HOME
    point at fresh, empty temp dirs, deleted after the launch.

    k9s isolation: on macOS k9s defaults to ~/Library/Application Support/k9s,
    but it resolves its directories through the XDG library, which honours the
    XDG_* variables when they are set. With the four XDG_* dirs set, `k9s info`
    reports config, skins, plugins, aliases, hotkeys, views, context configs,
    logs, benchmarks and screen dumps all under those temp dirs, so the user's
    k9s config is never read. K9S_CONFIG_DIR is deliberately NOT used: it moves
    config but sends the log to the shared /tmp/<user>/k9s instead. The harness
    checks before running that `k9s info` under the scrubbed environment points
    only inside the temp dirs, and refuses to run otherwise.

Commands (same kubeconfig, explicit --context, read-only, all namespaces, pods)
    k9s-rs --context CTX --readonly -A pods
    k9s    --context CTX --readonly -A -c pods --splashless --logoless
    sofka  --context CTX --readonly -A pods

Scenarios per trial, timed with perf_counter, screen polled every 5 ms:
    startup            spawn until ready: the title's pod count >= threshold
                       (default 95% of `kubectl get pods -A`) and >= 20 rows
                       show Running, Pending, Succeeded or Completed
    rss                5 s after ready, 5 samples 0.25 s apart, process tree
                       RSS summed, median in MiB
    idle_cpu           CPU% of the process tree over 10 s with no input
    filter_apply       `/`, a Running pod's name, Enter; until the count shows 1
                       and the pod's row is visible. The pod is shop/duo when
                       its name is neither a substring nor a subsequence of any
                       other pod's "namespace name" (sofka filters fuzzily),
                       else the shortest Running pod that qualifies
    filter_clear       Escape; until the shown count is >= threshold again
    open_statefulsets  `:statefulsets` Enter; until the statefulsets title count
                       is >= --sts-min (default: min(5, StatefulSets in the
                       cluster)); when the cluster has fewer than 5, bench-sts
                       must also be visible (see --sts-min / --sts-need-name)
    then Ctrl-C and SIGKILL to the whole process group.

Title count parsing (case-insensitive, commas allowed in numbers):
    k9s     Pods(all)[N] or Pods(all)[shown/total]
    k9s-rs  pods(all)[N] or pods(all)[n/N]
    sofka   pods [N or pods [n/N (anything between the name and the bracket
            that is not a bracket or newline, up to 40 chars)
  For readiness the total is used; for filter apply/clear the shown count.

Trials alternate tool order: A,B,C then C,B,A, ... A timed-out scenario
records None. Command timings (--version / --help; k9s: `version --short`,
`--help`) use 1 warm-up and 100 measured runs, alternating order, output to
/dev/null.

Output: JSON in docs/benchmarks/<date>-k9s-rs-vs-k9s-vs-sofka.json (raw
trials, summary, versions, machine, kind/kubectl versions, pod count,
threshold, commands, environment rules; no pod names or screen contents) and a
Markdown summary table on stdout.

`--check` launches each tool once, prints the screen at readiness, after the
filter and after opening statefulsets, with what the parser read, and exits.
"""

import argparse
import datetime
import fcntl
import json
import os
import platform
import re
import select
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import termios
import time

import psutil
import pyte

COLS, ROWS = 180, 50
POLL = 0.005
STATUS_RE = re.compile(r"\b(Running|Pending|Succeeded|Completed)\b")
NUM = r"(\d[\d,]*)"
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

KEEP_ENV = ("PATH", "HOME", "KUBECONFIG", "TERM", "LANG", "LC_ALL", "LC_CTYPE")
DROP_PREFIXES = ("K9S_", "SOFKA_", "K9SRS_")
ENV_RULES = {
    "keep": list(KEEP_ENV),
    "drop_prefixes": list(DROP_PREFIXES),
    "everything_else": "dropped",
    "set": {"TERM": "xterm-256color", "K9SRS_NO_UPDATE_CHECK": "1",
            "KUBECONFIG": "<absolute path of --kubeconfig>"},
    "fresh_empty_temp_dir_per_launch": ["XDG_CONFIG_HOME", "XDG_DATA_HOME",
                                        "XDG_STATE_HOME", "XDG_CACHE_HOME"],
    "k9s_isolation": "XDG_* temp dirs (k9s honours them on macOS; verified with `k9s info` before running); "
                     "K9S_CONFIG_DIR not used because it moves the log to the shared /tmp/<user>/k9s",
    "pty": f"{COLS}x{ROWS}",
}


def title_re(resource):
    # `<resource>` then up to 40 non-bracket chars, then `[N` or `[n/N`.
    return re.compile(rf"\b{resource}\b[^\[\]\n]{{0,40}}\[\s*{NUM}(?:\s*/\s*{NUM})?", re.I)


def to_int(s):
    return int(s.replace(",", "")) if s else None


def parse_count(text, resource):
    """Returns (shown, total) from the first title on screen, or None."""
    m = title_re(resource).search(text)
    if not m:
        return None
    shown = to_int(m.group(1))
    total = to_int(m.group(2)) if m.group(2) else shown
    return shown, total


TOOLS = {
    "k9s-rs": {
        "argv": lambda b, ctx: [b, "--context", ctx, "--readonly", "-A", "pods"],
        "version": lambda b: [b, "--version"],
        "help": lambda b: [b, "--help"],
    },
    "k9s": {
        "argv": lambda b, ctx: [b, "--context", ctx, "--readonly", "-A", "-c", "pods", "--splashless", "--logoless"],
        "version": lambda b: [b, "version", "--short"],
        "help": lambda b: [b, "--help"],
    },
    "sofka": {
        "argv": lambda b, ctx: [b, "--context", ctx, "--readonly", "-A", "pods"],
        "version": lambda b: [b, "--version"],
        "help": lambda b: [b, "--help"],
    },
}
ORDER = ["k9s-rs", "k9s", "sofka"]
SCENARIOS = ["startup", "rss", "idle_cpu", "filter_apply", "filter_clear", "open_statefulsets"]
UNITS = {"startup": "ms", "rss": "MiB", "idle_cpu": "%", "filter_apply": "ms",
         "filter_clear": "ms", "open_statefulsets": "ms", "version": "ms", "help": "ms"}


class Env:
    """A scrubbed environment with fresh XDG dirs; delete with cleanup()."""

    def __init__(self, kubeconfig):
        self.root = tempfile.mkdtemp(prefix="bench-tui.")
        env = {k: os.environ[k] for k in KEEP_ENV if k in os.environ}
        env = {k: v for k, v in env.items() if not k.startswith(DROP_PREFIXES)}
        env["TERM"] = "xterm-256color"
        env["KUBECONFIG"] = kubeconfig
        env["K9SRS_NO_UPDATE_CHECK"] = "1"
        for name in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"):
            d = os.path.join(self.root, name.lower())
            os.mkdir(d)
            env[name] = d
        self.env = env

    def cleanup(self):
        shutil.rmtree(self.root, ignore_errors=True)


class Screen(pyte.Screen):
    """Answers terminal queries (cursor position, device attributes) so a
    program that asks doesn't sit waiting for a reply."""

    def __init__(self, cols, rows, fd):
        super().__init__(cols, rows)
        self.fd = fd

    def write_process_input(self, data):
        try:
            os.write(self.fd, data.encode())
        except OSError:
            pass


class Tui:
    def __init__(self, argv, env):
        self.master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
        self.screen = Screen(COLS, ROWS, self.master)
        self.stream = pyte.ByteStream(self.screen)

        def make_ctty():
            os.setsid()  # own session and process group: killpg takes it all
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.t0 = time.perf_counter()
        self.proc = subprocess.Popen(argv, stdin=slave, stdout=slave, stderr=slave,
                                     preexec_fn=make_ctty, env=env, close_fds=True)
        os.close(slave)
        self.ps = psutil.Process(self.proc.pid)

    def pump(self, timeout):
        r, _, _ = select.select([self.master], [], [], timeout)
        if not r:
            return False
        try:
            data = os.read(self.master, 1 << 16)
        except OSError:
            time.sleep(timeout)
            return False
        if data:
            self.stream.feed(data)
        return bool(data)

    def drain(self, secs):
        end = time.perf_counter() + secs
        while (left := end - time.perf_counter()) > 0:
            self.pump(min(left, 0.05))

    def text(self):
        return "\n".join(self.screen.display)

    def wait(self, pred, timeout, start):
        """Polls every 5 ms until pred(screen text); returns seconds since
        `start`, or None on timeout or exit."""
        while True:
            # Read whatever has arrived before looking, so the check sees the
            # latest frame.
            while self.pump(0):
                pass
            if pred(self.text()):
                return time.perf_counter() - start
            if time.perf_counter() - start > timeout or self.proc.poll() is not None:
                return None
            self.pump(POLL)

    def write(self, s):
        os.write(self.master, s.encode())

    def tree(self):
        try:
            return [self.ps] + self.ps.children(recursive=True)
        except psutil.NoSuchProcess:
            return []

    def rss(self):
        total = 0
        for p in self.tree():
            try:
                total += p.memory_info().rss
            except psutil.NoSuchProcess:
                pass
        return total

    def cpu(self):
        total = 0.0
        for p in self.tree():
            try:
                t = p.cpu_times()
                total += t.user + t.system
            except psutil.NoSuchProcess:
                pass
        return total

    def close(self):
        if self.proc.poll() is None:
            try:
                self.write("\x03")
            except OSError:
                pass
            end = time.perf_counter() + 2
            while self.proc.poll() is None and time.perf_counter() < end:
                self.pump(0.05)
        try:
            os.killpg(self.proc.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        self.proc.wait()
        os.close(self.master)

    def print_screen(self, label, extra=""):
        print(f"┌─ {label} {extra} " + "─" * max(0, COLS - len(label) - len(extra) - 4) + "┐")
        for line in self.screen.display:
            print(f"│{line}│")
        print("└" + "─" * COLS + "┘")


def kubectl(args, kubeconfig, ctx):
    r = subprocess.run(["kubectl", "--kubeconfig", kubeconfig, "--context", ctx, *args],
                       capture_output=True, text=True, timeout=120)
    if r.returncode:
        sys.exit(f"bench-tui: kubectl {' '.join(args)} failed: {r.stderr.strip()}")
    return r.stdout


def pick_filter_target(kubeconfig, ctx, preferred):
    out = kubectl(["get", "pods", "-A", "-o",
                   "custom-columns=NS:.metadata.namespace,NAME:.metadata.name,PHASE:.status.phase",
                   "--no-headers"], kubeconfig, ctx)
    pods = [line.split() for line in out.splitlines() if line.strip()]
    rows = [f"{p[0]} {p[1]}" for p in pods]

    def subseq(needle, hay):
        it = iter(hay)
        return all(ch in it for ch in needle)

    def unique(name):
        # sofka's filter is fuzzy (a subsequence match), so the name must not
        # be a substring or a subsequence of any other pod's namespace + name.
        return sum(1 for r in rows if subseq(name, r)) == 1

    ns, name = preferred
    if any(p[0] == ns and p[1] == name and p[2] == "Running" for p in pods) and unique(name):
        return name, "seeded"
    for p in sorted(pods, key=lambda p: len(p[1])):
        if p[2] == "Running" and unique(p[1]):
            return p[1], "kubectl"
    sys.exit("bench-tui: no Running pod with a unique name to filter on")


def check_k9s_isolation(k9s_bin, kubeconfig):
    e = Env(kubeconfig)
    try:
        r = subprocess.run([k9s_bin, "info"], env=e.env, capture_output=True, text=True, timeout=30)
        out = re.sub(r"\x1b\[[0-9;]*m", "", r.stdout)
        paths = re.findall(r":\s+(/\S+)", out)
        bad = [p for p in paths if not os.path.realpath(p).startswith(os.path.realpath(e.root))]
        if not paths or bad:
            sys.exit(f"bench-tui: k9s is not isolated by the XDG dirs: {bad or out}")
        return len(paths)
    finally:
        e.cleanup()


def run_trial(tool, cfg, a, check=False):
    """One launch running every scenario; returns {scenario: value or None}."""
    res = dict.fromkeys(SCENARIOS)
    e = Env(a.kubeconfig_abs)
    t = Tui(cfg["argv"], e.env)
    T = a.timeout
    try:
        def ready(txt):
            c = parse_count(txt, "pods")
            return c is not None and c[1] >= a.threshold and len(STATUS_RE.findall(txt)) >= 20 \
                and sum(1 for ln in txt.splitlines() if STATUS_RE.search(ln)) >= 20

        took = t.wait(ready, T, t.t0)
        res["startup"] = None if took is None else took * 1000
        if check:
            t.print_screen(f"{tool}: {'ready' if took else 'NOT READY (timeout)'}",
                           f"parsed pods={parse_count(t.text(), 'pods')}")
        if took is None:
            return res

        if not check:
            t.drain(5)
            samples = []
            for i in range(5):
                samples.append(t.rss())
                if i < 4:
                    t.drain(0.25)
            res["rss"] = statistics.median(samples) / (1 << 20)
            c0, w0 = t.cpu(), time.perf_counter()
            t.drain(10)
            res["idle_cpu"] = (t.cpu() - c0) / (time.perf_counter() - w0) * 100
        else:
            t.drain(1)

        name = a.filter_target
        row_re = re.compile(rf"\b{re.escape(name)}\b.*\b(Running)\b")

        def filtered(txt):
            c = parse_count(txt, "pods")
            return c is not None and c[0] == 1 and any(row_re.search(ln) for ln in txt.splitlines())

        start = time.perf_counter()
        t.write("/")
        t.pump(0)
        t.write(name + "\r")
        took = t.wait(filtered, T, start)
        res["filter_apply"] = None if took is None else took * 1000
        if check:
            t.drain(0.3)
            t.print_screen(f"{tool}: filter", f"parsed pods={parse_count(t.text(), 'pods')}")

        def cleared(txt):
            c = parse_count(txt, "pods")
            return c is not None and c[0] >= a.threshold

        start = time.perf_counter()
        t.write("\x1b")
        took = t.wait(cleared, T, start)
        # Without a filter applied there is nothing to clear: the count is
        # already high and the timing would be meaningless.
        res["filter_clear"] = took * 1000 if took is not None and res["filter_apply"] is not None else None
        if check:
            t.print_screen(f"{tool}: filter cleared", f"parsed pods={parse_count(t.text(), 'pods')}")
        # A lone ESC must not be glued to the next key into an escape sequence.
        t.drain(0.2)

        def sts(txt):
            c = parse_count(txt, "statefulsets")
            if c is None or c[0] < a.sts_min:
                return False
            return not a.sts_need_name or "bench-sts" in txt

        start = time.perf_counter()
        t.write(":")
        t.pump(0)
        t.write("statefulsets\r")
        took = t.wait(sts, T, start)
        res["open_statefulsets"] = None if took is None else took * 1000
        if check:
            t.drain(0.3)
            t.print_screen(f"{tool}: statefulsets", f"parsed sts={parse_count(t.text(), 'statefulsets')}")
        return res
    finally:
        t.close()
        e.cleanup()


def time_command(argv, kubeconfig):
    e = Env(kubeconfig)
    try:
        t0 = time.perf_counter()
        subprocess.run(argv, env=e.env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL)
        return (time.perf_counter() - t0) * 1000
    finally:
        e.cleanup()


def p95(xs):
    xs = sorted(xs)
    k = (len(xs) - 1) * 0.95
    lo = int(k)
    hi = min(lo + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def summarize(values):
    ok = [v for v in values if v is not None]
    s = {"completed": len(ok), "timed_out": len(values) - len(ok)}
    if ok:
        s.update(median=statistics.median(ok), min=min(ok), max=max(ok), p95=p95(ok))
    return s


def capture(argv, env=None):
    try:
        r = subprocess.run(argv, capture_output=True, text=True, timeout=30, env=env)
        return re.sub(r"\x1b\[[0-9;]*m", "", (r.stdout + r.stderr)).strip()
    except (OSError, subprocess.TimeoutExpired) as err:
        return f"unavailable: {err}"


def fmt(s, unit):
    if "median" not in s:
        return "n/a"
    d = 1 if unit in ("MiB", "%") else 0
    return f"{s['median']:.{d}f} (p95 {s['p95']:.{d}f})"


def markdown(summary, tools, meta):
    names = {"startup": "Startup to ready", "rss": "RSS after ready", "idle_cpu": "Idle CPU (10 s)",
             "filter_apply": "Filter apply", "filter_clear": "Filter clear",
             "open_statefulsets": "Open statefulsets", "version": "`--version`", "help": "`--help`"}
    lines = [f"## k9s-rs vs k9s vs sofka ({meta['date']})", "",
             f"{meta['pods']} pods, ready threshold {meta['threshold']}, {meta['trials']} trial(s); "
             "median (p95), lower is better.", "",
             "| Metric | " + " | ".join(tools) + " |",
             "|---|" + "---:|" * len(tools)]
    for metric in [m for m in [*SCENARIOS, "version", "help"] if any(m in summary[t] for t in tools)]:
        u = UNITS[metric]
        cells = []
        for t in tools:
            s = summary[t].get(metric)
            if s is None:
                cells.append("n/a")
                continue
            c = fmt(s, u)
            if s["timed_out"]:
                c += f" [{s['timed_out']} timed out]"
            cells.append(c)
        lines.append(f"| {names[metric]} ({u}) | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--context", default="kind-k9srs-dev")
    ap.add_argument("--kubeconfig", default=".dev/kubeconfig",
                    help="relative paths resolve against the cwd, then the repo root")
    ap.add_argument("--trials", type=int, default=10)
    ap.add_argument("--command-runs", type=int, default=100)
    ap.add_argument("--skip-commands", action="store_true")
    ap.add_argument("--only", default=",".join(ORDER), help="comma-separated subset of " + ",".join(ORDER))
    ap.add_argument("--check", action="store_true",
                    help="print each tool's screen at readiness, filtered and on statefulsets; then exit")
    ap.add_argument("--k9s-rs-bin", default=shutil.which("k9s-rs") or "k9s-rs")
    ap.add_argument("--k9s-bin", default=shutil.which("k9s") or "k9s")
    ap.add_argument("--sofka-bin", default=shutil.which("sofka") or "sofka")
    ap.add_argument("--threshold", type=int, help="ready pod count (default: 95%% of kubectl's count)")
    ap.add_argument("--timeout", type=float, default=60, help="seconds per scenario")
    ap.add_argument("--filter-pod", default="shop/duo", help="preferred NS/NAME to filter on")
    ap.add_argument("--sts-min", type=int,
                    help="statefulsets count to wait for (default: min(5, StatefulSets in the cluster))")
    ap.add_argument("--sts-need-name", choices=["auto", "yes", "no"], default="auto",
                    help="also require bench-sts on screen (auto: when the cluster has < 5 StatefulSets)")
    ap.add_argument("--out", help="JSON path (default docs/benchmarks/<date>-k9s-rs-vs-k9s-vs-sofka.json)")
    a = ap.parse_args()

    tools = [t.strip() for t in a.only.split(",") if t.strip()]
    for t in tools:
        if t not in TOOLS:
            ap.error(f"unknown tool {t}")
    bins = {"k9s-rs": a.k9s_rs_bin, "k9s": a.k9s_bin, "sofka": a.sofka_bin}
    kc = a.kubeconfig
    if not os.path.isabs(kc) and not os.path.exists(kc):
        kc = os.path.join(REPO, kc)
    if not os.path.exists(kc):
        ap.error(f"kubeconfig {a.kubeconfig} not found")
    a.kubeconfig_abs = os.path.abspath(kc)

    pods = len([ln for ln in kubectl(["get", "pods", "-A", "--no-headers"], a.kubeconfig_abs, a.context)
                .splitlines() if ln.strip()])
    explicit_threshold = a.threshold is not None
    a.threshold = a.threshold or int(pods * 0.95)
    sts_total = len([ln for ln in kubectl(["get", "statefulsets", "-A", "--no-headers"], a.kubeconfig_abs,
                                          a.context).splitlines() if ln.strip()])
    a.sts_min = a.sts_min or max(1, min(5, sts_total))
    a.sts_need_name = {"yes": True, "no": False, "auto": sts_total < 5}[a.sts_need_name]
    ns, _, name = a.filter_pod.partition("/")
    a.filter_target, filter_source = pick_filter_target(a.kubeconfig_abs, a.context, (ns, name))
    if "k9s" in tools:
        check_k9s_isolation(bins["k9s"], a.kubeconfig_abs)

    cfgs = {t: {"argv": TOOLS[t]["argv"](bins[t], a.context)} for t in tools}
    print(f"pods={pods} threshold={a.threshold} statefulsets={sts_total} sts_min={a.sts_min} "
          f"sts_need_name={a.sts_need_name} filter_target={a.filter_target} ({filter_source})", file=sys.stderr)

    if a.check:
        for t in tools:
            print(f"\n=== {t}: {' '.join(cfgs[t]['argv'])}")
            r = run_trial(t, cfgs[t], a, check=True)
            print(f"{t}: " + ", ".join(f"{k}={'%.0f ms' % v if v is not None else 'TIMEOUT'}"
                                       for k, v in r.items() if k not in ("rss", "idle_cpu")))
        return

    trials = []
    for rnd in range(a.trials):
        order = tools if rnd % 2 == 0 else tools[::-1]
        for t in order:
            r = run_trial(t, cfgs[t], a)
            trials.append({"round": rnd + 1, "tool": t, **r})
            print(f"round {rnd + 1} {t}: " + ", ".join(
                f"{k}={v:.1f}" if v is not None else f"{k}=TIMEOUT" for k, v in r.items()), file=sys.stderr)

    commands = {t: {"version": [], "help": []} for t in tools}
    if not a.skip_commands:
        for kind in ("version", "help"):
            for t in tools:  # warm-up
                time_command(TOOLS[t][kind](bins[t]), a.kubeconfig_abs)
            for i in range(a.command_runs):
                for t in (tools if i % 2 == 0 else tools[::-1]):
                    commands[t][kind].append(time_command(TOOLS[t][kind](bins[t]), a.kubeconfig_abs))
            print(f"commands {kind}: done", file=sys.stderr)

    summary = {}
    for t in tools:
        summary[t] = {m: summarize([r[m] for r in trials if r["tool"] == t]) for m in SCENARIOS}
        if not a.skip_commands:
            for kind in ("version", "help"):
                summary[t][kind] = summarize(commands[t][kind])

    date = datetime.date.today().isoformat()
    sysctl = lambda k: capture(["sysctl", "-n", k])
    e = Env(a.kubeconfig_abs)
    versions = {t: capture(TOOLS[t]["version"](bins[t]), e.env) for t in tools}
    e.cleanup()
    meta = {
        "date": date,
        "method": "after sofka docs/benchmark-k9s.md, re-implemented",
        "trials": a.trials,
        "order": "alternating each round: " + ",".join(tools) + " then " + ",".join(tools[::-1]),
        "pods": pods,
        "threshold": a.threshold,
        "threshold_rule": "explicit --threshold" if explicit_threshold else "95% of kubectl get pods -A",
        "statefulsets_in_cluster": sts_total,
        "open_statefulsets_condition": {"min_count": a.sts_min, "bench_sts_visible": a.sts_need_name},
        "filter_target": a.filter_target,
        "filter_target_source": filter_source,
        "ready_condition": "title pod total >= threshold and >= 20 rows with Running|Pending|Succeeded|Completed",
        "poll_interval_s": POLL,
        "timeout_s": a.timeout,
        "commands": {t: cfgs[t]["argv"] for t in tools},
        "command_timings": None if a.skip_commands else {
            "runs": a.command_runs, "warmup": 1,
            "argv": {t: {k: TOOLS[t][k](bins[t]) for k in ("version", "help")} for t in tools}},
        "environment": ENV_RULES,
        "versions": versions,
        "machine": {"cpu": sysctl("machdep.cpu.brand_string"), "memsize": sysctl("hw.memsize"),
                    "os": platform.platform(), "python": platform.python_version()},
        "kind_version": capture(["kind", "version"]),
        "kubectl_version": capture(["kubectl", "--kubeconfig", a.kubeconfig_abs, "--context", a.context,
                                    "version"]),
    }
    out = a.out or os.path.join(REPO, "docs", "benchmarks", f"{date}-k9s-rs-vs-k9s-vs-sofka.json")
    os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w") as f:
        json.dump({"meta": meta, "summary": summary, "trials": trials,
                   "command_runs": None if a.skip_commands else commands}, f, indent=2)
        f.write("\n")
    print(markdown(summary, tools, meta))
    print(f"\nJSON: {os.path.relpath(out)}", file=sys.stderr)


if __name__ == "__main__":
    main()
