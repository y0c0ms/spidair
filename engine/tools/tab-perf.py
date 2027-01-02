#!/usr/bin/env python3
"""Side-tab performance: the render bench, the idle check of the real binary, and the gate that runs both.

    python3 tools/tab-perf.py render [--frames 1000] [--runs 1]   frame cost of every side tab and of the app frame
    python3 tools/tab-perf.py idle [--seconds 30] [--tabs all]    CPU, threads and redraws of the idle release binary
    python3 tools/tab-perf.py gate                                what `gate.sh full` runs (see the docstring below)

render runs `cargo test --release -p spidair-tui --lib --features tab-bench tab_render_bench -- --ignored` (the bench is in
crates/spidair-tui/src/panel/side/perf_tests.rs) and reads its TABPERF lines. idle drives the release `spidair` binary in
a pty (tools/tui-bench.py's Tty and SSE server), the models.dev catalogue off
and the layout pref set to show one tab, and reads /proc for the process and its threads. Its frames come from the
SPIDAIR_INPUT_TRACE file (one line per draw and per wait).

gate: the render bench best of 3 runs at 300 frames, every number against tools/budgets.toml [perf]: a run fails when its
best p99 is more than GATE_MARGIN over its budget. Then the idle check on the [perf.idle] gate_tabs for gate_seconds:
process CPU over its budget (with the same margin) or idle frames per second over the cap fails.
Budgets and the measured numbers: tools/budgets.toml [perf] and docs/engine/PERF-BUDGETS.md.
Python 3 stdlib only.
"""

import argparse
import functools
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
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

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


def settled_load(limit, runner=None, load=lambda: os.getloadavg()[0], sleep=time.sleep, wait_s=300):
    """The 1-min load for a timing check. On a GitHub runner the only load is this job's own build a moment ago, so the check waits for
    it to pass (at most `wait_s`); elsewhere other work may last for hours, and the load is taken as it is. (In the merge gate the render
    bench was skipped in nearly every run and the idle check with it: the load of the build was still in the average.)"""
    runner = os.environ.get("GITHUB_ACTIONS") == "true" if runner is None else runner
    waited = 0
    while runner and load() > limit and waited < wait_s:
        sleep(5)
        waited += 5
    return load()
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


def release_binary():
    """The release `spidair` binary: `TAB_PERF_BIN` when set (a measured build kept elsewhere), else the cargo target dir
    (under `eb` that is the SSD dir, not engine/target)."""
    if os.environ.get("TAB_PERF_BIN"):
        return Path(os.environ["TAB_PERF_BIN"])
    if os.environ.get("CARGO_TARGET_DIR"):
        target = Path(os.environ["CARGO_TARGET_DIR"])
    else:
        meta = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=ENGINE,
                              capture_output=True, text=True, check=True)
        target = Path(json.loads(meta.stdout)["target_directory"])
    return target / "release" / "spidair"


def build_release():
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "spidair", "--features", "gemini"], cwd=ENGINE, check=True)


@functools.cache
def measured_binary():
    """The binary a check starts: `TAB_PERF_BIN` as it is, else the release build of this source. Cargo is asked once in each run of this script
    and does nothing when the binary is current: built only when it was missing, every later commit in a worktree was measured on the first
    commit's binary."""
    if not os.environ.get("TAB_PERF_BIN"):
        build_release()
    path = release_binary()
    if not path.exists():
        raise SystemExit(f"no binary to measure at {path}" + (" (TAB_PERF_BIN)" if os.environ.get("TAB_PERF_BIN") else ""))
    return path


def need_trace(trace):
    """The frames and redraws come from the app's trace. An app that wrote none would count as one that draws nothing."""
    if not trace.exists() or trace.stat().st_size == 0:
        raise SystemExit("spidair wrote no trace (SPIDAIR_INPUT_TRACE): its frames and redraws were not measured")


def stop(tty):
    """Ctrl+C first, so that a running subagent is ended too, then the kill."""
    try:
        tty.write(b"\x03")
        tty.run_for(0.2)
        os.kill(tty.pid, 9)
    except OSError:
        pass  # it has ended


def idle_run(tb, tab, seconds, repo):
    """One tab shown (or the rail: `tab` None), idle for `seconds`, in a fresh release binary. Returns the measurements."""
    bin_path = measured_binary()
    agent_dir = Path(tempfile.mkdtemp(prefix="tab-idle-agent-"))
    tty = None
    try:
        env = tb.app_env(str(agent_dir), "http://127.0.0.1:9")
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
        # The first screen has two approved updates after its settle: the Resume list at 1 s (FirstFrame::RECENT_DELAY)
        # and the counted days at 2 s (spidair/src/welcome_recent.rs COUNT_AFTER). They are startup, not idle drawing:
        # let them pass before the idle window opens, as a periodic wakeup every 5 s still reads 0.2 and is caught.
        tty.run_for(2.5)
        need_trace(trace)
        ticks0, threads0 = proc_ticks(tty.pid)
        trace0 = trace.stat().st_size
        t0 = time.monotonic()
        tty.run_for(seconds)
        elapsed = time.monotonic() - t0
        ticks1, threads1 = proc_ticks(tty.pid)
        win = trace_window(trace, trace0)
        threads = {}
        for tid, (comm, ticks) in threads1.items():
            base = threads0.get(tid, (comm, 0))[1]
            threads[comm] = threads.get(comm, 0) + (ticks - base)
        return {
            "tab": tab or "rail",
            "seconds": elapsed,
            "cpu_percent": (ticks1 - ticks0) / CLK_TCK / elapsed * 100,
            "frames_per_s": win["frames"] / elapsed,
            "draw_us_per_s": win["draw_us"] / elapsed,
            "wakeups_per_s": win["waits"] / elapsed,
            "threads": {c: round(t / CLK_TCK / elapsed * 100, 3) for c, t in threads.items() if t > 0},
        }
    finally:
        if tty is not None:
            stop(tty)
        shutil.rmtree(agent_dir, ignore_errors=True)


def idle_tabs(tb, tabs, seconds, repo):
    results = []
    for tab in tabs:
        results.append(idle_run(tb, tab, seconds, repo))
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
    """The shared fixture of an idle run: the git repository the Git and Files tabs read."""
    repo = Path(tempfile.mkdtemp(prefix="tab-idle-repo-"))
    git_repo(repo)
    return repo


# ---- working: a subagent holds its child's stream, with the tab hidden or shown ----------------------------------------

WORK_MARK = "LAZYQUIET-CHILD"  # the task the lead gives its child carries it: the server knows the child's request by it
HOLD_SECONDS = 60.0  # the child's stream sends nothing for this long, so its run stays running
MARKED_MODEL = "claude-haiku-4-5"  # marked `subagent: true` in the bench's models.json, so the spawn is not refused
WORKING_STATES = [None, "git", "agents", "jobs"]  # the rail (no tab), another tab shown, then the two tabs that work


class HoldServer:
    """A local Anthropic Messages endpoint for the working check. The lead's first request (tools offered) gets a call that loads
    the `subagent` tool, which is dormant in a new session, and its second a `use_tool` call of it for one child. The child's request (it carries WORK_MARK, no tool result)
    starts its stream, then sends nothing for `hold` seconds, then finishes. The lead's request after the child's result
    gets a text reply; any other request gets a short text reply. `child_started` is the monotonic time of the child's stream."""

    def __init__(self, hold):
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), _HoldHandler)
        self.httpd.daemon_threads = True
        self.httpd.hold = hold
        self.httpd.bench = _tui_bench()
        self.httpd.lock = threading.Lock()
        self.httpd.lead_steps = 0
        self.httpd.child_started = None
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def child_started(self):
        with self.httpd.lock:
            return self.httpd.child_started

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()


class _HoldHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            self.reply()
        except (BrokenPipeError, ConnectionResetError):
            pass  # the app closed the stream (the measurement ended, or the app was stopped)

    def reply(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0)).decode(errors="replace")
        if not self.path.split("?")[0].endswith("/messages"):
            self.send_error(404)
            return
        tb = self.server.bench
        if WORK_MARK in body and "tool_result" not in body:
            with self.server.lock:
                self.server.child_started = time.monotonic()
            self.begin(tb)
            self.send([text_delta(tb, "working")])
            time.sleep(self.server.hold)
            self.send(text_end(tb))
            self.finish()
            return
        if '"enable_tools"' in body:
            with self.server.lock:
                step, self.server.lead_steps = self.server.lead_steps, self.server.lead_steps + 1
            calls = [("enable_tools", {"bundle": "subagent"}),
                     ("use_tool", {"name": "subagent", "arguments": {"task": f"hold the work {WORK_MARK}", "thinking": "off",
                                                                     "model": f"anthropic/{MARKED_MODEL}"}})]
            if step < len(calls):
                self.headers_only()
                self.send(tool_use(tb, *calls[step]))
                self.finish()
                return
        self.begin(tb)
        self.send([text_delta(tb, "done")])
        self.send(text_end(tb))
        self.finish()

    def headers_only(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

    def begin(self, tb):
        """Headers and the start of a text block."""
        self.headers_only()
        self.send([
            tb._sse("message_start", {"type": "message_start", "message": {
                "id": "msg_hold", "model": MARKED_MODEL, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
            tb._sse("content_block_start", {"type": "content_block_start", "index": 0,
                                            "content_block": {"type": "text", "text": ""}}),
        ])

    def send(self, events):
        """Writes SSE events as chunks (each event is one HTTP chunk; the body ends with `finish`)."""
        for event in events:
            self.wfile.write(f"{len(event):x}\r\n".encode() + event + b"\r\n")
        self.wfile.flush()

    def finish(self):
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()


def text_delta(tb, text):
    return tb._sse("content_block_delta", {"type": "content_block_delta", "index": 0,
                                           "delta": {"type": "text_delta", "text": text}})


def text_end(tb):
    return [
        tb._sse("content_block_stop", {"type": "content_block_stop", "index": 0}),
        tb._sse("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                                  "usage": {"output_tokens": 1}}),
        tb._sse("message_stop", {"type": "message_stop"}),
    ]


def tool_use(tb, name, tool_input):
    return [
        tb._sse("message_start", {"type": "message_start", "message": {
            "id": "msg_tool", "model": MARKED_MODEL, "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        tb._sse("content_block_start", {"type": "content_block_start", "index": 0, "content_block": {
            "type": "tool_use", "id": f"toolu_{name}", "name": name, "input": {}}}),
        tb._sse("content_block_delta", {"type": "content_block_delta", "index": 0, "delta": {
            "type": "input_json_delta", "partial_json": json.dumps(tool_input)}}),
        tb._sse("content_block_stop", {"type": "content_block_stop", "index": 0}),
        tb._sse("message_delta", {"type": "message_delta", "delta": {"stop_reason": "tool_use"},
                                  "usage": {"output_tokens": 1}}),
        tb._sse("message_stop", {"type": "message_stop"}),
    ]


def redraw_sources(path, start):
    """Counts of the redraw sources named in the trace lines after `start` (`redraw agents,running` names two)."""
    counts = Counter()
    with open(path, "rb") as f:
        f.seek(start)
        for line in f.read().decode(errors="replace").splitlines():
            parts = line.split()
            if len(parts) >= 3 and parts[1] == "redraw":
                counts.update(parts[2].split(","))
    return counts


def working_run(tb, tab, seconds, repo):
    """One tab shown (or the rail: `tab` None) while a subagent's child holds its stream for HOLD_SECONDS. Measures the
    window after the child's stream started: CPU, wakeups, and the redraws with their sources."""
    bin_path = measured_binary()
    server = HoldServer(HOLD_SECONDS)
    agent_dir = Path(tempfile.mkdtemp(prefix="tab-working-agent-"))
    tty = None
    try:
        env = tb.app_env(str(agent_dir), server.url)
        models = {"providers": {"anthropic": {"baseUrl": server.url,
                                              "models": [{"id": MARKED_MODEL, "subagent": True}]}}}
        (agent_dir / "models.json").write_text(json.dumps(models))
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
        need_trace(trace)
        tty.write(b"delegate the work\r")
        until = time.monotonic() + 60
        while server.child_started() is None:
            if time.monotonic() > until or not tty.alive():
                raise SystemExit(f"the child never started (tab {tab}); the trace is at {trace}")
            tty.run_for(0.2)
        tty.run_for(2.0)  # the spawn's own frames are not the window
        ticks0, _ = proc_ticks(tty.pid)
        trace0 = trace.stat().st_size
        t0 = time.monotonic()
        tty.run_for(seconds)
        elapsed = time.monotonic() - t0
        ticks1, _ = proc_ticks(tty.pid)
        win = trace_window(trace, trace0)
        sources = redraw_sources(trace, trace0)
        return {
            "tab": tab or "rail",
            "seconds": elapsed,
            "cpu_percent": (ticks1 - ticks0) / CLK_TCK / elapsed * 100,
            "wakeups_per_s": win["waits"] / elapsed,
            "redraws_per_s": sum(sources.values()) / elapsed,
            "sources_per_s": {name: n / elapsed for name, n in sources.items()},
        }
    finally:
        if tty is not None:
            stop(tty)
        server.close()
        shutil.rmtree(agent_dir, ignore_errors=True)


def print_working(results):
    print("| shown | process CPU % | wakeups/s | redraws/s | redraw sources (per s) |")
    print("|---|---|---|---|---|")
    for r in results:
        sources = ", ".join(f"{n} {v:.2f}" for n, v in sorted(r["sources_per_s"].items(), key=lambda kv: -kv[1]))
        print(f"| {r['tab']} | {r['cpu_percent']:.2f} | {r['wakeups_per_s']:.2f} | {r['redraws_per_s']:.2f} | {sources} |")


# ---- lazy: the rule of docs/engine/design/lazy-quiet.md, measured ----------------------------------------------------

LAZY = tomllib.loads((ENGINE / "tools" / "budgets.toml").read_text())["lazy"]
HIDDEN_SIDE = ("agents", "jobs", "views")  # the redraw sources of the side views the hidden check counts


def ctx_switches(pid):
    """Voluntary + involuntary context switches summed over the process's threads (what the audit's wakeups count)."""
    total = 0
    for tid in os.listdir(f"/proc/{pid}/task"):
        try:
            text = Path(f"/proc/{pid}/task/{tid}/status").read_text()
        except OSError:
            continue  # a thread that ended meanwhile
        for key in ("voluntary_ctxt_switches", "nonvoluntary_ctxt_switches"):
            match = re.search(rf"^{key}:\s+(\d+)", text, re.M)
            total += int(match.group(1)) if match else 0
    return total


def rss_mib(pid):
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        if line.startswith("VmRSS:"):
            return int(line.split()[1]) / 1024
    return 0.0


def idle_lazy(tb, seconds, repo):
    """The rail with no tab, idle for `seconds`: wakeups (context switches) and redraws per second, and the RSS at the end."""
    bin_path = measured_binary()
    agent_dir = Path(tempfile.mkdtemp(prefix="lazy-idle-agent-"))
    tty = None
    try:
        env = tb.app_env(str(agent_dir), "http://127.0.0.1:9")
        trace = agent_dir / "input.trace"
        env.update({"SPIDAIR_MODELS_DEV_URL": "off", "SPIDAIR_INPUT_TRACE": str(trace)})
        cmd = f"cd {shlex.quote(str(repo))} && exec {shlex.quote(str(bin_path))} --no-session"
        tty = tb.Tty(["/bin/sh", "-c", cmd], 120, 50, env)
        tty.settle(limit=30.0)
        if not tty.alive():
            raise SystemExit("spidair exited at start (lazy idle)")
        need_trace(trace)
        cs0, trace0 = ctx_switches(tty.pid), trace.stat().st_size
        t0 = time.monotonic()
        tty.run_for(seconds)
        elapsed = time.monotonic() - t0
        cs1 = ctx_switches(tty.pid)
        redraws = sum(redraw_sources(trace, trace0).values())
        result = {"seconds": elapsed, "wakeups_per_s": (cs1 - cs0) / elapsed, "redraws_per_s": redraws / elapsed,
                  "rss_mib": rss_mib(tty.pid)}
        return result
    finally:
        if tty is not None:
            stop(tty)
        shutil.rmtree(agent_dir, ignore_errors=True)


def check_lazy_idle(result, budgets=LAZY):
    fails = []
    if result["wakeups_per_s"] > budgets["idle_wakeups_per_s_max"]:
        fails.append(f"idle rail: {result['wakeups_per_s']:.2f} wakeups/s > {budgets['idle_wakeups_per_s_max']}")
    if result["redraws_per_s"] > budgets["idle_redraws_per_s_max"]:
        fails.append(f"idle rail: {result['redraws_per_s']:.2f} redraws/s > {budgets['idle_redraws_per_s_max']}")
    return fails


def check_lazy_rss(result, budgets=LAZY):
    if result["rss_mib"] > budgets["rss_mib_max"]:
        return [f"idle rail: RSS {result['rss_mib']:.1f} MiB > {budgets['rss_mib_max']} MiB"]
    return []


def check_lazy_working(results, budgets=LAZY):
    """The hidden states (no tab, or another tab shown) must redraw nothing for the Agents or Jobs views."""
    fails = []
    for r in results:
        if r["tab"] in ("agents", "jobs"):
            continue  # shown: the view's own animation is what the user sees
        side = sum(r["sources_per_s"].get(name, 0.0) for name in HIDDEN_SIDE)
        if side > budgets["hidden_side_redraws_per_s_max"]:
            fails.append(f"hidden {r['tab']} while a subagent works: {side:.2f} redraws/s from "
                         f"{', '.join(HIDDEN_SIDE)} > {budgets['hidden_side_redraws_per_s_max']}")
    return fails


def cmd_lazy(args):
    tb = _tui_bench()
    load = os.getloadavg()[0]
    if load > IDLE_MAX_LOAD:
        print(f"SKIPPED: lazy checks, 1-min load {load:.1f} > {IDLE_MAX_LOAD} (the wakeup and redraw counts would be noise)")
        return
    seconds = LAZY["fast_seconds"] if args.fast else LAZY["nightly_seconds"]
    repo = setup_idle()
    fails = []
    try:
        idle = idle_lazy(tb, seconds, repo)
        print(f"idle rail, {seconds:.0f} s: {idle['wakeups_per_s']:.2f} wakeups/s, {idle['redraws_per_s']:.2f} redraws/s, "
              f"RSS {idle['rss_mib']:.1f} MiB")
        fails += check_lazy_idle(idle)
        if not args.fast:
            fails += check_lazy_rss(idle)
            working = [working_run(tb, tab, LAZY["working_seconds"], repo) for tab in (None, "git", "agents", "jobs")]
            print_working(working)
            fails += check_lazy_working(working)
    finally:
        shutil.rmtree(repo, ignore_errors=True)
    if fails:
        print("\n".join(fails))
        raise SystemExit(1)


# ---- commands --------------------------------------------------------------------------------------------------------


def cmd_render(args):
    runs = [run_render(args.frames) for _ in range(args.runs)]
    print_render(best_of(runs))


def cmd_idle(args):
    tb = _tui_bench()
    tabs = BUDGETS["idle"]["gate_tabs"] if args.tabs == "gate" else (
        [None] + [t for t in args.tabs.split(",")] if args.tabs != "all" else [None, *BUDGETS["idle"]["tabs"]])
    repo = setup_idle()
    try:
        print_idle(idle_tabs(tb, tabs, args.seconds, repo))
    finally:
        shutil.rmtree(repo, ignore_errors=True)


def cmd_working(args):
    tb = _tui_bench()
    repo = setup_idle()
    try:
        tabs = WORKING_STATES if args.tabs == "all" else [None if t == "rail" else t for t in args.tabs.split(",")]
        print_working([working_run(tb, tab, args.seconds, repo) for tab in tabs])
    finally:
        shutil.rmtree(repo, ignore_errors=True)


def cmd_gate(args):
    """The render bench and the idle check, or the one named by --only (ci.yml runs them in two jobs, at the same time)."""
    fails = []
    if args.only != "idle":
        fails += gate_render()
    if args.only != "render":
        fails += gate_idle()
    if fails:
        print("\n".join(fails))
        raise SystemExit(1)


def gate_render():
    load = settled_load(RENDER_MAX_LOAD)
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
    return fails


def gate_idle():
    idle = BUDGETS["idle"]
    fails = []
    if os.environ.get("GITHUB_ACTIONS") == "true":  # built before the wait, or its build is the load
        measured_binary()
    load = settled_load(IDLE_MAX_LOAD)
    if load > IDLE_MAX_LOAD:
        print(f"SKIPPED: idle check, 1-min load {load:.1f} > {IDLE_MAX_LOAD} (the CPU numbers would be noise)")
    else:
        tb = _tui_bench()
        repo = setup_idle()
        try:
            results = idle_tabs(tb, idle["gate_tabs"], idle["gate_seconds"], repo)
        finally:
            shutil.rmtree(repo, ignore_errors=True)
        print(f"idle at 1-min load {load:.1f}")
        print_idle(results)
        fails += check_idle(results)
    return fails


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
    p = sub.add_parser("working")
    p.add_argument("--seconds", type=float, default=30.0, help="the window, after the child's stream started")
    p.add_argument("--tabs", default="all", help="all, or a comma list of tab ids (rail = no tab)")
    p.set_defaults(func=cmd_working)
    p = sub.add_parser("lazy")
    p.add_argument("--fast", action="store_true", help="the fast gate: the idle rail for fast_seconds only")
    p.set_defaults(func=cmd_lazy)
    p = sub.add_parser("gate")
    p.add_argument("--only", choices=["render", "idle"], help="one of the two checks (default: both)")
    p.set_defaults(func=cmd_gate)
    args = parser.parse_args(argv)
    args.func(args)


if __name__ == "__main__":
    main(sys.argv[1:])
