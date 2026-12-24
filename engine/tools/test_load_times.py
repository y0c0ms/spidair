"""Tests of tools/load-times.py: what it calls complete, the copy of a session, and the table. No binary is run."""

import importlib.util
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path

_spec = importlib.util.spec_from_file_location("load_times", Path(__file__).with_name("load-times.py"))
lt = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(lt)


class Complete(unittest.TestCase):
    def test_a_clock_or_a_spinner_is_no_change_and_new_text_is(self):
        seen = [(1.0, "reading… 0s"), (1.2, "reading… 1s"), (1.5, "⠋ a.rs"), (1.6, "⠙ a.rs"), (9.0, "⠹ a.rs")]
        self.assertEqual(lt.last_change(seen, "empty"), 1.5)
        self.assertEqual(lt.last_change(seen[1:2], "reading… 7s"), None)


    def test_the_longest_still_moment_counts_every_character_and_the_wait_at_the_end(self):
        seen = [(0.1, "0.1 s"), (0.2, "0.2 s"), (0.3, "0.2 s"), (0.9, "prompt"), (5.0, "later")]
        still = lt.stillness(seen, 0.0, 1.0)
        self.assertAlmostEqual(still["still"], 700)
        self.assertEqual(still["late"], 4)


class Sessions(unittest.TestCase):
    def test_the_copy_belongs_to_the_project_and_keeps_every_entry(self):
        with tempfile.TemporaryDirectory() as d:
            src, dst = Path(d, "a.jsonl"), Path(d, "b.jsonl")
            lt.small_session(src, "/somewhere/else")
            before = src.read_bytes()
            lt.rehome(src, dst, "/the/project")
            self.assertEqual(src.read_bytes(), before, "the source is only read")
            a, b = (p.read_text().splitlines() for p in (src, dst))
            self.assertEqual(json.loads(b[0])["cwd"], "/the/project")
            self.assertEqual(a[1:], b[1:])


class Table(unittest.TestCase):
    def test_it_gives_the_median_of_each_build_and_a_dash_for_what_was_not_measured(self):
        bench = lt.Bench.__new__(lt.Bench)
        bench.rows = {}
        for app, times in (("old", (3.0, 1.0, 2.0)), ("new", (0.5,))):
            for t in times:
                bench.record(app, "start, small, warm", {"usable": t, "disk": None})
        bench.record("new", "a key, small", {"first": 0.001})
        out = StringIO()
        with redirect_stdout(out):
            bench.report()
        rows = [[c.strip() for c in line.strip("|").split("|")] for line in out.getvalue().splitlines()]
        head = rows[0]
        usable = head.index("usable s")
        self.assertEqual([r[usable] for r in rows[2:]], ["2.00", "0.50", "-"])


if __name__ == "__main__":
    unittest.main()
