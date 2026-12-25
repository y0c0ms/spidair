"""Tests for engine/tools/port-gaps.py: the marker scan, the catalog's Rust status, the Pi beta headers, and the gate check
(--check) that fails when DECISIONS.md's Port gaps table is stale."""

import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TOOLS = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("port_gaps", TOOLS / "port-gaps.py")
port_gaps = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(port_gaps)

CATALOG = {
    "feature": [
        {"name": "Threads", "pi": "THREADS_BETA", "rust": "message threads", "impact": "(inferred, confirm) threads"},
        {"name": "Strict", "pi": "supportsStrictTools", "rust": "StrictOpts", "impact": ""},
        {"name": "Grammar", "pi": "grammarFlag", "rust": "grammar_tools", "impact": "(inferred, confirm) grammar"},
    ]
}

PI_FILES = {
    "pi-ai/dist/api/anthropic.js": 'const THREADS_BETA = "message-threads-2026-08-12";\n'
    'const OLD_BETA = "inline-tools-2026-09-15";\n'
    "const supportsStrictTools = compat.supportsStrictTools;\n",
    "pi-ai/dist/api/grammar.js": "const grammarFlag = 1;\n",
    "pi-ai/dist/bundle/chunk.js": 'const X = "bundle-only-2026-01-01";\n',
    "pi-ai/dist/api/map.js.map": '"map-only-2026-01-01"\n',
}

RUST_FILES = {
    "engine/crates/spidair-x/src/lib.rs": "\n".join(
        [
            "//! Not ported (yet): message threads for the Anthropic provider.",
            "/// as Pi does, this one is parity and is not a gap.",
            "/// Pi does the same thing here.",
            "    \"// TODO(port): inside a string literal\",",
            "// TODO(port): a real marker",
            "/// the `TODO(port)` lines are counted by the tool.",
            "fn strict() { StrictOpts::new(); }",
            "// grammar_tools: unlike Pi, the engine has none",
            "",
        ]
    ),
    "engine/crates/spidair-x/tests/it/t.rs": "// Not ported: a test file is not scanned\n",
}


def write_tree(base, files):
    for rel, text in files.items():
        path = base / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")


class Fixture(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        base = Path(self._tmp.name)
        self.root = base / "repo"
        self.pi = base / "pi" / "@earendil-works"
        write_tree(self.root, RUST_FILES)
        write_tree(self.pi, PI_FILES)
        for name in ("pi-ai", "pi-coding-agent"):
            write_tree(self.pi, {f"{name}/package.json": json.dumps({"version": "9.9.9"})})
        self.decisions = self.root / "DECISIONS.md"
        self.decisions.write_text(
            "# Decisions\n\n## Port gaps\n\n"
            f"{port_gaps.BEGIN}\nstale\n{port_gaps.END}\n\nTrailing text stays.\n",
            encoding="utf-8",
        )

    def tearDown(self):
        self._tmp.cleanup()

    def rows(self):
        return port_gaps.rows(self.root, self.pi, CATALOG)

    def run_main(self, *argv):
        out = io.StringIO()
        env = {"PORT_GAPS_PI_ROOT": str(self.pi)}
        with (
            mock.patch.dict(os.environ, env),
            mock.patch.object(port_gaps, "ROOT", self.root),
            mock.patch.object(port_gaps, "DECISIONS", self.decisions),
            contextlib.redirect_stdout(out),
        ):
            code = port_gaps.main(list(argv))
        return code, out.getvalue()


class MarkerScan(Fixture):
    def test_scan_takes_comment_markers_and_skips_strings_tests_and_parity_notes(self):
        found = {(loc, status) for loc, status, _ in port_gaps.markers(self.root)}
        self.assertEqual(
            found,
            {
                ("engine/crates/spidair-x/src/lib.rs:1", "not ported (marker)"),
                ("engine/crates/spidair-x/src/lib.rs:3", "differs (marker)"),
                ("engine/crates/spidair-x/src/lib.rs:5", "not ported (marker)"),
                ("engine/crates/spidair-x/src/lib.rs:8", "differs (marker)"),
            },
        )

    def test_a_pi_does_marker_is_a_difference_and_as_pi_does_is_not(self):
        texts = {loc: text for loc, _, text in port_gaps.markers(self.root)}
        self.assertNotIn("lib.rs:2", " ".join(texts))  # "as Pi does" is parity
        self.assertEqual(texts["engine/crates/spidair-x/src/lib.rs:3"], "Pi does the same thing here.")


class CatalogRows(Fixture):
    def test_a_feature_in_code_is_ported_and_not_listed(self):
        names = [row[0] for row in self.rows()]
        self.assertNotIn("Strict", names)

    def test_a_feature_named_only_in_a_comment_is_not_ported_at_the_comment(self):
        row = next(r for r in self.rows() if r[0] == "Threads")
        self.assertEqual(row[1], "pi-ai/dist/api/anthropic.js:1")
        self.assertEqual(
            row[2:4],
            ("not ported", 'engine/crates/spidair-x/src/lib.rs (marker: "Not ported (yet): message threads for the Anthropic provider.")'),
        )

    def test_a_feature_named_nowhere_in_the_engine_is_absent(self):
        row = next(r for r in self.rows() if r[0] == "Grammar")
        self.assertEqual(
            row[1:4],
            ("pi-ai/dist/api/grammar.js:1", "not ported", 'engine/crates/spidair-x/src/lib.rs (marker: "grammar_tools: unlike Pi, the engine has none")'),
        )

    def test_a_marker_that_a_feature_cites_is_not_repeated(self):
        impacts = [row[4] for row in self.rows()]
        self.assertEqual(impacts.count("Not ported (yet): message threads for the Anthropic provider."), 0)

    def test_a_missing_pi_feature_says_so(self):
        catalog = {"feature": [{"name": "Gone", "pi": "nothing here", "rust": "zzz", "impact": "x"}]}
        row = port_gaps.rows(self.root, self.pi, catalog)[0]
        self.assertEqual(row[1], "not in the Pi bundle")


class BetaHeaders(Fixture):
    def test_a_pi_beta_header_the_engine_lacks_is_listed_and_a_present_one_is_not(self):
        rows = {row[0]: row for row in self.rows()}
        self.assertIn("Pi beta header `message-threads-2026-08-12`", rows)
        self.assertEqual(rows["Pi beta header `message-threads-2026-08-12`"][1], "pi-ai/dist/api/anthropic.js:1")
        self.assertIn("Pi beta header `inline-tools-2026-09-15`", rows)  # the fixture engine has no such string
        self.assertNotIn("Pi beta header `bundle-only-2026-01-01`", rows)  # bundle copies are not read
        self.assertNotIn("Pi beta header `map-only-2026-01-01`", rows)  # source maps are not read


class Gate(Fixture):
    def test_check_fails_on_a_stale_table_and_write_makes_it_pass(self):
        code, out = self.run_main("--check")
        self.assertEqual(code, 1)
        self.assertIn("is stale", out)
        code, _ = self.run_main("--write")
        self.assertEqual(code, 0)
        code, out = self.run_main("--check")
        self.assertEqual((code, out.strip()), (0, "port-gaps: the Port gaps table is current"))

    def test_check_passes_when_an_engine_line_moves_above_a_marker(self):
        self.run_main("--write")
        src = self.root / "engine/crates/spidair-x/src/lib.rs"
        src.write_text("// a new line above\n" + src.read_text(encoding="utf-8"), encoding="utf-8")
        code, out = self.run_main("--check")
        self.assertEqual((code, out.strip()), (0, "port-gaps: the Port gaps table is current"))

    def test_check_fails_when_a_marker_text_changes(self):
        self.run_main("--write")
        src = self.root / "engine/crates/spidair-x/src/lib.rs"
        src.write_text(src.read_text(encoding="utf-8").replace("message threads", "message thread"), encoding="utf-8")
        code, _ = self.run_main("--check")
        self.assertEqual(code, 1)

    def test_write_replaces_only_the_block_between_the_markers(self):
        self.run_main("--write")
        text = self.decisions.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("# Decisions\n\n## Port gaps\n\n<!-- port-gaps:begin -->"))
        self.assertTrue(text.endswith("<!-- port-gaps:end -->\n\nTrailing text stays.\n"))
        self.assertIn("| Pi beta header `message-threads-2026-08-12`", text)

    def test_check_skips_without_a_pi_bundle(self):
        code, out, _ = self.run_check_without_bundle()
        self.assertEqual(code, 0)
        self.assertTrue(out.startswith("SKIPPED: no Pi bundle"))

    def test_check_fails_without_a_pi_bundle_under_ci_or_when_required(self):
        for env in ({"CI": "true"}, {"PORT_GAPS_REQUIRE": "1"}):
            with self.subTest(env=env):
                code, out, err = self.run_check_without_bundle(**env)
                self.assertEqual(code, 1)
                self.assertEqual(out, "")
                self.assertIn("needs it", err)

    def test_ci_values_other_than_true_and_required_values_other_than_1_still_skip(self):
        for env in ({"CI": "1"}, {"PORT_GAPS_REQUIRE": "0"}):
            with self.subTest(env=env):
                code, out, _ = self.run_check_without_bundle(**env)
                self.assertEqual(code, 0)
                self.assertTrue(out.startswith("SKIPPED"))

    def run_check_without_bundle(self, **env):
        """--check with no Pi bundle; CI and PORT_GAPS_REQUIRE are unset unless `env` sets them."""
        base = {k: v for k, v in os.environ.items() if k not in ("CI", "PORT_GAPS_REQUIRE")}
        base["PORT_GAPS_PI_ROOT"] = str(self.root / "nope")
        base.update(env)
        out, err = io.StringIO(), io.StringIO()
        with (
            mock.patch.dict(os.environ, base, clear=True),
            mock.patch.object(port_gaps, "ROOT", self.root),
            contextlib.redirect_stdout(out),
            contextlib.redirect_stderr(err),
        ):
            code = port_gaps.main(["--check"])
        return code, out.getvalue(), err.getvalue()

    def test_the_table_names_the_pi_version_and_no_machine_path(self):
        self.run_main("--write")
        text = self.decisions.read_text(encoding="utf-8")
        self.assertIn("pi-ai 9.9.9, pi-coding-agent 9.9.9", text)
        self.assertNotIn(str(self.pi), text)

    def test_a_decisions_file_without_the_markers_is_an_error(self):
        self.decisions.write_text("# no markers\n", encoding="utf-8")
        with self.assertRaises(SystemExit):
            self.run_main("--check")


class OpenAIResponsesRow(Fixture):
    """The openai-responses row: its Pi line is named, and only non-test Rust says the engine has the wire API."""

    def setUp(self):
        super().setUp()
        write_tree(self.pi, {"pi-ai/dist/api/openai-responses.js": "import x;\nFixed reasoning.effort while configuration_update items.\n"})
        self.catalog = {
            "feature": [
                {
                    "name": "OpenAI Responses API",
                    "pi": "Fixed reasoning.effort while configuration_update",
                    "rust": "openai-responses",
                    "impact": "in progress on engine/openai-responses",
                }
            ]
        }

    def rows(self):
        return port_gaps.rows(self.root, self.pi, self.catalog)

    def test_a_test_module_mention_does_not_make_the_wire_api_ported(self):
        write_tree(
            self.root,
            {"engine/crates/spidair-provider/src/convert.rs": '#[cfg(test)]\nmod tests {\n    const API: &str = "openai-responses";\n}\n'},
        )
        self.assertIn(
            ("OpenAI Responses API", "pi-ai/dist/api/openai-responses.js:2", "absent", "-", "in progress on engine/openai-responses"),
            self.rows(),
        )

    def test_a_code_mention_makes_it_ported_and_drops_the_row(self):
        write_tree(self.root, {"engine/crates/spidair-provider/src/openai_responses.rs": 'pub const API: &str = "openai-responses";\n'})
        self.assertNotIn("OpenAI Responses API", [row[0] for row in self.rows()])


class TestModuleScan(unittest.TestCase):
    def test_a_cfg_test_module_is_blanked_and_the_line_count_kept(self):
        text = "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nfn b() {}\n"
        self.assertEqual(port_gaps.without_test_modules(text).splitlines(), ["fn a() {}", "", "", "", "", "fn b() {}"])

    def test_a_nested_test_module_ends_at_its_own_closing_brace(self):
        text = "mod outer {\n    #[cfg(test)]\n    #[allow(dead_code)]\n    mod tests {\n        fn t() {}\n    }\n    fn after() {}\n}\n"
        self.assertEqual(
            port_gaps.without_test_modules(text).splitlines(),
            ["mod outer {", "", "", "", "", "", "    fn after() {}", "}"],
        )

    def test_a_cfg_test_on_a_single_item_is_kept(self):
        text = "#[cfg(test)]\nuse helpers::x;\nfn b() {}\n"
        self.assertEqual(port_gaps.without_test_modules(text), text.rstrip("\n"))


class CommittedTable(unittest.TestCase):
    def test_the_committed_port_gaps_table_is_current(self):
        if not port_gaps.DECISIONS.is_file():
            self.skipTest("no DECISIONS.md (the public copy)")
        pi = Path(os.environ.get("PORT_GAPS_PI_ROOT") or port_gaps.DEFAULT_PI_ROOT)
        if not (pi / "pi-ai" / "dist").is_dir():
            self.skipTest(f"no Pi bundle at {pi}")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = port_gaps.main(["--check"])
        self.assertEqual(code, 0, out.getvalue())


if __name__ == "__main__":
    unittest.main()
