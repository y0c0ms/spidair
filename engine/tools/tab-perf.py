#!/usr/bin/env python3
"""Side-tab performance: the render bench, the idle check of the real binary, and the gate that runs both.

    python3 tools/tab-perf.py render [--frames 1000] [--runs 1]   frame cost of every side tab and of the app frame
    python3 tools/tab-perf.py idle [--seconds 30] [--tabs all]    CPU, threads and redraws of the idle release binary
    python3 tools/tab-perf.py gate                                what `gate.sh full` runs (see the docstring below)

render runs `cargo test --release -p spidair-tui --lib --features tab-bench tab_render_bench -- --ignored` (the bench is in
crates/spidair-tui/src/panel/side/perf_tests.rs) and reads its TABPERF lines. idle drives the release `spidair` binary in
a pty (tools/tui-bench.py's Tty and SSE server), with a fake Prometheus for the Homelab tab, the models.dev catalogue off
and the layout pref set to show one tab, and reads /proc for the process and its threads. Its frames come from the
SPIDAIR_INPUT_TRACE file (one line per draw and per wait).

gate: the render bench best of 3 runs at 300 frames, every number against tools/budgets.toml [perf]: a run fails when its
best p99 is more than GATE_MARGIN over its budget. Then the idle check on the [perf.idle] gate_tabs for gate_seconds:
process CPU over its budget (with the same margin) or idle frames per second over the cap fails.
Budgets and the measured numbers: tools/budgets.toml [perf] and docs/engine/PERF-BUDGETS.md.
Python 3 stdlib only.
"""

import argparse
import importlib.util
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

ENGINE = Path(__file__).resolve().parent.parent
BUDGETS = tomllib.loads((ENGINE / "tools" / "budgets.toml").read_text())["perf"]
GATE_MARGIN = 1.5  # a measurement fails the gate when it is this far over its budget (noise margin, see PERF-BUDGETS.md)
GATE_RUNS = 3
GATE_FRAMES = 300
IDLE_MAX_LOAD = 4.0  # the gate's idle check is skipped above this 1-min load (see docs/engine/PERF-BUDGETS.md)
RENDER_MAX_LOAD = 4.0  # the render timings are skipped above this 1-min load: p99 triples on a busy machine (merge gate
# 2026-12-07 at load 18 failed 14 numbers that all pass at load 3). The skip is loud and logged for the nightly run.
SKIP_LOG = Path.home() / "build" / "logs" / "tab-perf-skipped.log"


def too_busy(load, limit):
    """Whether a 1-min load average is too high for a timing measurement."""
    return load > limit
CLK_TCK = os.sysconf("SC_CLK_TCK")
TABPERF = re.compile(
    r"^TABPERF (render|app) (\S+) (\d+x\d+) p50_us=([\d.]+) p99_us=([\d.]+) max_us=([\d.]+) allocs=([\d.]+)$", re.M
)


def _tui_bench():
    """tools/tui-bench.py is a script with a hyphen in its name: load it for its Tty, SSE server and app environment."""
    spec = importlib.util.spec_from_file_location("tui_bench", ENGINE / "tools" / "tui-bench.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# ---- render ----------------------------------------------------------------------------------------------------------


def parse_render(text):
    """{(kind, id, size): {p50, p99, max, allocs}} from the bench's TABPERF lines."""
    found = {}
    for m in TABPERF.finditer(text):
        kind, tab, size, p50, p99, mx, allocs = m.groups()
        found[(kind, tab, size)] = {"p50": float(p50), "p99": float(p99), "max": float(mx), "allocs": float(allocs)}
    return found


def run_render(frames):
    env = {**os.environ, "TAB_BENCH_FRAMES": str(frames)}
    cmd = ["cargo", "test", "--release", "-p", "spidair-tui", "--lib", "--features", "tab-bench", "tab_render_bench", "--", "--ignored", "--nocapture"]
    out = subprocess.run(cmd, cwd=ENGINE, env=env, capture_output=True, text=True)
    if out.returncode:
        raise SystemExit(f"tab render bench failed:\n{out.stdout[-3000:]}\n{out.stderr[-3000:]}")
    found = parse_render(out.stdout)
    if not found:
        raise SystemExit("tab render bench printed no TABPERF lines")
    return found


def budget_key(kind, tab, size):
    """The budget table and the tab's entry a measurement is checked against."""
    if kind == "render":
        return f"render_p99_us_{size}", tab
    return "app_p99_us_120x50", tab


def check_render(best, budgets=BUDGETS):
    """Failures (strings) of the best-of-runs measurements against their budgets. A tab without a budget fails too."""
    fails = []
    for (kind, tab, size), m in sorted(best.items()):
        table_name, entry = budget_key(kind, tab, size)
        table = budgets.get(table_name, {})
        if entry not in table:
            fails.append(f"{kind} {tab} {size}: no budget in tools/budgets.toml [perf.{table_name}]")
            continue
        limit = table[entry] * GATE_MARGIN
        if m["p99"] > limit:
            fails.append(
                f"{kind} {tab} {size}: p99 {m['p99']:.0f} us > {limit:.0f} us "
                f"(budget {table[entry]} us + 50 %)"
            )
    return fails


def best_of(runs):
    """Per key, the run whose p99 is lowest (its whole measurement, so the numbers belong together)."""
    best = {}
    for run in runs:
        for key, m in run.items():
            if key not in best or m["p99"] < best[key]["p99"]:
                best[key] = m
    return best


def print_render(best):
    print("| kind | tab | size | p50 us | p99 us | max us | allocs/frame |")
    print("|---|---|---|---|---|---|---|")
    for (kind, tab, size), m in sorted(best.items(), key=lambda kv: (kv[0][0], kv[0][2], kv[0][1])):
        print(f"| {kind} | {tab} | {size} | {m['p50']:.1f} | {m['p99']:.1f} | {m['max']:.1f} | {m['allocs']:.1f} |")


# ---- idle ------------------------------------------------------------------------------------------------------------


def fake_prometheus_answers():
    """The query string -> the live answer fixture the homelab tests replay, read from the crate's own sources."""
    crate = ENGINE / "crates" / "spidair-homelab"
    consts = {}
    text = (crate / "src" / "queries.rs").read_text()
    for m in re.finditer(r'pub const (\w+): &str\s*=\s*(?:r#"(.*?)"#|r"(.*?)")\s*;', text, re.S):
        consts[m.group(1)] = m.group(2) if m.group(2) is not None else m.group(3)
    answers = {}
    test = (crate / "tests" / "fake_prometheus.rs").read_text()
    for m in re.finditer(r'queries::(\w+),\s*include_str!\("fixtures/([\w.]+)"\)', test, re.S):
        query = consts[m.group(1)]
        answers[query] = (crate / "tests" / "fixtures" / m.group(2)).read_bytes()
    alerts = re.search(r'const ALERTS: &str = include_str!\("fixtures/([\w.]+)"\)', test).group(1)
    return answers, (crate / "tests" / "fixtures" / alerts).read_bytes()


class _PromHandler(BaseHTTPRequestHandler):
    def do_GET(self):  # noqa: N802 (http.server's name)
        url = urlparse(self.path)
        if url.path == "/api/v1/alerts":
            body = self.server.alerts
        elif url.path == "/api/v1/query":
            query = parse_qs(url.query).get("query", [""])[0]
            body = self.server.answers.get(query, b'{"status":"success","data":{"resultType":"vector","result":[]}}')
        else:
            self.send_response(404)
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):  # the bench's output is its own
        pass


def fake_prometheus():
    answers, alerts = fake_prometheus_answers()
    httpd = ThreadingHTTPServer(("127.0.0.1", 0), _PromHandler)
    httpd.daemon_threads = True
    httpd.answers, httpd.alerts = answers, alerts
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd, f"http://127.0.0.1:{httpd.server_address[1]}"


def git_repo(root):
    """A repository with 500 commits and 200 changed files: the git tab's state in the bench."""

    def git(*args):
        env = {k: v for k, v in os.environ.items() if k not in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE")}
        env.update(GIT_AUTHOR_NAME="bench", GIT_AUTHOR_EMAIL="bench@example.com",
                   GIT_COMMITTER_NAME="bench", GIT_COMMITTER_EMAIL="bench@example.com")
        subprocess.run(["git", "-c", "commit.gpgsign=false", *args], cwd=root, env=env, check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    git("init", "-q", "-b", "main")
    for i in range(200):
        path = root / "src" / f"module_{i:03}.rs"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("pub fn value() -> u32 { 0 }\n")
    git("add", "-A")
    git("commit", "-q", "-m", "initial import")
    for i in range(1, 500):
        git("commit", "-q", "--allow-empty", "-m", f"commit {i}")
    for i in range(200):
        (root / "src" / f"module_{i:03}.rs").write_text("pub fn value() -> u32 { 1 }\n")


def proc_ticks(pid):
    """(process ticks, {tid: (comm, ticks)}) from /proc: utime + stime, per thread and summed."""
    def ticks_of(stat_path):
        raw = Path(stat_path).read_text()
        comm = raw[raw.index("(") + 1 : raw.rindex(")")]
        fields = raw[raw.rindex(")") + 2 :].split()
        return comm, int(fields[11]) + int(fields[12])

    threads = {}
    for tid in os.listdir(f"/proc/{pid}/task"):
        try:
            threads[tid] = ticks_of(f"/proc/{pid}/task/{tid}/stat")
        except OSError:
            continue  # a thread that ended meanwhile
    return sum(t for _, t in threads.values()), threads


def trace_window(path, start):
    """The trace lines after byte offset `start`: draws (their microseconds), waits, the messages they returned, applies."""
    with open(path, "rb") as f:
        f.seek(start)
        text = f.read().decode(errors="replace")
    draws, waits, returned, applies = [], 0, 0, 0
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 3 and parts[1] == "draw":
            draws.append(int(parts[2].rstrip("us")))
        elif len(parts) >= 5 and parts[1] == "wait":
            waits += 1
            returned += int(parts[4])
        elif len(parts) >= 2 and parts[1] == "apply":
            applies += 1
    return {"frames": len(draws), "draw_us": sum(draws), "waits": waits, "returned": returned, "applies": applies}


def idle_run(tb, tab, seconds, repo, prom_url):
    """One tab shown (or the rail: `tab` None), idle for `seconds`, in a fresh release binary. Returns the measurements."""
    bin_path = ENGINE / "target" / "release" / "spidair"
    if not bin_path.exists():
        # A fresh merge worktree has no release binary (the render bench builds only spidair-tui's test binary): build
        # it, or the shell's exec fails and the check reports "exited at start" (2026-12-09, twice in a merge gate).
        subprocess.run(["cargo", "build", "--release", "--locked", "-p", "spidair", "--features", "gemini"],
                       cwd=ENGINE, check=True)
    agent_dir = Path(tempfile.mkdtemp(prefix="tab-idle-agent-"))
    try:
        env = tb.app_env(str(agent_dir), "http://127.0.0.1:9")
        settings = json.loads((agent_dir / "settings.json").read_text())
        settings["homelab"] = {"enabled": True, "url": prom_url, "refreshSecs": 30,
                               "grafana_url": ""}
        (agent_dir / "settings.json").write_text(json.dumps(settings))
        if tab is not None:
            prefs = {"subagents-tree": {"sidePanelCollapsed": False, "sidePanelTab": tab}}
            (agent_dir / "ui-prefs.json").write_text(json.dumps(prefs))
        trace = agent_dir / "input.trace"
        env.update({"SPIDAIR_MODELS_DEV_URL": "off", "SPIDAIR_INPUT_TRACE": str(trace)})
        cmd = f"cd {shlex.quote(str(repo))} && exec {shlex.quote(str(bin_path))} --no-session"
        tty = tb.Tty(["/bin/sh", "-c", cmd], 120, 50, env)
        tty.settle(limit=30.0)
        if not tty.alive():
            raise SystemExit(f"spidair exited at start (tab {tab})")
        ticks0, threads0 = proc_ticks(tty.pid)
        trace0 = trace.stat().st_size if trace.exists() else 0
        t0 = time.monotonic()
        tty.run_for(seconds)
        elapsed = time.monotonic() - t0
        ticks1, threads1 = proc_ticks(tty.pid)
        win = trace_window(trace, trace0) if trace.exists() else {}
        threads = {}
        for tid, (comm, ticks) in threads1.items():
            base = threads0.get(tid, (comm, 0))[1]
            threads[comm] = threads.get(comm, 0) + (ticks - base)
        tty.write(b"\x03")
        tty.run_for(0.2)
        try:
            os.kill(tty.pid, 9)
        except OSError:
            pass
        return {
            "tab": tab or "rail",
            "seconds": elapsed,
            "cpu_percent": (ticks1 - ticks0) / CLK_TCK / elapsed * 100,
            "frames_per_s": win.get("frames", 0) / elapsed,
            "draw_us_per_s": win.get("draw_us", 0) / elapsed,
            "wakeups_per_s": win.get("waits", 0) / elapsed,
            "threads": {c: round(t / CLK_TCK / elapsed * 100, 3) for c, t in threads.items() if t > 0},
        }
    finally:
        shutil.rmtree(agent_dir, ignore_errors=True)


def idle_tabs(tb, tabs, seconds, repo, prom_url):
    results = []
    for tab in tabs:
        results.append(idle_run(tb, tab, seconds, repo, prom_url))
    return results


def print_idle(results):
    print("| shown | process CPU % | frames/s | draw µs/s | wakeups/s | threads (CPU %) |")
    print("|---|---|---|---|---|---|")
    for r in results:
        threads = ", ".join(f"{c} {v}" for c, v in sorted(r["threads"].items(), key=lambda kv: -kv[1])[:4])
        print(f"| {r['tab']} | {r['cpu_percent']:.2f} | {r['frames_per_s']:.2f} | {r['draw_us_per_s']:.0f} "
              f"| {r['wakeups_per_s']:.2f} | {threads} |")


def check_idle(results, budgets=BUDGETS["idle"]):
    fails = []
    for r in results:
        if r["cpu_percent"] > budgets["cpu_percent_max"] * GATE_MARGIN:
            fails.append(f"idle {r['tab']}: process CPU {r['cpu_percent']:.2f} % > "
                         f"{budgets['cpu_percent_max'] * GATE_MARGIN:.2f} % (budget {budgets['cpu_percent_max']} % + 50 %)")
        if r["frames_per_s"] > budgets["frames_per_s_max"]:
            fails.append(f"idle {r['tab']}: {r['frames_per_s']:.2f} frames/s > cap {budgets['frames_per_s_max']}")
    return fails


def setup_idle():
    """The shared fixtures of an idle run: the fake Prometheus, the git repository the Git and Files tabs read."""
    httpd, url = fake_prometheus()
    repo = Path(tempfile.mkdtemp(prefix="tab-idle-repo-"))
    git_repo(repo)
    return httpd, url, repo


# ---- commands --------------------------------------------------------------------------------------------------------


def cmd_render(args):
    runs = [run_render(args.frames) for _ in range(args.runs)]
    print_render(best_of(runs))


def cmd_idle(args):
    tb = _tui_bench()
    tabs = BUDGETS["idle"]["gate_tabs"] if args.tabs == "gate" else (
        [None] + [t for t in args.tabs.split(",")] if args.tabs != "all" else [None, *BUDGETS["idle"]["tabs"]])
    httpd, url, repo = setup_idle()
    try:
        print_idle(idle_tabs(tb, tabs, args.seconds, repo, url))
    finally:
        httpd.shutdown()
        shutil.rmtree(repo, ignore_errors=True)


def cmd_gate(_args):
    idle = BUDGETS["idle"]
    load = os.getloadavg()[0]
    fails = []
    if too_busy(load, RENDER_MAX_LOAD):
        print(f"SKIPPED: render bench, 1-min load {load:.1f} > {RENDER_MAX_LOAD} (the p99 numbers would be noise)")
        try:
            SKIP_LOG.parent.mkdir(parents=True, exist_ok=True)
            with SKIP_LOG.open("a") as log:
                log.write(f"{time.strftime('%F %T')} render bench skipped at load {load:.1f} in {Path.cwd()}\n")
        except OSError:
            pass
    else:
        best = best_of([run_render(GATE_FRAMES) for _ in range(GATE_RUNS)])
        fails = check_render(best)
        print_render(best)
    load = os.getloadavg()[0]
    if load > IDLE_MAX_LOAD:
        print(f"SKIPPED: idle check, 1-min load {load:.1f} > {IDLE_MAX_LOAD} (the CPU numbers would be noise)")
    else:
        tb = _tui_bench()
        httpd, url, repo = setup_idle()
        try:
            results = idle_tabs(tb, idle["gate_tabs"], idle["gate_seconds"], repo, url)
        finally:
            httpd.shutdown()
            shutil.rmtree(repo, ignore_errors=True)
        print(f"idle at 1-min load {load:.1f}")
        print_idle(results)
        fails += check_idle(results)
    if fails:
        print("\n".join(fails))
        raise SystemExit(1)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("render")
    p.add_argument("--frames", type=int, default=1000)
    p.add_argument("--runs", type=int, default=1)
    p.set_defaults(func=cmd_render)
    p = sub.add_parser("idle")
    p.add_argument("--seconds", type=float, default=30.0)
    p.add_argument("--tabs", default="all", help="all, gate, or a comma list of tab ids")
    p.set_defaults(func=cmd_idle)
    p = sub.add_parser("gate")
    p.set_defaults(func=cmd_gate)
    args = parser.parse_args(argv)
    args.func(args)


if __name__ == "__main__":
    main(sys.argv[1:])
