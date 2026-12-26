"""The Node tests of term-shot (screenshots of a terminal program), run by the gate."""
import pathlib, re, subprocess, unittest

TERM_SHOT = pathlib.Path(__file__).resolve().parent / "term-shot"


def run(*command):
    return subprocess.run(command, cwd=TERM_SHOT, stdin=subprocess.DEVNULL, capture_output=True, text=True)


class TermShot(unittest.TestCase):
    def test_the_renderer_passes_its_node_tests(self):
        if not (TERM_SHOT / "node_modules/@xterm/headless/package.json").exists():
            install = run("npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
            self.assertEqual(install.returncode, 0, f"npm ci in {TERM_SHOT}:\n{install.stderr[-2000:]}")
        out = run("node", "--test", "--test-reporter=tap", "term-shot.test.mjs")
        self.assertEqual(out.returncode, 0, out.stdout[-3000:] + out.stderr[-3000:])
        self.assertGreater(int(re.search(r"^# pass (\d+)$", out.stdout, re.M)[1]), 0)


if __name__ == "__main__":
    unittest.main()
