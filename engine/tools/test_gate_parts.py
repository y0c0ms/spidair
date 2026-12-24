"""gate.sh's parts (GATE_PART, run as separate jobs by ci.yml) are together the whole full gate, each step once."""
import os, pathlib, re, subprocess, tempfile, unittest

TOOLS = pathlib.Path(__file__).resolve().parent
WORKFLOW = TOOLS.parents[1] / ".github/workflows/ci.yml"
PARTS = ("tests", "docs", "render", "idle")


def steps(part=None, level="full", **env):
    env = {**os.environ, "GATE_LIST": "1", "GATE_CI": "1", **env}
    env.pop("GATE_PART", None)
    if part:
        env["GATE_PART"] = part
    out = subprocess.run(["bash", str(TOOLS / "gate.sh"), level], env=env, capture_output=True, text=True)
    assert out.returncode == 0, out.stderr
    return [line for line in out.stdout.splitlines() if re.fullmatch(r"[a-z_-]+", line)]


class GateParts(unittest.TestCase):
    def test_the_parts_together_are_the_whole_gate_and_no_step_runs_twice(self):
        whole = steps()
        self.assertIn("coverage", whole)
        self.assertIn("doctest", whole)
        parts = [step for part in PARTS for step in steps(part)]
        self.assertEqual(sorted(parts), sorted(whole))

    def test_quick_is_part_of_the_whole_gate_and_compiles_nothing(self):
        quick = steps(level="quick")
        self.assertIn("budgets", quick)
        self.assertLessEqual(set(quick), set(steps("tests")))
        self.assertFalse({"coverage", "clippy", "doctest", "check-nogemini"} & set(quick))

    def test_ci_runs_every_part(self):
        self.assertEqual(sorted(re.findall(r"GATE_PART: (\w+)", WORKFLOW.read_text())), sorted(PARTS))

    def test_the_shares_of_the_tests_are_all_run(self):
        # ci.yml's matrix has every share of n that COV_PART counts, and every partition of the Windows tests (a comment: a docstring would
        # put the result on a line of its own, where the gate's proof check does not find it)
        text = WORKFLOW.read_text()
        shares, of = re.search(r"share: \[([\d, ]+)\]", text)[1], int(re.search(r"COV_PART: \$\{\{ matrix.share \}\}/(\d+)", text)[1])
        self.assertEqual([int(n) for n in shares.split(",")], list(range(1, of + 1)))
        parts, of = re.search(r"partition: \[([\d, ]+)\]", text)[1], int(re.search(r'--partition count:"\$PARTITION"/(\d+)', text)[1])
        self.assertEqual([int(n) for n in parts.split(",")], list(range(1, of + 1)))

    def test_forgejo_releases_nothing_on_a_tag(self):
        # The operator's decision of 2026-12-20 (a release is built, signed and published on GitHub), once undone by a merge.
        workflow = TOOLS.parents[1] / ".forgejo/workflows/release.yml"
        if not workflow.exists():
            self.skipTest("the public export has no Forgejo workflows")
        self.assertIsNone(re.search(r"^  push:", workflow.read_text(), re.M))

    def test_a_part_without_the_ci_jobs_is_refused(self):
        env = {**os.environ, "GATE_PART": "docs", "GATE_LIST": "1", "GATE_CI": "0"}
        out = subprocess.run(["bash", str(TOOLS / "gate.sh"), "full"], env=env, capture_output=True, text=True)
        self.assertEqual(out.returncode, 2, out.stdout)

    def test_the_tests_start_without_a_target_folder(self):
        # On GitHub the folder came with the build cache: with no cache the log could not be written and no test ran.
        text = (TOOLS / "gate.sh").read_text()
        head = text[text.index("coverage() {"):]
        head = head[:head.index("  if ! SPIDAIR_COVERAGE_RUN=1")]
        with tempfile.TemporaryDirectory() as tmp:
            target = pathlib.Path(tmp) / "engine/target"
            script = head + '  echo started > "$nlog"\n}\ncoverage\n'
            out = subprocess.run(["bash", "-uc", script], env={"PATH": os.environ["PATH"], "TARGET": str(target)}, capture_output=True, text=True)
            self.assertEqual((out.returncode, out.stderr), (0, ""))
            self.assertEqual((target / "cov-nextest.log").read_text(), "started\n")


if __name__ == "__main__":
    unittest.main()
