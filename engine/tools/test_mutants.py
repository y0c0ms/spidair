"""Tests for tools/mutants.py: the shard matrix, the exclusions' counts, the code Linux does not build, the summary of the
shards and the comparison with the baselines (no cargo needed).
Run: python3 -m unittest discover -s tools -p test_mutants.py
"""
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import mutants as m


def outcome(name, result, package="spidair-types"):
    return {"scenario": {"Mutant": {"name": name, "package": package, "file": name.split(":")[0]}}, "summary": result}


def shard(root, name, outcomes, status="complete"):
    directory = pathlib.Path(root) / name
    (directory / "mutants.out").mkdir(parents=True)
    (directory / "mutants.out" / "outcomes.json").write_text(json.dumps({"outcomes": [{"scenario": "Baseline", "summary": "Success"}, *outcomes]}))
    (directory / "status.txt").write_text(status + "\n")


class Plan(unittest.TestCase):
    NO_TESTS = ["--exclude", "**/tests/**", "--exclude", "crates/spidair-testkit/**"]

    def test_a_shard_holds_the_mutants_of_a_time_not_of_a_number(self):
        include, rows = m.matrix_of({"spidair-tui": 24, "spidair-types": 24, "spidair-voice": 0}, 600, 32)
        self.assertEqual(include, [{"crate": "spidair-tui", "shard": 0, "shards": 2}, {"crate": "spidair-tui", "shard": 1, "shards": 2},
                                   {"crate": "spidair-types", "shard": 0, "shards": 1}])
        self.assertEqual(rows[2], "| spidair-voice | 0 | 0 | - |")

    def test_a_large_run_takes_longer_shards_instead_of_more_runners(self):
        shards = m.shards_for({"spidair": 500, "spidair-types": 3}, 600, 24)
        self.assertLessEqual(sum(shards.values()), 24)
        self.assertGreaterEqual(shards["spidair"], 20)
        self.assertEqual(shards["spidair-types"], 1)

    def test_every_crate_with_mutants_has_a_shard_even_above_the_most_runners(self):
        self.assertEqual(m.shards_for({c: 1 for c in "abc"}, 600, 2), {"a": 1, "b": 1, "c": 1})

    def test_a_mutant_belongs_to_the_crate_of_its_folder(self):
        packages = {"crates/spidair-types": "spidair-types", "crates/ext/pdf": "ext-pdf"}
        groups = m.by_crate(["crates/ext/pdf/src/a.rs:1:1: x", "crates/spidair-types/src/b/c.rs:1:1: y"], packages)
        self.assertEqual({k: len(v) for k, v in groups.items()}, {"ext-pdf": 1, "spidair-types": 1})

    def test_a_crate_with_a_file_scope_is_mutated_only_there(self):
        baselines = {"spidair-tui": {"files": ["crates/spidair-tui/src/text.rs"]}, "spidair-types": {}}
        self.assertEqual(m.selection("spidair-tui", baselines), ["-p", "spidair-tui", "--file", "crates/spidair-tui/src/text.rs", *self.NO_TESTS])
        self.assertEqual(m.selection("spidair-types", baselines, None, "a\n\nb"), ["-p", "spidair-types", *self.NO_TESTS, "--re", "a", "--re", "b"])

    def test_the_crates_with_browser_code_are_mutated_with_it_compiled(self):
        for crate in ("spidair", "spidair-search"):
            self.assertEqual(m.selection(crate, {}, "/tmp/changed.diff")[-2:], ["--features", f"{crate}/gemini"])
        self.assertNotIn("--features", m.selection("spidair-types", {}, "/tmp/changed.diff"))

    def test_a_changed_lines_run_covers_every_crate_not_only_those_with_a_baseline(self):
        baselines = {"spidair-tui": {"files": ["crates/spidair-tui/src/text.rs"]}}
        self.assertEqual(m.selection(None, baselines, "/tmp/changed.diff")[:3], ["--workspace", "--in-diff", "/tmp/changed.diff"])
        self.assertNotIn("--file", m.selection("spidair-tui", baselines, "/tmp/changed.diff"))


class Exclusions(unittest.TestCase):
    CONFIG = "exclude_re = [\n    # why\n    'a\\.rs:.*in f$',  # 2\n    'b\\.rs:12:3: .*',\n    'gone\\.rs',  # 1\n]\nother = [\n  'x',  # 1\n]\n"

    def test_an_exclusion_that_hides_another_number_than_it_says_is_reported(self):
        entries = m.exclusions(self.CONFIG)
        self.assertEqual(entries, [(r"a\.rs:.*in f$", 2), (r"b\.rs:12:3: .*", None), (r"gone\.rs", 1)])
        problems = m.stale_exclusions(entries, ["a.rs:1:1: x in f", "a.rs:2:1: y in f", "a.rs:3:1: y in g", "b.rs:12:3: z"])
        self.assertEqual(problems, [r"`b\.rs:12:3: .*` does not say how many mutants it hides (it hides 1)", r"`gone\.rs` hides 0 mutants, not 1"])

    def test_every_exclusion_of_the_engine_says_how_many_mutants_it_hides(self):
        text = m.CONFIG.read_text()
        entries = m.exclusions(text)
        self.assertEqual(len(entries), sum(1 for line in text.splitlines() if line.strip().startswith("'")))
        self.assertEqual([p for p, count in entries if not count], [])


    def test_the_mutant_names_are_read_without_colour_where_ci_asks_for_it(self):
        with tempfile.TemporaryDirectory() as tools:
            cargo = pathlib.Path(tools) / "cargo"
            cargo.write_text('#!/bin/sh\n[ "$CARGO_TERM_COLOR" = never ] || printf "\\033[33m"\necho "crates/x.rs:1:1: replace f"\n')
            cargo.chmod(0o755)
            with mock.patch.dict(os.environ, {"PATH": f"{tools}{os.pathsep}{os.environ['PATH']}", "CARGO_TERM_COLOR": "always"}):
                if os.name == "posix":
                    self.assertEqual(m.list_mutants([]), ["crates/x.rs:1:1: replace f"])


class UnbuiltCode(unittest.TestCase):
    def lines(self, source):
        return sorted(m.unbuilt_lines(source)[0])

    def test_a_windows_function_is_left_out_and_its_unix_twin_is_not(self):
        source = '#[cfg(unix)]\nfn f() {\n    1\n}\n\n#[cfg(windows)]\nfn f() {\n    let s = "}";\n    2\n}\nfn g() {}\n'
        self.assertEqual(self.lines(source), [6, 7, 8, 9, 10])

    def test_a_windows_statement_ends_at_its_semicolon(self):
        self.assertEqual(self.lines("fn f() {\n    #[cfg(windows)]\n    call(a, {\n        b\n    });\n    other();\n}\n"), [2, 3, 4, 5])

    def test_a_branch_on_cfg_windows_is_left_out_but_not_its_else(self):
        self.assertEqual(self.lines("if cfg!(windows) {\n    a\n} else {\n    b\n}\n"), [1, 2, 3])

    def test_a_predicate_that_can_hold_on_linux_keeps_its_code(self):
        for predicate in ("unix", "not(windows)", 'feature = "gemini"', 'not(feature = "gemini")', 'any(windows, target_os = "linux")'):
            self.assertTrue(m.holds_on_linux(predicate), predicate)
        for predicate in ("windows", "not(unix)", 'target_os = "macos"', 'all(windows, feature = "x")', 'any(windows, target_os = "macos")'):
            self.assertFalse(m.holds_on_linux(predicate), predicate)

    def test_a_module_file_declared_for_windows_is_left_out_whole(self):
        with tempfile.TemporaryDirectory() as root:
            src = pathlib.Path(root) / "crates/x/src"
            (src / "win").mkdir(parents=True)
            (src / "lib.rs").write_text("#[cfg(windows)]\nmod win;\nmod all;\n")
            for name in ("win.rs", "win/deep.rs", "all.rs"):
                (src / name).write_text("fn f() {}\n")
            names = [f"crates/x/src/{n}:1:1: replace f with ()" for n in ("win.rs", "win/deep.rs", "all.rs")]
            self.assertEqual(m.split_unbuilt(names, pathlib.Path(root)), ([names[2]], names[:2]))


class Shards(unittest.TestCase):
    def test_no_shard_of_a_split_run_is_left_without_mutants(self):
        # cargo mutants slices by default: 300 mutants over 23 shards are slices of 14, and the last one is empty and reads as lost.
        argv = m.shard_command(["-p", "x"], "22", "23", "/tmp/o")
        self.assertEqual(argv[argv.index("--sharding") + 1], "round-robin")
        self.assertEqual(argv[argv.index("--shard") + 1], "22/23")

    def test_a_mutant_that_grows_without_end_is_killed_before_the_runner_is(self):
        argv = m.contained(["cargo", "mutants"], True)
        self.assertEqual(argv[-2:], ["cargo", "mutants"])
        self.assertIn("MemoryMax=11G", argv)
        self.assertIn("OOMPolicy=continue", argv)   # stop, the default, would end the whole run with the one test
        self.assertEqual(m.contained(["cargo"], False), ["cargo"])

    PLANNED = [{"crate": "spidair-types", "shard": k, "shards": 2} for k in range(2)]

    def test_the_programs_the_tests_of_spidair_start_are_built_before_its_shard(self):
        # A build of spidair alone makes neither; the gate's workspace build makes both (crates/spidair/tests/it: ui_tabs_e2e, mcp_e2e).
        self.assertEqual(m.helper_command("spidair"), ["cargo", "build", "--locked", "--bins", "-p", "spidair-pdf", "-p", "spidair-mcp"])
        self.assertIsNone(m.helper_command("spidair-agent"))
        with tempfile.TemporaryDirectory() as older:   # a branch from before the helpers
            self.assertIsNone(m.helper_command("spidair", pathlib.Path(older)))

    def test_the_tests_of_the_process_killer_run_in_a_pid_namespace_of_their_own(self):
        with tempfile.TemporaryDirectory() as scratch:
            runner = m.shard_environment("spidair-proctree", scratch).get("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER")
            self.assertNotIn("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER", m.shard_environment("spidair-tools", scratch))
            if sys.platform != "linux":
                return
            self.assertNotIn(" ", runner)   # cargo splits the variable at spaces
            # A machine that refuses a user namespace cannot show it; there the run fails at its first test instead of reaching outside.
            if subprocess.run(["unshare", "--user", "--map-current-user", "--pid", "--fork", "true"], capture_output=True).returncode == 0:
                said = subprocess.run([runner, "sh", "-c", "echo $$ $(ls -d /proc/[0-9]* | wc -l)"], capture_output=True, text=True, check=True)
                pid, seen = map(int, said.stdout.split())
                self.assertEqual(pid, 2)
                self.assertLess(seen, 8, "only the processes of the test are there")

    def test_a_shard_is_complete_only_when_every_mutant_has_an_outcome(self):
        done = {"total_mutants": 3, "caught": 1, "missed": 1, "unviable": 1}
        self.assertEqual(m.status_of(done, "success"), "complete")
        self.assertTrue(m.status_of({**done, "caught": 0}, "success").startswith("partial: 2 of 3"))
        self.assertTrue(m.status_of({"total_mutants": 0}, "success").startswith("partial: no mutants were tested"))
        self.assertTrue(m.status_of(None, "failure").startswith("partial"))

    def test_a_lost_shard_is_planned_again_and_its_second_attempt_counts(self):
        with tempfile.TemporaryDirectory() as root:
            shard(root, "mutants-spidair-types-0-a1", [outcome("a.rs:1:1: x", "CaughtMutant")])
            shard(root, "mutants-spidair-types-1-a1", [outcome("b.rs:1:1: y", "MissedMutant")], "partial: 1 of 9")
            self.assertEqual(m.lost_shards(self.PLANNED, root), [self.PLANNED[1]])
            _, scores, _ = m.summarize(self.PLANNED, root)
            self.assertEqual(scores[0]["shards_incomplete"], ["1/2"])
            shard(root, "mutants-spidair-types-1-a2", [outcome("b.rs:1:1: y", "CaughtMutant"), outcome("b.rs:2:1: z", "MissedMutant")])
            _, scores, missed = m.summarize(self.PLANNED, root)
            self.assertEqual((scores[0]["caught"], scores[0]["missed"], scores[0]["score"], scores[0]["shards_incomplete"]), (2, 1, 66.7, []))
            self.assertEqual(missed, ["# spidair-types: b.rs (1 missed)", "  b.rs:2:1: z"])

    def test_an_excluded_field_deletion_does_not_count_although_cargo_mutants_tests_it(self):
        gone, kept = "a.rs:3:9: delete field base_url from struct Model expression in f", "a.rs:4:9: delete field id from struct Model expression in f"
        with tempfile.TemporaryDirectory() as root:
            config = pathlib.Path(root) / "mutants.toml"
            config.write_text("exclude_re = [\n    'a\\.rs:.*delete field base_url .* in f$',  # 1\n]\n")
            shard(root, "mutants-spidair-types-0-a1", [outcome(gone, "MissedMutant"), outcome(kept, "CaughtMutant")])
            _, scores, missed = m.summarize(self.PLANNED[:1], root, "", lambda names: m.not_counted(names, pathlib.Path(root), config))
        self.assertEqual((scores[0]["caught"], scores[0]["missed"], missed), (1, 0, []))


class Compare(unittest.TestCase):
    def verdict(self, now, base, incomplete=()):
        scores = [{"crate": "c", "score": now, "missed": 4, "shards_incomplete": list(incomplete)}]
        return m.verdicts(scores, {"c": {"score": base}} if base is not None else {})

    def test_a_drop_below_the_baseline_fails_and_noise_does_not(self):
        self.assertEqual(self.verdict(97.2, 98.9)[1], ["c: FAIL: dropped more than 0.5 points (baseline 98.9, now 97.2, 4 survivors)"])
        self.assertEqual(self.verdict(98.4, 98.9)[1], [])
        self.assertIn("raise the baseline", self.verdict(99.4, 98.9)[0][0])

    def test_a_score_without_all_its_shards_fails(self):
        self.assertEqual(len(self.verdict(99.0, 98.9, ["0/10"])[1]), 1)

    def test_a_crate_without_a_baseline_says_what_to_store(self):
        rows, failures = self.verdict(91.0, None)
        self.assertEqual(failures, [])
        self.assertIn("store 91.0 in .github/mutants-baseline/c.json", rows[0])


class Workflow(unittest.TestCase):
    def test_an_artifact_holds_its_shards_folder_so_that_a_single_one_keeps_its_name(self):
        # The download action unpacks a single artifact without a folder of its name: a run of one shard was judged lost, and ran twice.
        workflows = m.ENGINE.parent / ".github" / "workflows"
        shard_file, run_file = (workflows / "mutants-shard.yml").read_text(), (workflows / "mutants.yml").read_text()
        self.assertIn("OUT: ${{ runner.temp }}/mutants/mutants-${{ inputs.crate }}-${{ inputs.shard }}-a${{ inputs.attempt }}\n", shard_file)
        self.assertRegex(shard_file, r"path: \$\{\{ runner.temp \}\}/mutants( |\n)")
        self.assertEqual(run_file.count("pattern: mutants-*"), run_file.count("merge-multiple: true"))
        self.assertIsNotNone(m.shard_key(pathlib.Path("shards/mutants-ext-pdf-0-a1")))

    def test_a_cancelled_run_ends_and_starts_no_shard_again(self):
        text = (m.ENGINE.parent / ".github" / "workflows" / "mutants.yml").read_text()
        conditions = [line.strip() for line in text.splitlines() if line.startswith("    if:")]
        self.assertGreaterEqual(len(conditions), 4)
        self.assertEqual([c for c in conditions if "always()" in c], [])


if __name__ == "__main__":
    unittest.main()
