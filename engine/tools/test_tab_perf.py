"""Unit tests of tools/tab-perf.py: the TABPERF parser, the budget checks and the trace reader (no cargo, no pty)."""

import importlib.util
import os
import tempfile
import time
import unittest
import urllib.request
from pathlib import Path
from unittest import mock

spec = importlib.util.spec_from_file_location("tab_perf", Path(__file__).resolve().parent / "tab-perf.py")
tab_perf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tab_perf)

BUDGETS = {
    "render_p99_us_60x50": {"agents": 100.0, "git": 200.0},
    "render_p99_us_40x30": {"agents": 100.0, "git": 200.0},
    "app_p99_us_120x50": {"hidden": 1000.0, "agents": 1000.0},
}
IDLE = {"cpu_percent_max": 1.0, "frames_per_s_max": 2.0}


class ParseTests(unittest.TestCase):
    def test_parses_render_and_app_lines_and_ignores_the_rest(self):
        text = (
            "running 1 test\n"
            "TABPERF render git 60x50 p50_us=10.5 p99_us=40.0 max_us=90.0 allocs=0.5\n"
            "TABPERF app hidden 120x50 p50_us=300.0 p99_us=500.0 max_us=700.0 allocs=12.0\n"
            "test result: ok\n"
        )
        found = tab_perf.parse_render(text)
        self.assertEqual(found[("render", "git", "60x50")]["p99"], 40.0)
        self.assertEqual(found[("app", "hidden", "120x50")]["allocs"], 12.0)
        self.assertEqual(len(found), 2)


class RenderBudgetTests(unittest.TestCase):
    def test_a_p99_within_the_margin_passes(self):
        best = {("render", "git", "60x50"): {"p99": 290.0}}  # budget 200, margin 50 %: 300
        self.assertEqual(tab_perf.check_render(best, BUDGETS), [])

    def test_a_p99_over_the_margin_fails_and_names_the_tab(self):
        best = {("render", "git", "60x50"): {"p99": 310.0}}
        fails = tab_perf.check_render(best, BUDGETS)
        self.assertEqual(len(fails), 1)
        self.assertIn("render git 60x50", fails[0])

    def test_a_tab_without_a_budget_fails(self):
        best = {("render", "newtab", "60x50"): {"p99": 1.0}}
        fails = tab_perf.check_render(best, BUDGETS)
        self.assertIn("no budget", fails[0])

    def test_best_of_keeps_the_run_with_the_lowest_p99(self):
        runs = [
            {("render", "git", "60x50"): {"p99": 500.0, "p50": 1.0, "max": 9.0, "allocs": 1.0}},
            {("render", "git", "60x50"): {"p99": 150.0, "p50": 2.0, "max": 9.0, "allocs": 1.0}},
        ]
        self.assertEqual(tab_perf.best_of(runs)[("render", "git", "60x50")]["p99"], 150.0)


class IdleBudgetTests(unittest.TestCase):
    def test_cpu_and_frames_are_checked(self):
        ok = {"tab": "git", "cpu_percent": 1.2, "frames_per_s": 1.0}
        self.assertEqual(tab_perf.check_idle([ok], IDLE), [])
        hot = {"tab": "git", "cpu_percent": 1.6, "frames_per_s": 1.0}
        self.assertEqual(len(tab_perf.check_idle([hot], IDLE)), 1)
        busy = {"tab": "git", "cpu_percent": 0.1, "frames_per_s": 3.0}
        self.assertIn("cap", tab_perf.check_idle([busy], IDLE)[0])


class TraceTests(unittest.TestCase):
    def test_counts_draws_waits_and_applies_after_the_offset(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "trace"
            path.write_text(
                "   100 wait 5us returned 0 messages\n"  # before the window
            )
            start = path.stat().st_size
            with open(path, "a") as f:
                f.write("   200 wait 50us returned 2 messages\n")
                f.write("   210 apply term 7us\n")
                f.write("   220 draw 1200us\n")
                f.write("   400 wait 90us returned 0 messages\n")
            win = tab_perf.trace_window(path, start)
        self.assertEqual(win, {"frames": 1, "draw_us": 1200, "waits": 2, "returned": 2, "applies": 1})


class TooBusy(unittest.TestCase):
    def test_a_load_above_the_limit_is_too_busy(self):
        self.assertTrue(tab_perf.too_busy(18.0, tab_perf.RENDER_MAX_LOAD))
        self.assertFalse(tab_perf.too_busy(3.0, tab_perf.RENDER_MAX_LOAD))
        self.assertFalse(tab_perf.too_busy(tab_perf.RENDER_MAX_LOAD, tab_perf.RENDER_MAX_LOAD))

    def test_a_runner_waits_for_its_own_build_to_leave_the_load(self):
        loads = iter([7.0, 6.0, 5.0, 3.9, 3.9])
        slept = []
        self.assertEqual(tab_perf.settled_load(4.0, runner=True, load=lambda: next(loads), sleep=slept.append), 3.9)
        self.assertEqual(slept, [5, 5, 5])

    def test_a_runner_that_stays_busy_gives_its_load_after_the_wait(self):
        slept = []
        self.assertEqual(tab_perf.settled_load(4.0, runner=True, load=lambda: 9.0, sleep=slept.append, wait_s=20), 9.0)
        self.assertEqual(len(slept), 4)

    def test_another_machine_does_not_wait(self):
        self.assertEqual(tab_perf.settled_load(4.0, runner=False, load=lambda: 9.0, sleep=self.fail), 9.0)


LAZY_BUDGETS = {
    "idle_wakeups_per_s_max": 8.0,
    "idle_redraws_per_s_max": 0.1,
    "rss_mib_max": 60.0,
    "hidden_side_redraws_per_s_max": 0.2,
}


class LazyTests(unittest.TestCase):
    def test_idle_wakeups_and_redraws_within_their_budgets_pass(self):
        ok = {"wakeups_per_s": 2.1, "redraws_per_s": 0.05}
        self.assertEqual(tab_perf.check_lazy_idle(ok, LAZY_BUDGETS), [])

    def test_idle_wakeups_over_budget_fail_and_name_them(self):
        fails = tab_perf.check_lazy_idle({"wakeups_per_s": 9.0, "redraws_per_s": 0.0}, LAZY_BUDGETS)
        self.assertEqual(len(fails), 1)
        self.assertIn("wakeups/s", fails[0])

    def test_idle_redraws_over_budget_fail(self):
        fails = tab_perf.check_lazy_idle({"wakeups_per_s": 1.0, "redraws_per_s": 0.5}, LAZY_BUDGETS)
        self.assertIn("redraws/s", fails[0])

    def test_rss_over_budget_fails(self):
        self.assertIn("RSS 61.0 MiB", tab_perf.check_lazy_rss({"rss_mib": 61.0}, LAZY_BUDGETS)[0])
        self.assertEqual(tab_perf.check_lazy_rss({"rss_mib": 50.0}, LAZY_BUDGETS), [])

    def test_hidden_tabs_count_the_side_views_but_not_the_status_line(self):
        hidden_quiet = {"tab": "rail", "sources_per_s": {"running": 10.0, "transcript": 0.1, "agents": 0.05}}
        self.assertEqual(tab_perf.check_lazy_working([hidden_quiet], LAZY_BUDGETS), [])
        hidden_busy = {"tab": "git", "sources_per_s": {"agents": 12.7, "jobs": 1.4, "running": 0.2}}
        fails = tab_perf.check_lazy_working([hidden_busy], LAZY_BUDGETS)
        self.assertEqual(len(fails), 1)
        self.assertIn("hidden git", fails[0])

    def test_a_shown_view_is_not_a_hidden_check(self):
        shown = {"tab": "agents", "sources_per_s": {"agents": 12.7}}
        self.assertEqual(tab_perf.check_lazy_working([shown], LAZY_BUDGETS), [])

    def test_ctx_switches_and_rss_are_read_from_proc(self):
        time.sleep(0.001)  # gives up the CPU: a young process may not have been switched out yet
        self.assertGreater(tab_perf.ctx_switches(os.getpid()), 0)
        self.assertGreater(tab_perf.rss_mib(os.getpid()), 0.0)

    def test_redraw_sources_count_each_named_source(self):
        with tempfile.TemporaryDirectory() as tmp:
            trace = Path(tmp) / "input.trace"
            trace.write_text("100 redraw agents,running\n200 wait 5us returned 0 messages until agents\n"
                             "300 redraw running\n")
            counts = tab_perf.redraw_sources(trace, 0)
            self.assertEqual(counts["agents"], 1)
            self.assertEqual(counts["running"], 2)


STAND_IN_CARGO = """#!/bin/sh
echo "$*" >> "$CARGO_TARGET_DIR/calls"
mkdir -p "$CARGO_TARGET_DIR/release"
printf '%s' "$NEW_APP" > "$CARGO_TARGET_DIR/release/spidair"
chmod +x "$CARGO_TARGET_DIR/release/spidair"
"""
SILENT_APP = "#!/bin/sh\nexec sleep 60\n"
# It draws one frame, then redraws for the running agents again and again: over every budget.
BUSY_APP = """#!/bin/sh
echo '1 draw 10us' >> "$SPIDAIR_INPUT_TRACE"
while sleep 0.01; do echo '2 redraw agents'; echo '3 draw 10us'; done >> "$SPIDAIR_INPUT_TRACE"
"""


class MeasuredBinaryTests(unittest.TestCase):
    """The checks on the real binary, with a stand-in cargo and an app that is a shell script."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.app = self.root / "target/release/spidair"
        self.program(self.app, SILENT_APP)  # the binary of an earlier commit
        self.program(self.root / "bin/cargo", STAND_IN_CARGO)
        env = {k: v for k, v in os.environ.items() if k != "TAB_PERF_BIN"}
        env |= {"CARGO_TARGET_DIR": str(self.root / "target"), "PATH": f"{self.root}/bin:{os.environ['PATH']}", "NEW_APP": BUSY_APP}
        patched = mock.patch.dict(os.environ, env, clear=True)
        patched.start()
        self.addCleanup(patched.stop)
        self.bench = tab_perf._tui_bench()
        tab_perf.measured_binary.cache_clear()

    def program(self, path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)

    def test_the_idle_checks_measure_this_source_and_not_an_older_binary(self):
        lazy = tab_perf.idle_lazy(self.bench, 0.3, self.root)
        self.assertEqual(len(tab_perf.check_lazy_idle(lazy, {**LAZY_BUDGETS, "idle_wakeups_per_s_max": 1e9})), 1)
        idle = tab_perf.idle_run(self.bench, "git", 0.3, self.root)
        self.assertIn("frames/s", " ".join(tab_perf.check_idle([idle], {**IDLE, "cpu_percent_max": 1e9})))
        calls = (self.root / "target/calls").read_text().splitlines()
        self.assertEqual(calls, ["build --release --locked -p spidair --features gemini"])

    def test_an_app_that_writes_no_trace_is_not_a_quiet_app(self):
        os.environ["NEW_APP"] = SILENT_APP
        for run in (lambda: tab_perf.idle_lazy(self.bench, 0.1, self.root), lambda: tab_perf.idle_run(self.bench, None, 0.1, self.root)):
            with self.assertRaisesRegex(SystemExit, "wrote no trace"):
                run()

    def test_a_named_binary_is_measured_as_it_is(self):
        named = self.root / "kept/spidair"
        os.environ["TAB_PERF_BIN"] = str(named)
        with self.assertRaisesRegex(SystemExit, "TAB_PERF_BIN"):
            tab_perf.measured_binary()
        self.program(named, SILENT_APP)
        self.assertEqual(tab_perf.measured_binary(), named)
        self.assertFalse((self.root / "target/calls").exists())


class HoldServerTests(unittest.TestCase):
    def test_the_lead_loads_the_dormant_subagent_tool_and_calls_it_once(self):
        server = tab_perf.HoldServer(0.0)
        self.addCleanup(server.close)

        def ask(body):
            request = urllib.request.Request(f"{server.url}/v1/messages", data=body.encode(), method="POST")
            with urllib.request.urlopen(request, timeout=10) as answer:
                return answer.read().decode()

        self.assertNotIn("tool_use", ask('{"messages": ["a title, no tools offered"]}'))
        lead = '{"tools": [{"name": "enable_tools"}, {"name": "use_tool"}]}'
        self.assertIn('"name": "enable_tools"', ask(lead))
        self.assertIsNone(server.child_started())
        call = ask(lead)
        self.assertIn('"name": "use_tool"', call)
        self.assertIn(tab_perf.WORK_MARK, call)
        self.assertIn("working", ask(f'{{"messages": ["{tab_perf.WORK_MARK}"]}}'))
        self.assertIsNotNone(server.child_started())
        self.assertNotIn("tool_use", ask(lead))


if __name__ == "__main__":
    unittest.main()
