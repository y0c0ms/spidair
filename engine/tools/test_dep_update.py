"""Unit tests of engine/tools/dep-update: the update policy (which bump is a major, how a requirement or a pin is
rewritten, what a card says, when a run is deferred). The tool has no compiled code: these run in gate.sh fast.
Run: python3 -m unittest discover -s tools -p test_dep_update.py   (from engine/)"""
import importlib.machinery
import importlib.util
import pathlib
import tempfile
import unittest
from unittest import mock

TOOL = pathlib.Path(__file__).resolve().parent / "dep-update"
_loader = importlib.machinery.SourceFileLoader("dep_update", str(TOOL))
_spec = importlib.util.spec_from_loader("dep_update", _loader)
du = importlib.util.module_from_spec(_spec)
_loader.exec_module(du)


class MajorTest(unittest.TestCase):
    def test_a_one_point_x_bump_is_a_major_and_a_patch_is_not(self):
        self.assertTrue(du.is_major("1.3.0", "2.0.1"))
        self.assertFalse(du.is_major("^1.0.219", "1.0.230"))

    def test_for_0_x_the_minor_is_the_breaking_part(self):
        self.assertTrue(du.is_major("0.43", "0.44.0"))
        self.assertFalse(du.is_major("0.43", "0.43.2"))
        self.assertTrue(du.is_major("^0.3.4", "0.4.3"))

    def test_an_unread_requirement_is_none_not_a_major(self):
        self.assertIsNone(du.is_major(">=1, <2", "2.0.0"))
        self.assertFalse(du.is_major("=0.58.0", "0.58.0"))


class RequirementTest(unittest.TestCase):
    def test_the_caret_metadata_reports_is_dropped_and_the_manifest_gets_the_new_requirement(self):
        with tempfile.TemporaryDirectory() as tmp:
            wt = pathlib.Path(tmp)
            (wt / "engine/crates/x").mkdir(parents=True)
            (wt / "engine/Cargo.toml").write_text('[workspace.dependencies]\ngetrandom = "0.3.4"\n'
                                                  'rusqlite = { version = "0.43", default-features = false }\n')
            (wt / "engine/crates/x/Cargo.toml").write_text('[target.\'cfg(windows)\'.dependencies]\n'
                                                           'windows-sys = { version = "0.61", features = ["x"] }\n')
            self.assertEqual(du.bump_requirement(wt, "getrandom", "^0.3.4", "0.4.4"), ["engine/Cargo.toml"])
            self.assertEqual(du.bump_requirement(wt, "rusqlite", "^0.43", "0.44.0"), ["engine/Cargo.toml"])
            self.assertEqual(du.bump_requirement(wt, "shlex", "^1.3.0", "2.0.1"), [])
            self.assertIn('getrandom = "0.4.4"', (wt / "engine/Cargo.toml").read_text())
            self.assertIn('version = "0.44"', (wt / "engine/Cargo.toml").read_text())


class LockedSpecTest(unittest.TestCase):
    LOCK = ('[[package]]\nname = "getrandom"\nversion = "0.2.17"\n[[package]]\nname = "getrandom"\nversion = "0.3.4"\n'
            '[[package]]\nname = "getrandom"\nversion = "0.4.3"\n[[package]]\nname = "shlex"\nversion = "1.3.0"\n')

    def test_a_crate_with_several_versions_is_named_by_the_version_of_its_requirement(self):
        self.assertEqual(du.locked_spec("getrandom", "^0.3.4", self.LOCK), "getrandom@0.3.4")
        self.assertEqual(du.locked_spec("shlex", "^1.3.0", self.LOCK), "shlex")


class ActionTest(unittest.TestCase):
    OLD = "a" * 40

    def test_a_pin_with_its_version_comment_is_found_and_a_sub_path_is_the_same_repo(self):
        with tempfile.TemporaryDirectory() as tmp:
            wf = pathlib.Path(tmp) / ".github/workflows"
            wf.mkdir(parents=True)
            (wf / "ci.yml").write_text(f"      - uses: actions/cache@{self.OLD} # v5.0.0\n"
                                       f"      - uses: github/codeql-action/init@{self.OLD} # v4.1.0\n"
                                       "      - uses: dtolnay/rust-toolchain@stable\n")
            pins = du.action_pins(pathlib.Path(tmp))
            self.assertEqual(pins, {"actions/cache": {"sha": self.OLD, "tag": "v5.0.0"},
                                    "github/codeql-action": {"sha": self.OLD, "tag": "v4.1.0"}})
            changed = du.rewrite_action(pathlib.Path(tmp), "actions/cache", pins["actions/cache"], "b" * 40, "v6.1.0")
            self.assertEqual(changed, [".github/workflows/ci.yml"])
            self.assertIn(f"actions/cache@{'b' * 40} # v6.1.0", (wf / "ci.yml").read_text())
            self.assertIn(f"github/codeql-action/init@{self.OLD} # v4.1.0", (wf / "ci.yml").read_text())

    def test_the_major_of_a_tag(self):
        self.assertEqual(du.tag_major("v2.91.5"), du.tag_major("v2.90.19"))
        self.assertNotEqual(du.tag_major("v6.1.0"), du.tag_major("v5.0.0"))


class LockTest(unittest.TestCase):
    def test_a_changed_version_set_is_listed_once_per_crate(self):
        old = du.lock_versions('[[package]]\nname = "a"\nversion = "1.0.0"\n[[package]]\nname = "b"\nversion = "2.0.0"\n')
        new = du.lock_versions('[[package]]\nname = "a"\nversion = "1.0.1"\n[[package]]\nname = "b"\nversion = "2.0.0"\n')
        self.assertEqual(du.lock_changes(old, new), [("a", "1.0.0", "1.0.1")])


class CardTest(unittest.TestCase):
    def test_a_card_has_the_status_line_the_board_reads_and_a_history_line(self):
        text = du.card_text("proposed", "Update shlex to 2.0.1", "shlex 1.3.0 -> 2.0.1", "deps/major-shlex-2.0.1",
                            "2026-12-20-0105", ["## Diff"], "created in proposed by dep-update")
        lines = text.splitlines()
        self.assertEqual(lines[0], "# Update shlex to 2.0.1")
        self.assertIn("status: proposed", lines)
        self.assertIn("summary: shlex 1.3.0 -> 2.0.1", lines)
        self.assertIn("## History", lines)
        self.assertIn("- 2026-12-20-0105 claude (dep-update): created in proposed by dep-update", lines)

    def test_an_open_advisory_gets_one_needs_you_card_and_no_second_one(self):
        adv = [{"id": "RUSTSEC-2026-0001", "title": "t", "url": "u", "crate": "c", "version": "1.0.0", "patched": []}]
        state = {}
        first = du.advisory_cards(adv, "2026-12-20-0105", "2026-12-20", "deps/compatible-2026-12-20", state)
        second = du.advisory_cards(adv, "2026-12-20-0205", "2026-12-20", "deps/compatible-2026-12-20", state)
        self.assertEqual(len(first), 1)
        self.assertIn("status: needs-you", first[0][1])
        self.assertEqual(second, [])


class HostTest(unittest.TestCase):
    def test_a_forced_host_is_used(self):
        # Unforced, this would answer "node".
        with mock.patch.dict(du.os.environ, {"DEP_UPDATE_BUILD_HOST": "local"}), \
                mock.patch.object(du, "operator_present", return_value=True), mock.patch.object(du, "node_up", return_value=True):
            self.assertEqual(du.build_host(), "local")

    def test_the_operator_here_and_the_node_down_defers_the_run(self):
        with mock.patch.dict(du.os.environ, {}, clear=False), \
                mock.patch.object(du, "operator_present", return_value=True), mock.patch.object(du, "node_up", return_value=False):
            du.os.environ.pop("DEP_UPDATE_BUILD_HOST", None)
            with self.assertRaises(du.Deferred):
                du.build_host()

    def test_the_operator_away_builds_locally_under_the_locks(self):
        with mock.patch.dict(du.os.environ, {}, clear=False), mock.patch.object(du, "operator_present", return_value=False):
            du.os.environ.pop("DEP_UPDATE_BUILD_HOST", None)
            self.assertEqual(du.build_host(), "local")

    def test_a_build_takes_measure_quiet_then_build_lock(self):
        cmd = du.locked(["cargo", "build"])
        self.assertEqual(cmd[-2:], ["cargo", "build"])
        self.assertLess(cmd.index(str(du.LOCKS / "measure-quiet.lock")), cmd.index(str(du.LOCKS / "build.lock")))


class VerifyStepTest(unittest.TestCase):
    def test_every_verify_step_formats_for_the_msrv_argument(self):
        for name, template in du.VERIFY_STEPS:
            self.assertIsInstance(template.format(msrv="1.96"), str, name)

    def test_the_release_binary_is_read_from_the_cargo_target_dir(self):
        build = dict(du.VERIFY_STEPS)["build"]
        smoke = dict(du.VERIFY_STEPS)["smoke"]
        self.assertIn("$CARGO_TARGET_DIR/release/spidair", build)
        self.assertIn("$CARGO_TARGET_DIR/release/spidair", smoke)


class BudgetTest(unittest.TestCase):
    def steps(self, size, secs):
        return [{"name": "build", "status": "ok", "metrics": {"size_bytes": size, "build_seconds": secs}}]

    def test_a_binary_ten_percent_over_main_fails_and_under_passes(self):
        base = {"size_bytes": 1000, "build_seconds": 600}
        with mock.patch.object(du, "baseline", return_value=base), mock.patch.dict(du.os.environ, {}, clear=False):
            du.os.environ.pop("DEP_UPDATE_SIZE_CAP", None)
            self.assertEqual(du.budget_failures(self.steps(1100, 600), "local", "1.96", None, {}), [])
            self.assertEqual(len(du.budget_failures(self.steps(1101, 600), "local", "1.96", None, {})), 1)
            self.assertEqual(len(du.budget_failures(self.steps(1000, 661), "local", "1.96", None, {})), 1)

    def test_the_hard_cap_fails_even_within_the_ten_percent(self):
        base = {"size_bytes": 1000, "build_seconds": 600}
        with mock.patch.object(du, "baseline", return_value=base), mock.patch.dict(du.os.environ, {"DEP_UPDATE_SIZE_CAP": "900"}):
            self.assertTrue(du.budget_failures(self.steps(950, 600), "local", "1.96", None, {}))


if __name__ == "__main__":
    unittest.main()
