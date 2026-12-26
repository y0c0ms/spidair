#!/usr/bin/env python3
"""Measures the spidair-tui demo (or any full-screen TUI) inside a pty: keystroke-to-echo latency, frame rate and
CPU, flicker (synchronized updates, full clears, bytes per frame), resize safety and terminal restore.

    eb cargo build --release -p spidair-tui --example demo
    python3 tools/tui-bench.py [--bin <path to the demo binary>] [--only echo,anim,resize] [--samples 300]

Boot timing (--only boot, with --app): spawn to the first UI frame, the gaps between output chunks until then, and
blank frames before it, with the boot animation on (SPIDAIR_BOOT unset) and off (SPIDAIR_BOOT=0). --strict exits 1
when a gap during boot is over 16.6 ms, when a run did not reach the UI, and when boot was not measured at all.

A row that does not measure what its name says (no sample, a reply that did not stream, a dialog over the editor) is
listed under "Not measured" at the end, and the exit code is 1.

Without --bin the demo is looked up in the cargo target directory (cargo metadata: honours CARGO_TARGET_DIR, so the
slot dirs of eb work too).

A real spidair binary, with no demo flags (idle, streaming, editor buffer; resize is demo-only):

    eb cargo build -p spidair
    python3 tools/tui-bench.py --app target/debug/spidair [--only echo,anim] -- [extra spidair args]

With --app the bench starts a local Anthropic-compatible SSE server and points spidair at it: a temporary agent dir
($SPIDAIR_AGENT_DIR) whose models.json sets the anthropic baseUrl, a dummy ANTHROPIC_API_KEY, and --no-session.
So a prompt the bench sends gets a long markdown reply, streamed in small deltas.

Python 3 stdlib only. Results go to stdout as markdown tables; see docs/engine/tui-perf.md.
"""

import argparse
import bisect
import fcntl
import json
import os
import pty
import random
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import unicodedata
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SYNC_BEGIN = b"\x1b[?2026h"
SYNC_END = b"\x1b[?2026l"
CLEARS = (b"\x1b[2J", b"\x1b[H\x1b[J")
# Echo probes: letters no demo output contains, so their bytes in the output can only be the echo.
PROBES = [chr(c) for c in range(0x3B1, 0x3CA)] + [chr(c) for c in range(0x430, 0x450)]
# Answers to terminal queries: crossterm's keyboard-enhancement probe gets "supported" (so the pop on exit is
# tested too), the primary device attributes a VT220, a cursor position query the top left corner.
ANSWERS = {b"\x1b[?u": b"\x1b[?0u", b"\x1b[c": b"\x1b[?62c", b"\x1b[6n": b"\x1b[1;1R"}
# Boot case: the model the bench's settings.json selects (the footer shows it), and one 60 Hz frame.
MODEL = "claude-haiku-4-5"
BOOT_SIZES = [(100, 30), (60, 20)]
BOOT_RUNS = 5
BOOT_LIMIT = 10.0  # seconds from spawn to the first UI frame before a run counts as not reached
BOOT_GAP_BUDGET = 0.0166
# The prompt of the streaming cases. Short on purpose: a paste of 25 lines or more opens the paste-file dialog, and the
# Enter after such a paste picks its first option (attach), so nothing is sent and no reply streams (0 frames, 2026-12-14).
# The bench's server replies the same way whatever the prompt says.
STREAM_PROMPT = "Stream a long markdown reply."
# The streamed reply: a delta every STREAM_DELAY seconds, so a reply of N seconds is N / STREAM_DELAY deltas.
STREAM_DELAY = 0.01
REPLY_SEED = 7
SYLLABLES = ["ka", "lo", "mi", "ter", "su", "ren", "pa", "dio", "vex", "ul", "gar", "tesh", "no", "qui", "bra", "zen"]


class Tty:
    """A child process on a pty of `cols` x `rows`; collects all output with arrival times."""

    def __init__(self, argv, cols, rows, env=None):
        pid, fd = pty.fork()
        if pid == 0:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
            env = {**os.environ, "TERM": "xterm-256color", **(env or {})}
            try:
                os.execvpe(argv[0], argv, env)
            except OSError as error:
                print(f"{argv[0]}: {error}", flush=True)
            finally:
                os._exit(127)  # this is still a copy of the bench: its cleanup is the parent's to run
        self.pid, self.fd = pid, fd
        self.out = bytearray()
        self.chunks = []  # (arrival time, end offset in out) of every read
        self.answered = dict.fromkeys(ANSWERS, 0)
        self.status = None

    def pump(self, timeout):
        """Reads what arrives within `timeout` (one read); answers terminal queries. True when bytes came."""
        ready, _, _ = select.select([self.fd], [], [], max(timeout, 0))
        if not ready:
            return False
        try:
            data = os.read(self.fd, 1 << 16)
        except OSError:
            data = b""
        if not data:
            self.reap(block=True)
            return False
        self.out += data
        self.chunks.append((time.monotonic(), len(self.out)))
        for query, answer in ANSWERS.items():
            while (at := self.out.find(query, self.answered[query])) >= 0:
                self.answered[query] = at + len(query)
                os.write(self.fd, answer)
        return True

    def run_for(self, seconds):
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0 and self.alive():
            self.pump(left)

    def settle(self, quiet=0.4, limit=15.0):
        """Waits until nothing arrived for `quiet` seconds (startup, a script finishing)."""
        end = time.monotonic() + limit
        while time.monotonic() < end and self.alive():
            if not self.pump(quiet):
                return

    def write(self, data):
        os.write(self.fd, data)

    def paste(self, text):
        data = b"\x1b[200~" + text.encode() + b"\x1b[201~"
        for i in range(0, len(data), 4096):  # the pty input queue is small; keep draining output meanwhile
            self.write(data[i : i + 4096])
            self.pump(0.005)

    def resize(self, cols, rows):
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        os.kill(self.pid, signal.SIGWINCH)

    def sched(self):
        """(CPU time, run-queue wait) in seconds, summed over all threads (/proc/<pid>/task/*/schedstat, ns)."""
        cpu = wait = 0
        for task in os.listdir(f"/proc/{self.pid}/task"):
            try:
                with open(f"/proc/{self.pid}/task/{task}/schedstat") as f:
                    run, delay, _ = f.read().split()
            except OSError:
                continue
            cpu, wait = cpu + int(run), wait + int(delay)
        return cpu / 1e9, wait / 1e9

    def reap(self, block=False):
        if self.status is None:
            pid, status = os.waitpid(self.pid, 0 if block else os.WNOHANG)
            if pid:
                self.status = status
        return self.status

    def alive(self):
        return self.reap() is None

    def close(self):
        if self.alive():
            os.kill(self.pid, signal.SIGKILL)
            self.reap(block=True)
        os.close(self.fd)


def frames(out, start=0, end=None):
    """(begin, end) offsets of the synchronized-update frames in out[start:end]."""
    end = len(out) if end is None else end
    spans, at = [], start
    while (b := out.find(SYNC_BEGIN, at, end)) >= 0:
        e = out.find(SYNC_END, b, end)
        if e < 0:
            break
        spans.append((b, e + len(SYNC_END)))
        at = e + len(SYNC_END)
    return spans


def pct(values, p):
    v = sorted(values)
    return v[min(len(v) - 1, int(round(p / 100 * (len(v) - 1))))] if v else float("nan")


def stats_ms(values):
    return "p50 {:.2f} / p95 {:.2f} / p99 {:.2f} / max {:.2f} ms".format(
        *(x * 1000 for x in (pct(values, 50), pct(values, 95), pct(values, 99), max(values, default=float("nan"))))
    )


def echo_latency(tty, samples):
    """Types one probe letter at a time; time from write() to the end of the frame that shows it."""
    lat, missed = [], 0
    first_byte, (cpu0, wait0) = len(tty.out), tty.sched()
    for i in range(samples):
        probe = PROBES[i % len(PROBES)].encode()
        start = len(tty.out)
        t0 = time.monotonic()
        tty.write(probe)
        seen = None
        while time.monotonic() - t0 < 1.0 and tty.alive():
            if not tty.pump(1.0 - (time.monotonic() - t0)):
                continue
            if seen is None or seen < 0:
                seen = tty.out.find(probe, start)
            if seen >= 0 and tty.out.find(SYNC_END, seen) >= 0:
                lat.append(time.monotonic() - t0)
                break
        else:
            missed += 1
        tty.run_for(random.uniform(0.02, 0.05))
    cpu, wait = (b - a for a, b in zip((cpu0, wait0), tty.sched()))
    return lat, missed, first_byte, cpu / samples, wait / samples


def frame_intervals(tty, spans):
    """Seconds between the arrival of consecutive synchronized frames: the read that completed each frame."""
    ends = [end for _, end in tty.chunks]
    arrived = [tty.chunks[bisect.bisect_left(ends, e)][0] for _, e in spans]
    return [b - a for a, b in zip(arrived, arrived[1:])]


def frame_report(tty, start, seconds=None):
    """Frames, bytes per frame, the interval between frames, and flicker findings in tty.out[start:]."""
    spans = frames(tty.out, start)
    sizes = [e - b for b, e in spans]
    clears = sum(1 for b, e in spans if any(c in tty.out[b:e] for c in CLEARS))
    inside = sum(sizes)
    outside = len(tty.out) - start - inside
    gaps = frame_intervals(tty, spans)
    r = {
        "frames": len(spans),
        "bytes_p50": pct(sizes, 50),
        "bytes_max": max(sizes, default=0),
        "gap_p50": pct(gaps, 50),
        "gap_p95": pct(gaps, 95),
        "gap_max": max(gaps, default=float("nan")),
        "clears": clears,
        "unsynced_bytes": outside,
    }
    if seconds:
        r["fps"] = len(spans) / seconds
    return r


def cpu_window(tty, seconds):
    """Runs `seconds`; returns (CPU % of one core, fps, frame report)."""
    start, (c0, _), t0 = len(tty.out), tty.sched(), time.monotonic()
    tty.run_for(seconds)
    wall, cpu = time.monotonic() - t0, tty.sched()[0] - c0
    return 100 * cpu / wall, frame_report(tty, start, wall)


def markdown_reply(chars):
    """Markdown of about `chars` characters, ASCII only, that does not repeat itself. The app's loop guard
    (engine/crates/ext/loop-guard, a text loop: a 50-character chunk seen ten times, or a sentence four times in forty)
    aborts a reply that repeats, so every paragraph is drawn fresh from a seeded vocabulary and carries its own numbers.
    Code blocks and table rows are not watched by the guard; the code here is only for the renderer."""
    rng = random.Random(REPLY_SEED)
    words = ["".join(rng.choice(SYLLABLES) for _ in range(rng.randint(1, 3))) for _ in range(400)]

    def sentence():
        return " ".join(rng.choice(words) for _ in range(rng.randint(8, 16))).capitalize() + "."

    parts, n, k = [], 0, 0
    while n < chars:
        part = (
            f"## Section {k}: {sentence()}\n\n"
            f"{sentence()} {sentence()} {sentence()}\n\n"
            f"- {sentence()}\n- {sentence()} `{rng.choice(words)}-{k}`\n- {sentence()}\n\n"
            f"```rust\nfn step_{k}(x: u32) -> u32 {{\n    x * {rng.randint(2, 99)} + {k}\n}}\n```\n\n"
        )
        parts.append(part)
        n += len(part)
        k += 1
    return "".join(parts)


class SseServer:
    """A local Anthropic Messages endpoint: every POST to .../messages streams the same markdown reply in small
    text deltas, `delay` seconds apart. Other paths get 404. counts() tells how the streams ended: a stream that was
    `cut` was closed by the app before the reply's last event, which is what a streaming row must not see."""

    CHUNK = 32

    def __init__(self, reply, delay):
        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), _SseHandler)
        self.httpd.daemon_threads = True
        self.httpd.reply, self.httpd.delay = reply, delay
        self.httpd.lock = threading.Lock()
        self.httpd.counts = {"posts": 0, "finished": 0, "cut": 0}
        self.url = f"http://127.0.0.1:{self.httpd.server_address[1]}"
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()

    def counts(self):
        with self.httpd.lock:
            return dict(self.httpd.counts)

    def close(self):
        self.httpd.shutdown()
        self.httpd.server_close()


def _sse(name, data):
    return f"event: {name}\ndata: {json.dumps(data)}\n\n".encode()


class _SseHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def count(self, name):
        with self.server.lock:
            self.server.counts[name] += 1

    def do_POST(self):
        self.rfile.read(int(self.headers.get("Content-Length") or 0))
        if not self.path.split("?")[0].endswith("/messages"):
            self.send_error(404)
            return
        self.count("posts")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        text = self.server.reply
        events = [
            _sse("message_start", {"type": "message_start", "message": {
                "id": "msg_bench", "model": "bench", "usage": {"input_tokens": 1, "output_tokens": 0}}}),
            _sse("content_block_start", {"type": "content_block_start", "index": 0,
                                        "content_block": {"type": "text", "text": ""}}),
        ]
        events += [
            _sse("content_block_delta", {"type": "content_block_delta", "index": 0,
                                        "delta": {"type": "text_delta", "text": text[i : i + SseServer.CHUNK]}})
            for i in range(0, len(text), SseServer.CHUNK)
        ]
        events += [
            _sse("content_block_stop", {"type": "content_block_stop", "index": 0}),
            _sse("message_delta", {"type": "message_delta", "delta": {"stop_reason": "end_turn"},
                                  "usage": {"output_tokens": len(text) // 4}}),
            _sse("message_stop", {"type": "message_stop"}),
        ]
        try:
            for n, event in enumerate(events):
                if n > 1:
                    time.sleep(self.server.delay)
                self.wfile.write(f"{len(event):x}\r\n".encode() + event + b"\r\n")
                self.wfile.flush()
            self.wfile.write(b"0\r\n\r\n")
        except (BrokenPipeError, ConnectionResetError):
            self.count("cut")  # the app closed the stream before the reply ended
            return
        self.count("finished")


def app_env(agent_dir, url):
    """Environment that points a real spidair at the bench's SSE server and keeps it off the user's agent dir."""
    with open(os.path.join(agent_dir, "models.json"), "w") as f:
        json.dump({"providers": {"anthropic": {"baseUrl": url}}}, f)
    with open(os.path.join(agent_dir, "settings.json"), "w") as f:
        # paste-file off: its dialog opens over a paste of 25 lines, and the editor row then typed into the dialog's filter.
        json.dump({"defaultProvider": "anthropic", "defaultModel": MODEL, "paste-file": {"enabled": False}}, f)
    # Empty counts as unset for spidair; a dummy key is enough, the bench server ignores it.
    return {
        "SPIDAIR_AGENT_DIR": agent_dir,
        "ANTHROPIC_API_KEY": "bench-dummy-key",
        "ANTHROPIC_OAUTH_TOKEN": "",
    }


def stream_problem(counts):
    """Why the server's counts at the end of a window do not show a reply streaming through all of it; None when they do."""
    if not counts["posts"]:
        return "no request was sent, so nothing streamed"
    if counts["cut"]:
        return "the app cut the stream short: the numbers cover a reply that ended early"
    if counts["finished"]:
        return "the reply ended before the window did"
    return None


def ended_at_start(tty):
    return f"the app ended at its start: {bytes(tty.out[-300:]).decode(errors='replace').strip()}"


PROBLEMS = []  # what was not measured (listed at the end; the exit code is then 1)
SPIDAIR_NICE = set()  # nice values seen on the spidair children (printed once at the end of the run)


def start(args, extra, cols=None, rows=None):
    if args.app:
        argv, env = [args.app, "--no-session", *args.app_args], args.app_env
    else:
        argv, env = [args.bin, *extra], None
    tty = Tty(argv, cols or args.cols, rows or args.rows, env)
    tty.settle()
    if tty.alive():
        SPIDAIR_NICE.add(os.getpriority(os.PRIO_PROCESS, tty.pid))
    return tty


def bench_echo(args):
    print("\n## Keystroke to echo (write() to end of the frame showing the letter)\n")
    print("| case | samples | latency | missed | CPU / key | run-queue wait / key | frames | bytes/frame p50 / max "
          "| full clears |")
    print("|---|---|---|---|---|---|---|---|---|")
    cases = [  # (name, demo flags, setup, also with --app)
        ("idle", ["--no-script"], None, True),
        ("working indicator animating", ["--no-script", "--hold"], None, False),
        ("streaming a long markdown reply", ["--no-script"], "stream", True),
        ("5,000-block transcript", ["--no-script", "--fill", "5000"], None, False),
        ("200-line editor buffer", ["--no-script"], "editor", True),
    ]
    for name, extra, setup, in_app in cases:
        # A stream needs the app's model: the demo has none, so its streaming row is not run.
        if args.match not in name or (args.app and not in_app) or (setup == "stream" and not args.app):
            continue
        tty = start(args, extra)
        if not tty.alive():
            print(f"| {name} | 0 | the app ended at its start | | | | | | |")
            PROBLEMS.append(f"echo, {name}: no sample, {ended_at_start(tty)}")
            tty.close()
            continue
        before = args.server.counts() if args.app else None
        if setup == "stream":
            tty.paste(STREAM_PROMPT)
            tty.write(b"\r")
            tty.run_for(1.0)
        elif setup == "editor":
            tty.paste("\n".join(f"line {i}: some text in the editor buffer" for i in range(200)))
            tty.settle()
        lat, missed, at, cpu, wait = echo_latency(tty, args.samples)
        f = frame_report(tty, at)
        if not lat:
            PROBLEMS.append(f"echo, {name}: no sample, no key was shown")
        if setup == "editor" and b"Attach as a file?" in tty.out:
            PROBLEMS.append(f"echo, {name}: a dialog took the paste, so the keys were not typed into the editor")
        if setup == "stream":
            counts = args.server.counts()  # before tty.close(): the bench's own close is not an app cut
            if why := stream_problem({k: counts[k] - before[k] for k in counts}):
                PROBLEMS.append(f"echo, {name}: {why}")
        print(
            f"| {name} | {len(lat)} | {stats_ms(lat)} | {missed} | {cpu * 1000:.3f} ms | {wait * 1000:.3f} ms | "
            f"{f['frames']} | "
            f"{f['bytes_p50']} / {f['bytes_max']} | {f['clears']} |"
        )
        tty.close()


def bench_anim(args):
    print("\n## Animation, CPU and flicker\n")
    print("| case | seconds | CPU % (one core) | frames/s | frame interval p50 / p95 / max | bytes/frame p50 / max "
          "| full clears | unsynced bytes |")
    print("|---|---|---|---|---|---|---|---|")
    rows = []
    tty = start(args, ["--no-script"])
    if not tty.alive():
        PROBLEMS.append(f"anim: {ended_at_start(tty)}")
        tty.close()
        return
    rows.append(("idle", args.seconds / 2, *cpu_window(tty, args.seconds / 2)))
    tty.close()
    if not args.app:
        tty = start(args, ["--no-script", "--hold"])
        rows.append(("working indicator (--hold)", args.seconds, *cpu_window(tty, args.seconds)))
        tty.close()
    if args.app:  # the stream is the app's reply (see STREAM_PROMPT)
        tty = start(args, ["--no-script"])
        before = args.server.counts()
        tty.paste(STREAM_PROMPT)
        tty.write(b"\r")
        tty.run_for(0.5)
        cpu, streaming = cpu_window(tty, args.seconds)
        counts = args.server.counts()  # before tty.close(): the bench's own close is not an app cut
        counts = {k: counts[k] - before[k] for k in counts}
        rows.append(("streaming a long markdown reply", args.seconds, cpu, streaming))
        tty.close()
    if not args.app:
        tty = start(args, ["--no-script", "--fill", "5000", "--hold"])
        rows.append(("indicator over 5,000 blocks", args.seconds / 2, *cpu_window(tty, args.seconds / 2)))
        tty.close()
    for name, secs, cpu, f in rows:
        print(
            f"| {name} | {secs:.0f} | {cpu:.2f} | {f['fps']:.1f} | {f['gap_p50'] * 1000:.1f} / {f['gap_p95'] * 1000:.1f} "
            f"/ {f['gap_max'] * 1000:.1f} | {f['bytes_p50']} / {f['bytes_max']} | {f['clears']} | {f['unsynced_bytes']} |"
        )
    if args.app:
        why = stream_problem(counts)
        if why:
            PROBLEMS.append(f"anim, streaming: {why}")
        verdict = why or "the reply streamed through the whole window"
        print(
            f"\n- streaming frame time: p50 {streaming['gap_p50'] * 1000:.1f} ms, p95 {streaming['gap_p95'] * 1000:.1f} ms "
            f"over {streaming['frames']} frames in {args.seconds:.0f} s; {counts['posts']} request(s), "
            f"{counts['cut']} cut by the app: {verdict}"
        )


class Screen:
    """Just enough of a terminal to replay the app's output: CUP, SGR (ignored), erase, printable text."""

    CSI = re.compile(rb"\x1b\[([0-9;?<>=]*)([ -/]*)([@-~])")

    def __init__(self, cols, rows):
        self.cols, self.rows = cols, rows
        self.clear()

    def clear(self):
        self.cells = [[" "] * self.cols for _ in range(self.rows)]
        self.x = self.y = 0

    def feed(self, data):
        i, text = 0, bytearray()
        while i < len(data):
            if data[i] == 0x1B:
                self.put(text.decode(errors="replace"))
                text.clear()
                m = self.CSI.match(data, i)
                if not m:
                    i += 2
                    continue
                params, final = m.group(1).decode(), m.group(3)
                if final == b"H":
                    nums = [int(p or 1) for p in params.split(";")] if params else [1, 1]
                    self.y, self.x = nums[0] - 1, (nums[1] if len(nums) > 1 else 1) - 1
                elif final == b"J" and params == "2":
                    self.clear()
                i = m.end()
            else:
                text.append(data[i])
                i += 1
        self.put(text.decode(errors="replace"))

    def put(self, text):
        for ch in text:
            if ch < " ":
                continue
            if 0 <= self.y < self.rows and 0 <= self.x < self.cols:
                self.cells[self.y][self.x] = ch
            self.x += 2 if unicodedata.east_asian_width(ch) in "WF" else 1

    def lines(self):
        return ["".join(r) for r in self.cells]


def boot_run(args, cols, rows, env):
    """One spidair start in a pty. The first UI frame is the first synchronized frame whose replayed screen shows the
    editor rule ("────") and the footer's model id: the same two things pty_commands_e2e.rs waits for. Returns the first byte
    (s), the first UI frame (s, None when not reached), the gaps between chunks up to it (s), and the blank frames
    before it (None when the stream had no synchronized frame)."""
    saved = os.environ.pop("SPIDAIR_BOOT", None)  # the child copies the environment at fork
    try:
        t0 = time.monotonic()
        tty = Tty([args.app, "--no-session", *args.app_args], cols, rows, {**args.app_env, **(env or {})})
    finally:
        if saved is not None:
            os.environ["SPIDAIR_BOOT"] = saved
    screen = Screen(cols, rows)
    fed = blank = seen = 0
    ui_at = None
    deadline = t0 + BOOT_LIMIT
    while time.monotonic() < deadline and tty.alive() and ui_at is None:
        tty.pump(0.01)
        for b, e in frames(tty.out, fed):
            screen.feed(bytes(tty.out[fed:e]))
            fed, seen = e, seen + 1
            lines = screen.lines()
            if any("────" in line for line in lines) and any(MODEL in line for line in lines):
                ui_at = next(t for t, end in tty.chunks if end >= e)
                break
            blank += all(c == " " for line in lines for c in line)
    times = [t for t, _ in tty.chunks if ui_at is None or t <= ui_at]
    tty.close()
    first = tty.chunks[0][0] - t0 if tty.chunks else None
    gaps = [b - a for a, b in zip(times, times[1:])]
    return {
        "first_byte": first,
        "ui": None if ui_at is None else ui_at - t0,
        "gaps": gaps,
        "blank": blank if seen else None,
    }


def bench_boot(args):
    print("\n## Boot: spawn to the first UI frame (SPIDAIR_BOOT unset, then 0)\n")
    if not args.app:
        print("- skipped without --app: this check needs a real spidair (the boot animation)")
        if args.strict:
            PROBLEMS.append("boot: skipped without --app")
        return 0.0
    print("| boot | size | runs | first byte p50 | first UI frame p50 / max | gaps during boot p50 / p95 / max "
          "| max gap over 16.6 ms | blank frames before UI p50 / max |")
    print("|---|---|---|---|---|---|---|---|")
    worst = 0.0
    for name, env in (("animation on", None), ("off (SPIDAIR_BOOT=0)", {"SPIDAIR_BOOT": "0"})):
        for cols, rows in BOOT_SIZES:
            runs = [boot_run(args, cols, rows, env) for _ in range(BOOT_RUNS)]
            ui = [r["ui"] for r in runs if r["ui"] is not None]
            first = [r["first_byte"] for r in runs if r["first_byte"] is not None]
            gaps = [g for r in runs for g in r["gaps"]]
            blanks = [r["blank"] for r in runs if r["blank"] is not None]
            worst = max(worst, max(gaps, default=0.0))
            if args.strict and len(ui) < len(runs):
                PROBLEMS.append(f"boot, {name}, {cols}x{rows}: {len(runs) - len(ui)} of {len(runs)} runs did not reach the UI")
            ms = {p: pct(gaps, p) * 1000 for p in (50, 95)}
            print(
                f"| {name} | {cols}x{rows} | {len(ui)}/{len(runs)} reached | "
                f"{pct(first, 50) * 1000:.1f} ms | "
                f"{pct(ui, 50) * 1000:.1f} / {max(ui, default=float('nan')) * 1000:.1f} ms | "
                f"{ms[50]:.2f} / {ms[95]:.2f} / {max(gaps, default=float('nan')) * 1000:.2f} ms | "
                f"{'yes' if max(gaps, default=0) > BOOT_GAP_BUDGET else 'no'} | "
                + (f"{pct(blanks, 50):.0f} / {max(blanks)}" if blanks else "not measured")
                + " |"
            )
    return worst


def bench_resize(args):
    print("\n## Resize and restore\n")
    if args.app:
        print("- skipped with --app: this check needs the demo (--no-script, its footer and its Ctrl+D quit)")
        return
    tty = start(args, ["--no-script"])
    tty.write("hello".encode())
    tty.settle()
    sizes = [(1, 1), (2, 2), (10, 3), (300, 100)]
    sizes += [(random.randint(1, 300), random.randint(1, 100)) for _ in range(200 - len(sizes) - 1)]
    random.shuffle(sizes)
    final = (97, 31)
    sizes.append(final)
    died_at = None
    for n, (c, r) in enumerate(sizes):
        tty.resize(c, r)
        tty.run_for(random.uniform(0, 0.01))
        if not tty.alive():
            died_at = n
            break
    tty.settle()
    alive = tty.alive()
    panicked = b"panicked" in tty.out
    # Replay from the last full clear (the app clears on resize) to the end.
    spans = frames(tty.out)
    last_clear = max((b for b, e in spans if any(c in tty.out[b:e] for c in CLEARS)), default=0)
    screen = Screen(*final)
    screen.feed(bytes(tty.out[last_clear:]))
    lines = screen.lines()
    rules = [i for i, line in enumerate(lines) if line.startswith("─") and line.strip("─ ") == ""]
    full_rules = [i for i in rules if lines[i].rstrip() == "─" * final[0]]
    footer = any("claude-demo" in line for line in lines)
    typed = any("hello" in line for line in lines)
    print(f"- {len(sizes)} resizes incl. 1x1, 2x2, 10x3, 300x100, 0-10 ms apart, last {final[0]}x{final[1]}")
    print(f"- alive after all resizes: {alive} (died at resize {died_at}); panic text in output: {panicked}")
    print(f"- final screen: editor rules spanning {final[0]} columns: {len(full_rules)} (rows {full_rules}); "
          f"footer shown: {footer}; typed text kept: {typed}")
    if args.verbose:
        print("```\n" + "\n".join(line.rstrip() for line in lines) + "\n```")
    tty.write(b"\x7f" * len("hello"))  # Ctrl+D quits on an empty editor only
    tty.settle()
    quit_at = len(tty.out)
    tty.write(b"\x04")
    end = time.monotonic() + 3
    while time.monotonic() < end and tty.alive():
        tty.pump(0.05)
    while tty.pump(0.05):
        pass
    if tty.alive():
        print("- Ctrl+D: the demo did not exit within 3 s")
        tty.close()
        return
    status = tty.reap()
    tail = bytes(tty.out[quit_at:])
    last = tail.rfind(SYNC_END)
    restore = tail[last + len(SYNC_END) :] if last >= 0 else tail
    checks = {
        "keyboard enhancement popped (CSI < 1 u)": b"\x1b[<1u" in restore,
        "bracketed paste off (CSI ? 2004 l)": b"\x1b[?2004l" in restore,
        "mouse capture off (CSI ? 1000/1002/1003/1006 l)": all(
            m in restore for m in (b"\x1b[?1000l", b"\x1b[?1002l", b"\x1b[?1003l", b"\x1b[?1006l")
        ),
        "alternate screen left (CSI ? 1049 l)": b"\x1b[?1049l" in restore,
        "cursor shown (CSI ? 25 h)": b"\x1b[?25h" in restore,
    }
    try:
        lflag = termios.tcgetattr(tty.fd)[3]
        cooked = bool(lflag & termios.ICANON and lflag & termios.ECHO)
    except termios.error:
        cooked = None
    code = os.waitstatus_to_exitcode(status) if status is not None else None
    print(f"- Ctrl+D: exit code {code}; trailing bytes after the last frame: {restore!r}")
    for what, ok in checks.items():
        print(f"  - {what}: {ok}")
    print(f"  - pty back in cooked mode (ICANON, ECHO): {cooked}")
    tty.close()


def target_dir(root):
    """The cargo target directory of the workspace at `root`; cargo metadata runs no build."""
    out = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps"], cwd=root, check=True,
                         capture_output=True, text=True).stdout
    return json.loads(out)["target_directory"]


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--bin", default=None, help="the TUI binary (default: <target dir>/release/examples/demo)")
    p.add_argument("--app", metavar="PATH", help="a real spidair binary, measured with no demo flags (see above)")
    p.add_argument("app_args", nargs="*", metavar="ARG", help="with --app: extra spidair arguments, after `--`")
    p.add_argument("--only", default="echo,anim,resize", help="comma list of echo, anim, resize, boot (boot: --app)")
    p.add_argument("--strict", action="store_true", help="exit 1 when a gap during boot is over 16.6 ms, or boot was not measured")
    p.add_argument("--samples", type=int, default=300)
    p.add_argument("--seconds", type=float, default=20.0, help="animation and streaming window")
    p.add_argument("--cols", type=int, default=120)
    p.add_argument("--rows", type=int, default=40)
    p.add_argument("--match", default="", help="only the echo cases whose name contains this")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("-v", "--verbose", action="store_true", help="print the final screen after resizing")
    p.add_argument("--busy", type=int, default=0, metavar="N",
                   help="overload: run N busy `sh` loops for the whole bench (the CPU stress of docs/engine/tui-perf.md)")
    p.add_argument("--busy-nice", type=int, default=10, metavar="N",
                   help="nice value of the --busy loops (default 10: eb runs builds, and anything started under eb, "
                        "at nice 10, so the loops compete like real builds)")
    args = p.parse_args()
    if args.app is None and args.bin is None:
        args.bin = os.path.join(target_dir(os.path.join(here, "..")), "release", "examples", "demo")
    program = args.app or args.bin
    if not (os.path.isfile(program) and os.access(program, os.X_OK)):
        print(f"tui-bench: no program at {program}", file=sys.stderr)
        sys.exit(2)
    if args.strict and "boot" not in args.only.split(","):
        PROBLEMS.append("boot: --strict is about boot, and --only leaves it out")
    random.seed(args.seed)
    args.app_env, args.server = None, None
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # so that the cleanup below runs
    busy, dirs = [], []
    worst_gap = 0.0
    try:
        worst_gap = run_parts(args, busy, dirs)
    finally:
        if args.server:
            args.server.close()
        for path in dirs:
            shutil.rmtree(path, ignore_errors=True)
        for proc in busy:
            proc.kill()
            proc.wait()
    if PROBLEMS:
        print("\n## Not measured\n\n" + "\n".join(f"- {problem}" for problem in PROBLEMS))
    if PROBLEMS or (args.strict and worst_gap > BOOT_GAP_BUDGET):
        sys.exit(1)


# A busy loop of --busy. It looks for the bench now and then, so it also ends when the bench was killed.
BUSY = "while kill -0 $1 2>/dev/null; do i=0; while [ $i -lt 100000 ]; do i=$((i + 1)); done; done"


def run_parts(args, busy, dirs):
    """Runs the parts of --only; returns the longest gap during boot. What it starts goes into `busy` and `dirs` at once: main
    cleans them up."""
    for _ in range(args.busy):
        busy.append(subprocess.Popen(["nice", "-n", str(args.busy_nice), "sh", "-c", BUSY, "busy", str(os.getpid())]))
    if args.app:
        # The reply streams through the longest streaming case: the animation window, or the echo samples at about
        # 0.1 s each, and a margin of 10 s.
        seconds = max(args.seconds, args.samples * 0.1) + 10
        args.server = SseServer(markdown_reply(int(seconds / STREAM_DELAY) * SseServer.CHUNK), delay=STREAM_DELAY)
        dirs.append(tempfile.mkdtemp(prefix="tui-bench-agent-"))
        args.app_env = app_env(dirs[0], args.server.url)
    model = next((l.split(":", 1)[1].strip() for l in open("/proc/cpuinfo") if l.startswith("model name")), "?")
    load = open("/proc/loadavg").read().split()[0]
    print(f"# tui-bench: {os.path.basename(args.app or args.bin)} at {args.cols}x{args.rows}, {os.cpu_count()} CPUs, "
          f"{model}, load {load}")
    print(f"# nice: bench {os.getpriority(os.PRIO_PROCESS, 0)}, busy loops {args.busy} at nice {args.busy_nice}", flush=True)
    worst_gap = 0.0
    for part in args.only.split(","):
        worst = {"echo": bench_echo, "anim": bench_anim, "resize": bench_resize, "boot": bench_boot}[part](args)
        worst_gap = max(worst_gap, worst or 0.0)
        sys.stdout.flush()
    if SPIDAIR_NICE:
        print(f"# nice: spidair {','.join(str(n) for n in sorted(SPIDAIR_NICE))} (children started this run)")
    return worst_gap


if __name__ == "__main__":
    main()
