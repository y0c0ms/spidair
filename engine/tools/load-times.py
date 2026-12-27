#!/usr/bin/env python3
"""Every load time a user waits for, on a small and on a big session, with the real binary in a pty.

    python3 tools/load-times.py --app target/release/spidair --big <copy of a big session.jsonl> --project <a git checkout>
    python3 tools/load-times.py --app old=<binary> --app new=<binary> ...      A/B: the builds take turns, run by run

What is timed (--only takes a comma list; default all):
  start    process start to the first picture, to the first frame of the UI, to a prompt that takes a letter, to the end of the
           session's text on screen, and to a quiet process; with a cold and with a warm file cache, boot animation on and off
  restart  /restart from Enter to a prompt that takes a letter: the old engine's part (the check of the candidate, the stop),
           then the new engine's start; two copies of the binary, so the candidate is another build
  tabs     each side tab (alt+1 to alt+9, alt+0) from the key to its first frame and to its complete content, opened twice
  lists    /resume, /tree, /model, the search of the transcript, /compact: from Enter to the first frame and to the last change
  keys     40 letters typed one at a time: write() to the frame that shows the letter
  prompt   Enter on a prompt to its request at the provider, three prompts in a row; and Shift+Tab to the new thinking level

"still" is the longest time the screen did not change before the prompt was there, "late" the frames that came over 25 ms after
the one before them.

"usable" is measured, not assumed: a letter is sent every 30 ms from the start on, and the time is when the first one shows
in the prompt. "complete" is the first moment from which the screen, digits left out, stays what it is 2.5 s later.
Beside the seconds: CPU time of the process and its finished children, bytes read (rchar, and from the disk), memory (resident,
anonymous, peak). A busy machine moves the seconds; the CPU and the bytes hardly.

The session given with --big is never opened: a copy is made (a reflink where the file system has them) with its folder set
to the project, and each run gets a copy of that copy. Never point it at a live session's agent dir. The agent dir is a new
one per run, with a local server as the provider; no request leaves the machine but the engine's own start-up reads.
"Cold" drops the session, its index and the binary from the page cache (posix_fadvise; other files stay cached, a full drop
needs root). Python 3 stdlib only. Results: a markdown table on stdout; --json keeps every run.
"""

import argparse
import importlib.util
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("tui_bench", HERE / "tui-bench.py")
tb = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(tb)

COLS, ROWS = 140, 42
PANEL_COLS = 40  # the side panel takes 30 % of the width
PROBE = "ȹ"  # a letter no session, tab or list shows
MODEL_MARK = "claude-"  # the prompt frame's model
LEVEL = re.compile(r"╭─ \S+ \S+ (off|minimal|low|medium|high|xhigh|max)\b")  # the prompt frame's thinking level
CACHE_QUESTIONS = ("Go ahead", "Send as is")  # the first answers of the questions a prompt can meet
SETTLE = 2.5  # a tab or list is complete when nothing but digits changed for this long
CLK = os.sysconf("SC_CLK_TCK")
TABS = {"1": "Agents", "2": "Diagrams", "3": "Files", "4": "Git", "5": "Notes", "6": "Todo", "7": "Jobs", "8": "Board", "0": "Settings"}
MODEL = {"provider": "anthropic", "id": "claude-opus-5-5", "api": "anthropic-messages"}


def usage_of(pid):
    """(CPU seconds with finished children, rchar, read_bytes, RSS, anonymous, peak in MB) of a process."""
    try:
        stat = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
        io = dict(line.split(": ") for line in Path(f"/proc/{pid}/io").read_text().splitlines())
        status = dict(re.findall(r"^(\w+):\s+(\d+) kB", Path(f"/proc/{pid}/status").read_text(), re.M))
    except (OSError, IndexError):
        return None
    return {
        "cpu": sum(int(stat[i]) for i in (11, 12, 13, 14)) / CLK,
        "read": int(io["rchar"]) / 1e6,
        "disk": int(io["read_bytes"]) / 1e6,
        "rss": int(status.get("VmRSS", 0)) / 1024,
        "anon": int(status.get("RssAnon", 0)) / 1024,
        "peak": int(status.get("VmHWM", 0)) / 1024,
    }


class App:
    """The binary in a pty with its screen kept up to date; every change of the screen is a (time, text) in `seen`."""

    def __init__(self, argv, env, cwd):
        os.chdir(cwd)
        self.t0 = time.monotonic()
        self.tty = tb.Tty(argv, COLS, ROWS, env)
        self.screen = tb.Screen(COLS, ROWS)
        self.fed = 0
        self.seen = []
        self.keep = False
        self.part = self.text

    def pump(self, timeout):
        self.tty.pump(timeout)
        for begin, end in tb.frames(self.tty.out, self.fed):
            self.screen.feed(bytes(self.tty.out[self.fed : end]))
            self.fed = end
            if self.keep:
                self.seen.append((time.monotonic(), self.part()))

    def text(self):
        return "\n".join(line.rstrip() for line in self.screen.lines())

    def run_for(self, seconds):
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0 and self.tty.alive():
            self.pump(min(left, 0.05))

    def until(self, what, test, limit=90, step=0.01):
        """Pumps until `test()`; the time it took to come true."""
        end = time.monotonic() + limit
        while not test():
            if not self.tty.alive() or time.monotonic() > end:
                raise RuntimeError(f"{what}: not reached\n{self.text()}\n{bytes(self.tty.out[-600:])!r}")
            self.pump(step)
        return time.monotonic()

    def probe(self, limit=90):
        """Types a letter every 30 ms until one shows in the prompt; then takes them out again."""
        sent, last = 0, 0.0

        def shown():
            nonlocal sent, last
            if PROBE in self.text():
                return True
            if time.monotonic() - last > 0.03:
                self.tty.write(PROBE.encode())
                sent, last = sent + 1, time.monotonic()
            return False

        at = self.until("a usable prompt", shown, limit)
        self.run_for(0.4)
        self.clear_prompt()
        return at

    def clear_prompt(self):
        for _ in range(200):
            if PROBE not in self.text():
                return
            self.tty.write(b"\x7f" * 5)
            self.run_for(0.05)
        raise RuntimeError(f"the prompt keeps its text\n{self.text()}")

    def quiet(self, limit=60):
        """When the process was last busy: from there on it used under 5 % of a core for 0.8 s."""
        end = time.monotonic() + limit
        since, cpu = time.monotonic(), usage_of(self.tty.pid)["cpu"]
        while time.monotonic() < end:
            self.run_for(0.2)
            now = usage_of(self.tty.pid)
            if now is None or now["cpu"] - cpu > 0.02:
                since, cpu = time.monotonic(), (now or {"cpu": cpu})["cpu"]
            elif time.monotonic() - since >= 0.8:
                return since
        return time.monotonic()

    def panel(self):
        """The side panel's part of the screen: its columns, without its foot (key hints, which come and go) and the prompt
        frame's rows."""
        return "\n".join(line[-PANEL_COLS:].rstrip() for line in self.screen.lines()[:-6])

    def act(self, data, settle=SETTLE, part=None):
        """Sends `data`; (first frame, complete) in seconds from it, and the CPU and bytes it took. `part` gives the
        part of the screen that is watched (default: all of it)."""
        self.part = part or self.text
        before = usage_of(self.tty.pid)
        self.seen, self.keep = [], True
        start = self.part()
        t = time.monotonic()
        self.tty.write(data)
        end = t + 60
        while time.monotonic() < end:
            self.pump(0.02)
            changed = last_change(self.seen, start)
            if time.monotonic() - max(t, changed or t) >= settle:
                break
        self.keep = False
        after = usage_of(self.tty.pid)
        first = next((at for at, text in self.seen if masked(text) != masked(start)), None)
        done = last_change(self.seen, start)
        return {
            "first": first and first - t,
            "complete": done and done - t,
            "cpu": after["cpu"] - before["cpu"],
            "read": after["read"] - before["read"],
            "rss": after["rss"],
        }

    def close(self):
        self.tty.close()


def masked(text):
    """The screen without what moves by itself: digits (clocks, percentages) and spinners."""
    return re.sub(r"[0-9]+|[⠀-⣿◐◓◑◒]", "#", text)


def last_change(seen, start):
    at, was = None, masked(start)
    for when, text in seen:
        now = masked(text)
        if now != was:
            at, was = when, now
    return at


def stillness(seen, begin, end):
    """The longest time in ms the screen did not change between `begin` and `end` (every character counts here: a moving
    clock is a movement to the eye), and how many frames came more than 25 ms after the one before."""
    times, was = [begin], None
    for when, text in seen:
        if begin <= when <= end and text != was:
            times.append(when)
            was = text
    gaps = [b - a for a, b in zip(times, times[1:] + [end])]
    return {"still": max(gaps) * 1000, "late": sum(g > 0.025 for g in gaps)}


def small_session(path, cwd):
    """A session of three short turns."""
    usage = {"input": 900, "output": 40, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 940,
             "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}
    stamp = "2026-12-01T10:00:00.000Z"
    lines = [{"type": "session", "version": 3, "id": "01999999-9999-7999-8999-999999999901", "timestamp": stamp, "cwd": str(cwd)}]
    # With thinking on, as the big one: a level can then be changed without a question.
    parent = "0000000f"
    lines.append({"type": "thinking_level_change", "id": parent, "parentId": None, "timestamp": stamp, "thinkingLevel": "medium"})
    for n in range(6):
        if n % 2 == 0:
            message = {"role": "user", "content": [{"type": "text", "text": f"question {n}"}], "timestamp": 1764583200000 + n}
        else:
            message = {"role": "assistant", "content": [{"type": "text", "text": f"answer {n}, the end"}], "api": MODEL["api"],
                       "provider": MODEL["provider"], "model": MODEL["id"], "usage": usage, "stopReason": "stop",
                       "timestamp": 1764583200000 + n}
        lines.append({"type": "message", "id": f"{n:08x}", "parentId": parent, "timestamp": stamp, "message": message})
        parent = f"{n:08x}"
    path.write_text("".join(json.dumps(line, separators=(",", ":")) + "\n" for line in lines))


def rehome(src, dst, cwd):
    """A copy of the session `src` whose folder is `cwd`."""
    with open(src, "rb") as f, open(dst, "wb") as out:
        head = json.loads(f.readline())
        head["cwd"] = str(cwd)
        out.write(json.dumps(head, separators=(",", ":"), ensure_ascii=False).encode() + b"\n")
        shutil.copyfileobj(f, out, 1 << 20)


def clone(src, dst):
    subprocess.run(["cp", "--reflink=auto", str(src), str(dst)], check=True)


def drop_cache(*paths):
    for path in paths:
        if Path(path).is_file():
            fd = os.open(path, os.O_RDONLY)
            os.fsync(fd)
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
            os.close(fd)


class Bench:
    def __init__(self, args):
        self.args = args
        self.dir = Path(tempfile.mkdtemp(prefix="load-times-", dir=args.work))
        self.project = Path(args.project).resolve()
        self.apps = {}
        for item in args.app:
            name, _, path = item.rpartition("=")
            path = Path(path).resolve()
            home = self.dir / (name or path.name)
            home.mkdir()
            # The builds are copies: two files of one build, for the restart, and nothing else runs them (the cold case).
            shutil.copy(path, home / "spidair")
            shutil.copy(path, home / "spidair-next")
            self.apps[name or path.name] = home
        self.server = tb.SseServer("## Goal\n" + "A summary of the work so far. " * 40, delay=0.001)
        self.sources = {}
        small = self.dir / "small.jsonl"
        small_session(small, self.project)
        self.sources["small"] = small
        if args.big:
            big = self.dir / "big.jsonl"
            rehome(args.big, big, self.project)
            self.sources["big"] = big
        self.rows = {}

    def record(self, app, row, values):
        self.rows.setdefault(row, {}).setdefault(app, []).append(values)

    def sandbox(self, app, size):
        """A new agent dir with a copy of the session (and of its index, once a run of this build has written one)."""
        d = Path(tempfile.mkdtemp(prefix=f"{size}-", dir=self.apps[app]))
        env = tb.app_env(str(d), self.server.url)
        settings = json.loads((d / "settings.json").read_text())
        settings |= {"defaultModel": MODEL["id"], **json.loads(self.args.settings)}
        (d / "settings.json").write_text(json.dumps(settings))
        sessions = d / "sessions" / f"--{str(self.project).strip('/').replace('/', '-')}--"
        sessions.mkdir(parents=True)
        for extra in sorted(Path(self.args.sessions).glob("*.jsonl")) if self.args.sessions else []:
            clone(extra, sessions / extra.name)
        session = sessions / "2026-12-20T10-00-00-000Z_01999999-9999-7999-8999-999999999902.jsonl"
        clone(self.sources[size], session)
        index = self.apps[app] / f"{size}.idx"
        if index.exists():
            clone(index, f"{session}.idx")
        for name in ("models-dev.json",):
            kept = self.apps[app] / name
            if kept.exists():
                (d / "cache").mkdir(exist_ok=True)
                clone(kept, d / "cache" / name)
        env |= {"SPIDAIR_SESYNC_STATE": str(d / "sesync"), "SPIDAIR_BOOT": "0", "COLORTERM": "truecolor"}
        env |= dict(e.split("=", 1) for e in self.args.env)
        return d, session, env

    def open(self, app, size, boot=False, cold=False, trace=None):
        d, session, env = self.sandbox(app, size)
        if boot:
            env["SPIDAIR_BOOT"] = "1"
        if trace:
            env["SPIDAIR_STARTUP_TRACE"] = str(trace)
        binary = self.apps[app] / "spidair"
        if cold:
            drop_cache(binary, session, f"{session}.idx")
        run = App([str(binary), "--session", str(session)], env, self.project)
        run.keep = True  # the start's frames, for its longest still moment
        run.dir, run.session = d, session
        return run

    def keep_index(self, app, size, run):
        """The index and the model list the first run wrote are what every later run finds, as on a real machine."""
        for src, dst in ((f"{run.session}.idx", f"{size}.idx"), (run.dir / "cache/models-dev.json", "models-dev.json")):
            if Path(src).exists():
                clone(src, self.apps[app] / dst)

    def drop(self, run):
        run.close()
        shutil.rmtree(run.dir, ignore_errors=True)

    # ---- the cases ----

    def prepare(self, app, size):
        run = self.open(app, size)
        run.probe(180)
        run.quiet()
        self.keep_index(app, size, run)
        self.drop(run)

    def start(self, app, size, cold, boot):
        run = self.open(app, size, boot=boot, cold=cold)
        try:
            first = run.until("a first picture", lambda: run.tty.out.find(tb.SYNC_END) >= 0)
            if boot:  # no key: the animation is what is timed; then a letter
                ui = run.until("the prompt frame", lambda: MODEL_MARK in run.text() and "╭" in run.text())
                usable = run.probe()
            else:
                usable = run.probe()
                ui = usable
            quiet = run.quiet()
            u = usage_of(run.tty.pid)
            at = lambda t: t - run.t0
            values = {"first": at(first), "usable": at(usable), "quiet": at(quiet), **stillness(run.seen, first, ui), **u}
            if boot:
                values["ui"] = at(ui)
            self.record(app, f"start, {size}, {'cold' if cold else 'warm'}{', animation' if boot else ''}", values)
        finally:
            self.drop(run)

    def restart(self, app, size):
        run = self.open(app, size)
        try:
            run.probe()
            run.quiet()
            pid = run.tty.pid
            other = self.apps[app] / "spidair-next"
            before = usage_of(pid)
            run.tty.write(f"/restart {other}".encode())
            run.run_for(0.5)
            run.seen, run.keep = [], True
            t = time.monotonic()
            run.tty.write(b"\r")
            run.until("the hand-over", lambda: os.path.realpath(f"/proc/{pid}/exe") == str(other.resolve()))
            handed = time.monotonic()
            mark = len(run.tty.out)
            run.screen.clear()
            run.until("a first picture of the new engine", lambda: run.tty.out.find(tb.SYNC_END, mark) >= 0)
            first = time.monotonic()
            usable = run.probe()
            quiet = run.quiet()
            u = usage_of(pid)
            self.record(app, f"/restart, {size}", {
                "handed": handed - t, "first": first - t, "usable": usable - t, "quiet": quiet - t,
                **stillness(run.seen, t, usable), **u,
                "cpu": u["cpu"] - before["cpu"], "read": u["read"] - before["read"],
            })
        finally:
            self.drop(run)

    def opened(self, app, size):
        run = self.open(app, size)
        run.probe()
        run.quiet()
        return run

    def tabs(self, app, size):
        run = self.opened(app, size)
        try:
            for turn in ("1st", "2nd"):
                for key, name in TABS.items():
                    self.record(app, f"tab {name}, {size}, {turn}", run.act(b"\x1b" + key.encode(), part=run.panel))
                    if self.args.show and turn == "1st":
                        print(run.text(), flush=True)
                    run.tty.write(b"\x1b\\")  # hide the panel
                    run.run_for(0.4)
                    # The notice of the hiding takes a row until it expires: that shift is not the next tab's.
                    run.until("the notice gone", lambda: "Side panel hidden" not in run.text())
                    if self.args.show and "alt+1-9 tabs" in run.text():
                        print("the panel is still open", flush=True)
        finally:
            self.drop(run)

    def lists(self, app, size):
        run = self.opened(app, size)
        try:
            for name, typed, keys in (("/resume", "/resume", b"\r"), ("/tree", "/tree", b"\r"), ("/model", "/model", b"\r"),
                                      ("search", None, None), ("/compact", "/compact", b"\r")):
                if typed:
                    run.tty.write(typed.encode())
                    run.run_for(0.6)
                    # An open command list takes the first Enter as its choice: the list's own row is the command.
                    result = run.act(keys)
                else:
                    run.tty.write(b"\x06")
                    run.run_for(0.4)
                    result = run.act(b"the")
                self.record(app, f"{name}, {size}", result)
                if self.args.show:
                    print(f"== {name}\n{run.text()}", flush=True)
                run.tty.write(b"\x1b")
                run.run_for(0.4)
                run.tty.write(b"\x1b")
                run.run_for(1.2)
        finally:
            self.drop(run)

    def keys(self, app, size):
        run = self.opened(app, size)
        try:
            before = usage_of(run.tty.pid)
            lats, missed, _, _, _ = tb.echo_latency(run.tty, 40)
            after = usage_of(run.tty.pid)
            self.record(app, f"a key, {size}", {
                "first": statistics.median(lats), "complete": tb.pct(lats, 95), "cpu": (after["cpu"] - before["cpu"]) / 40,
                "read": (after["read"] - before["read"]) / 40, "rss": after["rss"],
            })
        finally:
            self.drop(run)

    def prompt(self, app, size):
        run = self.opened(app, size)
        try:
            for turn in range(3):
                posts = self.server.counts()["posts"]
                before = usage_of(run.tty.pid)
                run.tty.write(b"hello")
                run.run_for(0.4)
                t = time.monotonic()
                run.tty.write(b"\r")
                while self.server.counts()["posts"] == posts:
                    run.pump(0.005)
                    # A resumed session may be asked about its cache first: the time starts at the answer.
                    asked = next((q for q in CACHE_QUESTIONS if q in run.text()), None)
                    if asked:
                        run.run_for(0.4)
                        t = time.monotonic()
                        run.tty.write(b"\r")
                        run.until("the answer", lambda: asked not in run.text())
                    if time.monotonic() - t > 60:
                        raise RuntimeError(f"no request\n{run.text()}")
                sent = time.monotonic() - t
                after = usage_of(run.tty.pid)
                self.record(app, f"prompt {turn + 1}, {size}", {
                    "first": sent, "cpu": after["cpu"] - before["cpu"], "read": after["read"] - before["read"], "rss": after["rss"]})
                run.run_for(2.0)
            level = lambda: LEVEL.search(run.text())
            for _ in range(4):
                before, was = usage_of(run.tty.pid), level() and level()[1]
                t = time.monotonic()
                run.tty.write(b"\x1b[Z")
                run.until("another level", lambda: level() and level()[1] != was, limit=20, step=0.002)
                seen = time.monotonic() - t
                run.run_for(1.5)
                after = usage_of(run.tty.pid)
                self.record(app, f"Shift+Tab, {size}", {
                    "first": seen, "cpu": after["cpu"] - before["cpu"], "read": after["read"] - before["read"], "rss": after["rss"]})
        finally:
            self.drop(run)

    def run(self):
        only = self.args.only.split(",")
        for size in self.args.sizes.split(","):
            if size not in self.sources:
                continue
            for app in self.apps:
                self.prepare(app, size)
            cases = []
            if "start" in only:
                cases += [lambda a, s=size, c=c, b=b: self.start(a, s, c, b) for c, b in ((False, False), (True, False), (False, True))]
            for name in ("restart", "tabs", "lists", "keys", "prompt"):
                if name in only:
                    cases.append(lambda a, s=size, f=getattr(self, name): f(a, s))
            for n in range(self.args.runs):
                for case in cases:
                    for app in list(self.apps) if n % 2 == 0 else list(self.apps)[::-1]:
                        try:
                            case(app)
                        except RuntimeError as e:
                            print(f"# a run failed: {app}, {size}: {str(e)[:1800 if self.args.show else 200]}", file=sys.stderr, flush=True)

    def report(self):
        columns = (("first", "first picture s", 3), ("handed", "old engine s", 2), ("ui", "UI s", 2), ("usable", "usable s", 2),
                   ("complete", "complete s", 3), ("quiet", "quiet s", 2), ("still", "still ms", 0),
                   ("late", "late frames", 0), ("cpu", "CPU s", 3), ("read", "read MB", 1),
                   ("disk", "from disk MB", 1), ("rss", "RSS MB", 0), ("anon", "anon MB", 0), ("peak", "peak MB", 0))
        used = [c for c in columns if any(c[0] in r for by in self.rows.values() for rs in by.values() for r in rs)]
        print("| what | build | runs | " + " | ".join(c[1] for c in used) + " |")
        print("|---" * (len(used) + 3) + "|")
        for row, by in self.rows.items():
            for app, runs in by.items():
                cells = []
                for key, _, digits in used:
                    v = [r[key] for r in runs if r.get(key) is not None]
                    cells.append(f"{statistics.median(v):.{digits}f}" if v else "-")
                print(f"| {row} | {app} | {len(runs)} | " + " | ".join(cells) + " |")

    def close(self):
        self.server.close()
        shutil.rmtree(self.dir, ignore_errors=True)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--app", action="append", required=True, metavar="[NAME=]PATH", help="a spidair binary; twice for A/B")
    p.add_argument("--big", metavar="FILE", help="a big session file; it is copied, never opened")
    p.add_argument("--sessions", metavar="DIR", help="more session files for the /resume list (copied)")
    p.add_argument("--project", default=str(HERE.parent.parent), help="the folder the sessions belong to (default: this checkout)")
    p.add_argument("--work", help="where the copies go (default: the temp dir; the same file system as --big makes them free)")
    p.add_argument("--only", default="start,restart,tabs,lists,keys,prompt")
    p.add_argument("--sizes", default="small,big")
    p.add_argument("--runs", type=int, default=5)
    p.add_argument("--settings", default="{}", help="JSON merged into the sandbox's settings.json")
    p.add_argument("--env", action="append", default=[], metavar="K=V")
    p.add_argument("--show", action="store_true", help="print the screens the tabs and lists end at")
    p.add_argument("--json", metavar="FILE", help="write every run's numbers")
    args = p.parse_args()
    args.json = args.json and Path(args.json).resolve()
    bench = Bench(args)
    print(f"# load-times: {COLS}x{ROWS}, {os.cpu_count()} CPUs, load {open('/proc/loadavg').read().split()[0]} at the start, "
          f"{args.runs} runs, medians")
    try:
        bench.run()
    finally:
        print(f"# load {open('/proc/loadavg').read().split()[0]} at the end")
        bench.report()
        if args.json:
            args.json.write_text(json.dumps(bench.rows, indent=1))
        bench.close()


if __name__ == "__main__":
    main()
