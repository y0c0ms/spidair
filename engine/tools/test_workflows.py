"""The GitHub workflows, read as text (no YAML package on the runners): what actionlint cannot see, and the shell of single steps, run."""
import json, os, pathlib, re, shutil, subprocess, tempfile, textwrap, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"


def text(name):
    return (WORKFLOWS / f"{name}.yml").read_text()


def jobs(name):
    """{job id: its lines} of a workflow."""
    body = text(name).split("\njobs:\n", 1)[1]
    parts = re.split(r"^  ([\w-]+):\n", body, flags=re.M)
    return dict(zip(parts[1::2], parts[2::2]))


def permissions(job):
    """{scope: level} a job asks for."""
    block = re.search(r"^    permissions:\n((?:      .*\n)+)", job, re.M)
    return dict(re.findall(r"^      ([\w-]+): (\w+)", block[1], re.M)) if block else {}


def shell(job, step):
    """The `run: |` script of the step of `job` whose name starts with `step`."""
    part = next(p for p in job.split("\n      - ") if p.startswith(f"name: {step}"))
    return textwrap.dedent(re.search(r"^        run: \|\n((?:          .*\n|\n)+)", part + "\n", re.M)[1])


def bash(script, **env):
    # as GitHub runs a step with `shell: bash`
    return subprocess.run(["bash", "--noprofile", "--norc", "-eo", "pipefail", "-c", script], env={"PATH": os.environ["PATH"], **env},
                          capture_output=True, text=True)


class WindowsInstaller(unittest.TestCase):
    def test_the_release_installer_runs_on_windows_in_the_merge_gate(self):
        # gate.sh runs on Linux only: without this step the Windows half of install.sh is run by nobody (0.2.12 found it broken).
        job = jobs("ci")["windows-file-io"]
        self.assertIn("runs-on: windows-", job)
        self.assertIn("run: bash tools/test_install_windows.sh", job)
        self.assertIn("windows-file-io", jobs("ci")["required-checks"])


class Permissions(unittest.TestCase):
    def test_a_caller_grants_what_the_jobs_of_the_called_workflow_ask_for(self):
        # GitHub refuses the whole run before its first job otherwise: the release would not start.
        levels = ["none", "read", "write"]
        calls = 0
        for path in sorted(WORKFLOWS.glob("*.yml")):
            for caller, job in jobs(path.stem).items():
                called = re.search(r"^    uses: \./\.github/workflows/([\w-]+)\.yml", job, re.M)
                if not called:
                    continue
                calls += 1
                granted = permissions(job)
                for name, inner in jobs(called[1]).items():
                    for scope, level in permissions(inner).items():
                        with self.subTest(workflow=path.name, job=caller, calls=f"{called[1]}.yml", inner=name, scope=scope):
                            self.assertGreaterEqual(levels.index(granted.get(scope, "none")), levels.index(level))
        self.assertGreater(calls, 3)


class ArchiveSmoke(unittest.TestCase):
    def test_the_smoke_steps_find_and_ask_the_helpers_of_the_archive(self):
        job = jobs("archive")["smoke"]
        helpers = (("the PDF helper", "SPIDAIR_SMOKE_HELPER", "spidair-pdf", '{"id":1,"ok":false}'),
                   ("the voice helper", "SPIDAIR_SMOKE_VOICE_HELPER", "spidair-voice-io", '{"ev":"error","kind":"not_open"}'))
        with tempfile.TemporaryDirectory() as tmp:
            for step, variable, name, reply in helpers:
                helper = pathlib.Path(tmp, name)
                script = shell(job, step)
                with self.subTest(step=step):
                    self.assertIn(f"no {name} in the archive", bash(script, **{variable: str(helper)}).stderr)
                    helper.write_text(f"#!/bin/sh\ncat >/dev/null\necho '{reply}'\n")
                    helper.chmod(0o755)
                    for path in (str(helper), str(helper).replace("/", "\\")):  # Linux, and Windows' separators
                        out = bash(script, **{variable: path})
                        self.assertEqual((out.returncode, out.stderr), (0, ""), path)


class ShareProfile(unittest.TestCase):
    """cov-fetch.sh with stand-ins for gh and sleep."""

    def fetch(self, gh):
        with tempfile.TemporaryDirectory() as tmp:
            for name, body in (("gh", gh), ("sleep", 'echo x >> "$COV_DIR/slept"')):
                path = pathlib.Path(tmp, name)
                path.write_text(f"#!/usr/bin/env bash\n{body}\n")
                path.chmod(0o755)
            env = {"PATH": f"{tmp}:{os.environ['PATH']}", "COV_DIR": tmp, "GITHUB_RUN_ID": "1", "GITHUB_REPOSITORY": "o/r"}
            out = subprocess.run(["bash", str(ROOT / "engine/tools/cov-fetch.sh"), "2"], env=env, capture_output=True, text=True)
            slept = pathlib.Path(tmp, "slept")
            return out, len(slept.read_text().split()) if slept.exists() else 0

    @unittest.skipUnless(shutil.which("jq"), "the stand-in runs gh's --jq filter with jq")
    def test_a_failed_share_ends_the_wait_in_a_release_run_too(self):
        # GitHub puts the calling job's name before the name of a called job.
        for name in ("test (linux, gate.sh full, share 2 of 2)", "ci on the release commit / test (linux, gate.sh full, share 2 of 2)"):
            with self.subTest(name=name):
                listed = json.dumps({"jobs": [{"name": name, "status": "completed", "conclusion": "failure"}]})
                out, slept = self.fetch(f"[ $1 = api ] || exit 1\nwhile [ $1 != --jq ]; do shift; done\njq -r \"$2\" <<<'{listed}'")
                self.assertEqual((out.returncode, slept), (1, 0))
                self.assertIn("share 2 failed", out.stderr)

    def test_the_end_of_the_wait_says_what_gh_said(self):
        out, slept = self.fetch('echo "HTTP 403: Resource not accessible" >&2; exit 1')
        self.assertEqual((out.returncode, slept), (1, 150))
        self.assertIn("HTTP 403: Resource not accessible", out.stderr)


class WhatRuns(unittest.TestCase):
    def test_a_release_runs_every_job_whatever_the_tag_named_before(self):
        # A called workflow sees the caller's event, so a tag arrives as a push; a moved tag has a commit before it.
        script = shell(jobs("ci")["changes"], "did the change touch a path")
        with tempfile.TemporaryDirectory() as tmp:
            env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}

            def git(*args):
                return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", *args],
                                      cwd=tmp, env=env, check=True, capture_output=True, text=True).stdout.strip()

            git("init", "-q")
            git("commit", "-q", "--allow-empty", "-m", "the failed release")
            before = git("rev-parse", "HEAD")
            pathlib.Path(tmp, "README.md").write_text("docs\n")
            git("add", "README.md")
            git("commit", "-q", "-m", "docs only")
            for event, ref, engine in (("push", "refs/tags/v1.2.3", "true"), ("push", "refs/heads/main", "false"),
                                       ("push", "refs/heads/ci/merge", "true"), ("workflow_dispatch", "refs/heads/ci/merge", "true")):
                with self.subTest(event=event, ref=ref):
                    result = pathlib.Path(tmp, "output")
                    result.unlink(missing_ok=True)
                    out = bash(f"cd '{tmp}'\n{script}", EVENT_NAME=event, REF=ref, PUSH_BEFORE_SHA=before, PR_BASE_SHA="", MERGE_GROUP_BASE_SHA="",
                               HEAD_SHA=git("rev-parse", "HEAD"), RUNNER_TEMP=tmp, GITHUB_OUTPUT=str(result))
                    self.assertEqual(out.returncode, 0, out.stderr)
                    self.assertIn(f"engine={engine}\n", result.read_text())

    def test_ci_can_be_started_by_hand(self):
        # The merge step starts it that way when GitHub began no run for a push.
        self.assertRegex(text("ci").split("\njobs:\n")[0], r"(?m)^  workflow_dispatch:$")

    def test_every_fuzz_target_is_run(self):
        manifest = tomllib.loads((ROOT / "engine/fuzz/Cargo.toml").read_text())
        targets = sorted(b["name"] for b in manifest["bin"])
        copied = re.search(r"for t in ([\w ]+); do", shell(jobs("ci")["fuzz-smoke"], "build the targets"))[1].split()
        self.assertEqual(sorted(copied), targets)
        for name, job in (("ci", "fuzz-run"), ("nightly", "fuzz-long")):
            with self.subTest(workflow=name):
                listed = re.search(r"^        target: \[([\w, ]+)\]", jobs(name)[job], re.M)[1]
                self.assertEqual(sorted(listed.split(", ")), targets)
        for target in targets:
            self.assertTrue((ROOT / "engine/fuzz/seeds" / target).is_dir(), f"no seeds for {target}")

    def test_a_job_with_every_test_may_mount_the_dead_share(self):
        # start_hang_pty fails under CI when it cannot make a user namespace, which Ubuntu 24.04 refuses by default.
        whole = 0
        for path in sorted(WORKFLOWS.glob("*.yml")):
            for name, job in jobs(path.stem).items():
                part = re.search(r"GATE_PART: (\w+)", job)
                if "tools/gate.sh full" not in job or (part and part[1] != "tests"):
                    continue
                whole += 1
                with self.subTest(workflow=path.name, job=name):
                    allow = job.find("sysctl -w kernel.apparmor_restrict_unprivileged_userns=0")
                    self.assertTrue(0 <= allow < job.index("tools/gate.sh full"))
        self.assertEqual(whole, 2)


if __name__ == "__main__":
    unittest.main()
