"""tui-bench.py, tui-perf-quiet.sh and wintest.sh with stand-in programs: a number is reported only when the thing it names was measured."""
import importlib.util, json, os, pathlib, signal, subprocess, sys, tempfile, time, unittest

TOOLS = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("tui_bench", TOOLS / "tui-bench.py")
tui_bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tui_bench)

FRAME = r"\033[?2026h\033[H%s\033[?2026l"
# It draws frames, and does nothing with what is typed.
DEAF = f"#!/bin/sh\nwhile :; do printf '{FRAME}' working; sleep 0.5; done\n"
# It shows every byte it gets, each in a frame, on a terminal in raw mode; and the dialog, when the paste is long.
ECHO = f"""#!{sys.executable}
import os, sys, tty
tty.setraw(0)
seen = b""
os.write(1, b"\\x1b[?2026hready\\x1b[?2026l")
while True:
    data = os.read(0, 65536)
    seen += data
    os.write(1, b"\\x1b[?2026h" + data + (b"Attach as a file?" if os.environ.get("DIALOG") and seen.count(b"\\n") > 25 else b"") + b"\\x1b[?2026l")
"""


class Base(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)

    def program(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)
        return str(path)


class TuiBench(Base):
    def bench(self, *args, **env):
        env = {**os.environ, "TMPDIR": str(self.root), **env}
        return subprocess.run([sys.executable, str(TOOLS / "tui-bench.py"), *args], env=env, capture_output=True, text=True, timeout=60)

    def test_the_editor_row_types_into_the_editor(self):
        tui_bench.app_env(str(self.root), "http://127.0.0.1:9")
        self.assertEqual(json.loads((self.root / "settings.json").read_text())["paste-file"], {"enabled": False})
        app = self.program("app", ECHO)
        row = ["--app", app, "--only", "echo", "--match", "editor", "--samples", "3"]
        out = self.bench(*row)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("| 200-line editor buffer | 3 |", out.stdout)
        out = self.bench(*row, DIALOG="1")
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("a dialog took the paste", out.stdout)

    def test_a_reply_that_never_streamed_is_not_a_streaming_number(self):
        app = self.program("app", DEAF)
        for part in (["--only", "anim", "--seconds", "1"], ["--only", "echo", "--match", "streaming", "--samples", "1"]):
            with self.subTest(part=part):
                out = self.bench("--app", app, *part)
                self.assertEqual(out.returncode, 1, out.stdout)
                self.assertIn("no request was sent", out.stdout)
                self.assertNotIn("streamed through the whole window", out.stdout)
        ended = {"posts": 1, "finished": 1, "cut": 0}
        self.assertIn("ended", tui_bench.stream_problem(ended))
        self.assertIn("cut", tui_bench.stream_problem({**ended, "finished": 0, "cut": 1}))
        self.assertIsNone(tui_bench.stream_problem({**ended, "finished": 0}))

    def test_strict_fails_when_nothing_was_measured(self):
        dead = self.program("dead", "#!/bin/sh\necho no\nexit 101\n")
        out = self.bench("--app", dead, "--only", "boot", "--strict")
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("did not reach the UI", out.stdout)
        self.assertEqual(self.bench("--bin", dead, "--only", "boot", "--strict").returncode, 1)
        self.assertEqual(self.bench("--app", dead, "--only", "echo", "--strict").returncode, 1)
        out = self.bench("--app", dead, "--only", "anim", "--seconds", "1")
        self.assertEqual((out.returncode, out.stderr), (1, ""))
        self.assertIn("anim: the app ended at its start: no", out.stdout)

    def test_a_binary_that_cannot_start_is_named_at_once(self):
        folder, text = str(self.root / "missing/spidair"), self.program("not-a-program", "\0\1\2")
        started = time.monotonic()
        out = self.bench("--app", folder, "--only", "echo", "--match", "idle", "--samples", "3")
        self.assertEqual(out.returncode, 2, out.stdout)
        self.assertIn(folder, out.stderr)
        self.assertLess(time.monotonic() - started, 5)
        out = self.bench("--app", text, "--only", "echo", "--match", "idle", "--samples", "3")
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("no sample", out.stdout)
        self.assertEqual([p.name for p in self.root.glob("tui-bench-agent-*")], [])

    def test_the_busy_loops_end_with_the_bench_however_it_ends(self):
        app = self.program("app", DEAF)
        for how in (signal.SIGTERM, signal.SIGKILL):
            with self.subTest(how=how):
                bench = subprocess.Popen([sys.executable, str(TOOLS / "tui-bench.py"), "--app", app, "--only", "anim", "--busy", "2"],
                                         env={**os.environ, "TMPDIR": str(self.root)}, stdout=subprocess.PIPE, text=True)
                self.addCleanup(bench.stdout.close)
                while not bench.stdout.readline().startswith("# nice"):
                    pass
                # Each loop is the bench, then nice, then sh: on a loaded machine that takes a moment.
                loops, until = [], time.monotonic() + 10
                while len(loops) < 2 and time.monotonic() < until:
                    found = subprocess.run(["pgrep", "-P", str(bench.pid), "-x", "sh"], capture_output=True, text=True).stdout
                    loops = [int(pid) for pid in found.split()]
                self.assertEqual(len(loops), 2)
                bench.send_signal(how)
                bench.wait(10)
                until = time.monotonic() + 10
                while (left := [pid for pid in loops if self.runs(pid)]) and time.monotonic() < until:
                    time.sleep(0.05)
                self.assertEqual(left, [])
                if how == signal.SIGTERM:
                    self.assertEqual([p.name for p in self.root.glob("tui-bench-agent-*")], [])

    @staticmethod
    def runs(pid):
        try:
            return pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
        except OSError:
            return False


class QuietRound(Base):
    """tui-perf-quiet.sh: eb builds into another folder; python3 stands in for the bench only; cut gives the load."""

    def round(self, loads, built=True, bench=0):
        app = self.root / "other-target/release/spidair"
        self.program("loads", "\n".join(loads))
        self.program("bin/eb", f"""#!/bin/bash
echo "eb: a line of its own" >&2
case "$2" in
  build) echo built >> "{self.root}/order"; [ {int(built)} = 0 ] || {{ mkdir -p "{app.parent}"; printf '#!/bin/sh\\n' > "{app}"; chmod +x "{app}"; }} ;;
  metadata) echo '{{"target_directory": "{self.root}/other-target"}}' ;;
esac
""")
        self.program("bin/python3", f"""#!/bin/bash
case "$1" in *tui-bench.py) echo "bench $*" >> "{self.root}/order"; exit {bench} ;; esac
exec {sys.executable} "$@"
""")
        # Each reading of the load takes the next one; the last one stays.
        self.program("bin/cut", f"""#!/bin/bash
echo "load $(head -1 "{self.root}/loads")" >> "{self.root}/order"; head -1 "{self.root}/loads"
[ "$(wc -l < "{self.root}/loads")" -lt 1 ] || sed -i 1d "{self.root}/loads"
""")
        self.program("bin/sleep", "#!/bin/sh\n")
        self.program("bin/nice", "#!/bin/sh\necho 0\n")
        env = {**os.environ, "PATH": f"{self.root}/bin:{os.environ['PATH']}"}
        out = subprocess.run(["bash", str(TOOLS / "tui-perf-quiet.sh"), str(self.root / "log")], env=env, capture_output=True, text=True, timeout=60)
        order = self.root / "order"
        return out, order.read_text().splitlines() if order.exists() else [], str(app)

    def test_the_round_measures_the_binary_it_built(self):
        out, order, app = self.round(["0.5"])
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        benches = [line for line in order if line.startswith("bench ")]
        self.assertEqual(len(benches), 10)
        self.assertTrue(all(f"--app {app} " in line for line in benches), benches[0])
        self.assertIn(app, (self.root / "log").read_text())

    def test_the_round_stops_without_a_binary_or_a_result(self):
        out, order, _ = self.round(["0.5"], built=False)
        self.assertNotEqual(out.returncode, 0)
        self.assertFalse([line for line in order if line.startswith("bench ")])
        out, _, _ = self.round(["0.5"], bench=1)
        self.assertNotEqual(out.returncode, 0)
        self.assertIn("10 of 10", out.stdout)

    def test_the_round_waits_for_the_load_of_its_own_build(self):
        out, order, _ = self.round(["0.5", "8.6", "5.5", "1.9"])
        self.assertEqual(out.returncode, 0, out.stdout)
        first = next(i for i, line in enumerate(order) if line.startswith("bench "))
        self.assertEqual(order[:first], ["load 0.5", "built", "load 8.6", "load 5.5", "load 1.9"])
        (self.root / "order").unlink()
        out, order, _ = self.round(["0.5", "8.6"])
        self.assertEqual(out.returncode, 1)
        self.assertIn("REFUSED", out.stdout)
        self.assertFalse([line for line in order if line.startswith("bench ")])


# The public copy of the repository, which GitHub Actions tests, does not hold wintest.sh.
@unittest.skipUnless((TOOLS / "wintest.sh").exists(), "wintest.sh is not in the public copy")
class Wintest(Base):
    """wintest.sh in a repository of its own, with stand-ins for the build, ssh and scp."""

    def setUp(self):
        super().setUp()
        self.git("init", "-q")
        (self.root / "engine/tools").mkdir(parents=True)
        (self.root / "engine/tools/wintest.sh").write_text((TOOLS / "wintest.sh").read_text())
        self.program("engine/tools/winvm1-idle.sh", '#!/bin/sh\necho "idle check" >> "$CALLS"\necho "active: session 1"\nexit ${IDLE_RC:-0}\n')
        self.program("engine/tools/eb", '#!/bin/sh\necho build >> "$CALLS"\n[ -z "$COMMITS" ] || git -C "$TOP" commit -q --allow-empty -m "during the build"\n: > "$CARGO_TARGET_DIR/wintest.tar.zst"\n')
        (self.root / "engine/code.rs").write_text("fn a() {}\n")
        (self.root / "config").mkdir()
        (self.root / "config/a.json").write_text("{}\n")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "code")
        for name in ("cargo", "ssh", "scp"):
            self.program(f"stand-in/{name}", f'#!/bin/sh\ncat >/dev/null </dev/null\necho {name} >> "$CALLS"\n')
        (self.root / "target").mkdir()

    def git(self, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", *args],
                              cwd=self.root, env=env, check=True, capture_output=True, text=True).stdout.strip()

    def wintest(self, *args, **env):
        calls = self.root / "calls"
        calls.write_text("")
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")} | {
            "PATH": f"{self.root}/stand-in:{os.environ['PATH']}", "CALLS": str(calls), "TOP": str(self.root), "COMMITS": "", "WINTEST_LOCKED": "1",
            "CARGO_TARGET_DIR": str(self.root / "target"), "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.com",
            "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.com", **env}
        out = subprocess.run(["bash", str(self.root / "engine/tools/wintest.sh"), *args], env=env, capture_output=True, text=True, timeout=60)
        return out, [line for line in calls.read_text().splitlines() if line != "cargo"]

    def test_the_result_names_the_commit_it_is_about(self):
        out, calls = self.wintest()
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn(f"passed on winvm1 ({self.git('rev-parse', '--short', 'HEAD')})", out.stdout)
        self.assertIn("build", calls)

    def test_code_that_is_in_no_commit_is_not_tested(self):
        for name in ("engine/code.rs", "config/a.json", "engine/new.rs"):
            with self.subTest(name=name):
                path = self.root / name
                old = path.read_text() if path.exists() else None
                path.write_text("changed\n")
                out, calls = self.wintest()
                self.assertEqual((out.returncode, calls), (2, []), out.stdout)
                self.assertIn("commit", out.stderr)
                path.unlink() if old is None else path.write_text(old)
        out, calls = self.wintest(COMMITS="1")
        self.assertEqual(out.returncode, 2, out.stdout)
        self.assertNotIn("scp", calls)

    def test_a_busy_or_absent_winvm1_costs_no_build(self):
        for rc in ("1", "3"):
            out, calls = self.wintest(IDLE_RC=rc)
            self.assertEqual((out.returncode, calls), (3, ["idle check"]), out.stdout)
            self.assertIn("wintest: skipped (active: session 1)", out.stdout)


if __name__ == "__main__":
    unittest.main()
