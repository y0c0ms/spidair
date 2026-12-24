"""Steps of gate.sh with stand-ins for cargo, rustc and llvm-profdata: a step fails when what it reads was not made by this run."""
import json, os, pathlib, subprocess, tempfile, unittest

TOOLS = pathlib.Path(__file__).resolve().parent
GATE = (TOOLS / "gate.sh").read_text()

CARGO = """#!/usr/bin/env bash
case "$*" in
  "llvm-cov nextest"*)
    mkdir -p "$TARGET/llvm-cov-target"; echo raw > "$TARGET/llvm-cov-target/$RUN.profraw"
    [ "${FAILS:-}" != tests ] ;;
  "llvm-cov report"*)
    [ "${FAILS:-}" != report ] || { echo "the report failed" >&2; exit 1; }
    cp "$TARGET/report.json" "$TARGET/cov.json" ;;
  metadata*)
    [ "${FAILS:-}" != metadata ] || { echo "the manifest is broken" >&2; exit 101; }
    printf '%s' "$METADATA" ;;
  "tree -i rustls@"*)
    [ "${FAILS:-}" != tree ] || { echo "no network" >&2; exit 101; }
    v=${3#rustls@}; printf 'rustls v%s\\n├── rustls feature "%s"\\n' "$v" "$(cat "$TARGET/feature-$v")" ;;
  "tree -i rustls "*) echo "error: There are multiple rustls packages in your project" >&2; exit 101 ;;
  *) echo "unexpected: cargo $*" >&2; exit 2 ;;
esac
"""
# It writes down which raw files it was given: `merge ... -f LIST -o OUT`, then `merge -sparse -o OUT PART...`.
PROFDATA = """#!/usr/bin/env bash
while [ $# -gt 0 ]; do case "$1" in -f) cat "$2" >> "$TARGET/merged"; shift ;; -o) : > "$2"; shift ;; esac; shift; done
"""


class GateSteps(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.target = self.root / "target"
        self.target.mkdir()
        self.program("bin/cargo", CARGO)
        self.program("bin/rustc", f"#!/bin/sh\necho {self.root}/sysroot\n")
        self.program("sysroot/lib/rustlib/x/bin/llvm-profdata", PROFDATA)
        lines = {"lines": {"covered": 100, "count": 100}}
        self.report = json.dumps({"data": [{"files": [{"filename": "/w/engine/crates/spidair-text/src/lib.rs", "summary": lines}]}]})
        (self.target / "report.json").write_text(self.report)

    def program(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)

    def step(self, name, **env):
        """Runs one step function of gate.sh as the gate does (through `step`)."""
        functions = GATE[GATE.index("step() {"):GATE.index("changelog() {")] + GATE[GATE.index("pq_tls() {"):GATE.index("mutants() {")]
        script = f"set -euo pipefail\nLEVEL=fast\n{functions}\nstep {name} {name}\n"
        env = {"PATH": f"{self.root}/bin:{os.environ['PATH']}", "TARGET": str(self.target), "RUN": "run", **env}
        return subprocess.run(["bash", "-c", script], cwd=TOOLS.parent, env=env, capture_output=True, text=True)

    def test_coverage_is_ok_with_the_report_of_this_run(self):
        out = self.step("coverage")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("ok", out.stdout)

    def test_coverage_fails_when_the_report_fails_beside_an_old_report(self):
        (self.target / "cov.json").write_text(self.report)
        out = self.step("coverage", FAILS="report")
        self.assertEqual(out.returncode, 1, out.stdout)
        self.assertIn("the report failed", out.stdout)

    def test_coverage_counts_no_profile_of_an_earlier_run(self):
        self.assertEqual(self.step("coverage", RUN="first").returncode, 0)
        self.assertEqual(self.step("coverage", RUN="broken", FAILS="tests").returncode, 1)
        (self.target / "merged").unlink()
        out = self.step("coverage", RUN="last")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        merged = [pathlib.Path(line).name for line in (self.target / "merged").read_text().split()]
        self.assertEqual(merged, ["last.profraw"])

    def test_coverage_fails_when_the_profile_of_a_share_cannot_be_put_in_place(self):
        self.program("bin/fetch", "#!/bin/sh\nexit 0\n")  # says yes, and leaves no file
        out = self.step("coverage", COV_PART="1/2", COV_DIR=str(self.root / "cov"), COV_FETCH=str(self.root / "bin/fetch"))
        self.assertEqual(out.returncode, 1, out.stdout)

    def rustls(self, *features):
        versions = [f"0.{n}.0" for n in range(len(features))]
        for version, feature in zip(versions, features):
            (self.target / f"feature-{version}").write_text(feature)
        packages = [{"name": "rustls", "version": v} for v in versions] + [{"name": "serde", "version": "1.0.0"}]
        return json.dumps({"packages": packages})

    def test_pq_tls_checks_every_rustls_in_the_build(self):
        for features, code in ((["aws_lc_rs"], 0), (["ring"], 1), (["aws-lc-rs", "aws_lc_rs"], 0), (["aws_lc_rs", "ring"], 1), ([], 0)):
            with self.subTest(features=features):
                out = self.step("pq_tls", METADATA=self.rustls(*features))
                self.assertEqual(out.returncode, code, out.stdout + out.stderr)

    def test_pq_tls_fails_when_cargo_cannot_answer(self):
        for fails in ("metadata", "tree"):
            with self.subTest(fails=fails):
                out = self.step("pq_tls", METADATA=self.rustls("aws_lc_rs"), FAILS=fails)
                self.assertEqual(out.returncode, 1, out.stdout)


if __name__ == "__main__":
    unittest.main()
