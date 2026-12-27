"""The Node tests of ext-port (`spidair ext port`), run by the gate: nothing ran them, and the converter refused every input for 18 days."""
import pathlib, re, subprocess, unittest

EXT_PORT = pathlib.Path(__file__).resolve().parent / "ext-port"


def run(*command):
    return subprocess.run(command, cwd=EXT_PORT, stdin=subprocess.DEVNULL, capture_output=True, text=True)


class ExtPort(unittest.TestCase):
    def test_the_converter_of_extensions_passes_its_node_tests(self):
        if not (EXT_PORT / "node_modules/typescript/package.json").exists():
            install = run("npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
            self.assertEqual(install.returncode, 0, f"npm ci in {EXT_PORT} (it installs TypeScript):\n{install.stderr[-2000:]}")
        files = sorted(str(f.relative_to(EXT_PORT)) for f in EXT_PORT.glob("test/*.test.mjs"))
        out = run("node", "--test", "--test-reporter=tap", *files)
        failed = "\n".join(re.findall(r"^\s*not ok .*(?:\n(?!\s*(?:ok|not ok) ).*){0,20}", out.stdout, re.M))
        self.assertEqual(out.returncode, 0, failed or out.stdout[-3000:] + out.stderr[-3000:])
        self.assertGreater(int(re.search(r"^# pass (\d+)$", out.stdout, re.M)[1]), 100)


if __name__ == "__main__":
    unittest.main()
