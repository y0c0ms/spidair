"""Tests for engine/tools/design-index.py: the Design index rows, the lint of its design docs and code paths, and the change
record check (a touched feature must cite its design doc; a contradiction needs the operator's approval in the index)."""

import contextlib
import importlib.util
import io
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("design_index", TOOLS / "design-index.py")
design_index = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(design_index)

HEADER = "| feature | what we want | design doc | code | status | must not change without operator approval |"
SEPARATOR = "|---|---|---|---|---|---|"


def index_text(rows, approvals=(), extra=""):
    lines = ["# Decisions", "", "## Operator rules", "", "Rule.", "", "## Design index", "", "Header rule.", "", HEADER]
    lines += [SEPARATOR, *rows, "", "### Approvals", "", *approvals, "", "### Decision log", "", "- not an approval", ""]
    lines += [extra, "## Port gaps", "", "table", ""]
    return "\n".join(lines)


ROW = (
    "| Side panel width | keys and divider set the width | `docs/engine/PANEL-VIEWS.md` "
    "| `engine/crates/spidair-tui/src/app/resize.rs`, `engine/crates/spidair/src/rail_prefs.rs` | done | 20 to 65 |"
)


class Rows(unittest.TestCase):
    def test_a_row_has_its_six_cells_and_its_code_paths(self):
        index, problems = design_index.rows(index_text([ROW]))
        self.assertEqual(problems, [])
        self.assertEqual(index[0].feature, "Side panel width")
        self.assertEqual(index[0].doc, "docs/engine/PANEL-VIEWS.md")
        self.assertEqual(
            index[0].code,
            ["engine/crates/spidair-tui/src/app/resize.rs", "engine/crates/spidair/src/rail_prefs.rs"],
        )

    def test_a_row_with_a_missing_cell_is_a_problem(self):
        index, problems = design_index.rows(index_text(["| only | two |"]))
        self.assertEqual(index, [])
        self.assertIn("row has 2 cells", problems[0])

    def test_the_header_must_name_the_six_columns(self):
        text = index_text([]).replace(HEADER, "| feature | want |")
        _, problems = design_index.rows(text)
        self.assertIn("must start with the header", problems[0])

    def test_approvals_are_read_only_under_the_approvals_heading(self):
        text = index_text([ROW], approvals=["- Side panel width: 2026-12-18-x.md approved by the operator"])
        self.assertEqual(
            design_index.approvals(text), ["- Side panel width: 2026-12-18-x.md approved by the operator"]
        )
        self.assertEqual(design_index.approvals(index_text([ROW])), [])


class Lint(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        (self.root / "docs/engine").mkdir(parents=True)
        (self.root / "docs/engine/PANEL-VIEWS.md").write_text("doc\n", encoding="utf-8")
        (self.root / "engine/crates/spidair-tui/src/app").mkdir(parents=True)
        (self.root / "engine/crates/spidair-tui/src/app/resize.rs").write_text("\n", encoding="utf-8")
        (self.root / "engine/crates/spidair/src").mkdir(parents=True)
        (self.root / "engine/crates/spidair/src/rail_prefs.rs").write_text("\n", encoding="utf-8")

    def tearDown(self):
        self._tmp.cleanup()

    def test_a_row_whose_design_doc_and_code_exist_is_clean(self):
        self.assertEqual(design_index.lint(index_text([ROW]), self.root), [])

    def test_a_missing_design_doc_is_reported(self):
        row = ROW.replace("docs/engine/PANEL-VIEWS.md", "docs/engine/GONE.md")
        problems = design_index.lint(index_text([row]), self.root)
        self.assertIn("design doc docs/engine/GONE.md does not exist", problems[0])

    def test_a_missing_code_path_is_reported(self):
        row = ROW.replace("rail_prefs.rs", "renamed.rs")
        problems = design_index.lint(index_text([row]), self.root)
        self.assertIn("code path engine/crates/spidair/src/renamed.rs does not exist", problems[0])

    def test_an_index_without_rows_is_reported(self):
        self.assertEqual(design_index.lint(index_text([]), self.root), ["the Design index has no rows"])


class CheckRecord(unittest.TestCase):
    def check(self, record, changed, approvals=()):
        text = index_text([ROW], approvals=approvals)
        return design_index.check_record(text, "2026-12-18-x.md", record, changed)

    def test_a_change_to_a_listed_feature_must_cite_its_design_doc(self):
        changed = ["engine/crates/spidair-tui/src/app/resize.rs"]
        problems, touched = self.check("## What changed\nresize\n", changed)
        self.assertEqual(touched, ["Side panel width"])
        self.assertIn("must cite its design doc docs/engine/PANEL-VIEWS.md", problems[0])

    def test_citing_the_design_doc_passes(self):
        changed = ["engine/crates/spidair-tui/src/app/resize.rs"]
        problems, _ = self.check("Design: docs/engine/PANEL-VIEWS.md, section 7.\n", changed)
        self.assertEqual(problems, [])

    def test_a_change_to_no_listed_path_needs_nothing(self):
        problems, touched = self.check("no citation\n", ["engine/crates/spidair/src/unrelated.rs"])
        self.assertEqual((problems, touched), ([], []))

    def test_a_contradiction_needs_the_operators_approval_in_the_index(self):
        record = "Contradicts: Side panel width\nDesign: docs/engine/PANEL-VIEWS.md\n"
        problems, _ = self.check(record, [])
        self.assertIn("the operator's approval must be recorded", problems[0])

    def test_an_approval_naming_the_record_passes(self):
        record = "Contradicts: Side panel width\nDesign: docs/engine/PANEL-VIEWS.md\n"
        approval = "- Side panel width: 2026-12-18-x.md, approved by the operator 2026-12-18"
        problems, _ = self.check(record, [], approvals=[approval])
        self.assertEqual(problems, [])

    def test_an_approval_for_another_record_does_not_count(self):
        record = "Contradicts: Side panel width\nDesign: docs/engine/PANEL-VIEWS.md\n"
        approval = "- Side panel width: 2026-12-01-other.md, approved by the operator"
        problems, _ = self.check(record, [], approvals=[approval])
        self.assertEqual(len(problems), 1)


class CommittedIndex(unittest.TestCase):
    def test_the_committed_design_index_lints_clean(self):
        if not design_index.DECISIONS.is_file():
            self.skipTest("no DECISIONS.md (the public copy)")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = design_index.main(["lint"])
        self.assertEqual(code, 0, out.getvalue())


if __name__ == "__main__":
    unittest.main()
