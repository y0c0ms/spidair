"""Unit tests of tools/tab-perf.py: the TABPERF parser, the budget checks and the trace reader (no cargo, no pty)."""

import importlib.util
import tempfile
import unittest
from pathlib import Path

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


if __name__ == "__main__":
    unittest.main()


class TooBusy(unittest.TestCase):
    def test_a_load_above_the_limit_is_too_busy(self):
        self.assertTrue(tab_perf.too_busy(18.0, tab_perf.RENDER_MAX_LOAD))
        self.assertFalse(tab_perf.too_busy(3.0, tab_perf.RENDER_MAX_LOAD))
        self.assertFalse(tab_perf.too_busy(tab_perf.RENDER_MAX_LOAD, tab_perf.RENDER_MAX_LOAD))
