"""spec-refs.py: python3 -m unittest discover -s tools -p test_spec_refs.py"""
import importlib.util
import pathlib
import subprocess
import tempfile
import unittest

SPEC = importlib.util.spec_from_file_location("spec_refs", pathlib.Path(__file__).with_name("spec-refs.py"))
spec_refs = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(spec_refs)


class SpecRefs(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = pathlib.Path(self.dir.name)
        self.write("engine/a.rs", "fn one() {}\nfn a_test() {}\n")

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def spec(self, text):
        self.write("docs/engine/specs/x/spec.md", text)
        return spec_refs.check(self.root)

    def test_a_named_file_that_does_not_exist_is_an_error(self):
        errors, _ = self.spec("Source: engine/a.rs:1-2, engine/gone.rs:4\n")
        self.assertEqual(errors, ["x/spec.md:1: engine/gone.rs does not exist"])

    def test_an_old_line_or_test_is_a_warning_only(self):
        errors, warnings = self.spec("Source: engine/a.rs:1-9\nTest: `a_test` (engine/a.rs:2), `b_test` (engine/a.rs:1)\n")
        self.assertEqual(errors, [])
        self.assertEqual(warnings, ["x/spec.md:1: engine/a.rs has no line 9", "x/spec.md:2: no test `b_test` in engine/a.rs"])

    def test_other_lines_are_not_references(self):
        self.assertEqual(self.spec("It reads docs/old/name.md.\nTest: as the reader put it: it/none.rs\n"), ([], []))

    def git(self, *args):
        subprocess.run(["git", "-C", str(self.root), "-c", "user.name=t", "-c", "user.email=t@t", *args], check=True, capture_output=True)

    def test_a_rename_is_followed(self):
        self.spec("Source: engine/a.rs:1\nTest: `a_test` (engine/a.rs:2)\n")
        self.git("init", "-q")
        self.git("add", "-A")
        self.git("commit", "-qm", "a")
        self.git("mv", "engine/a.rs", "engine/b.rs")
        self.assertEqual(spec_refs.fix(self.root, *spec_refs.moves(self.root, "HEAD")), 1)
        self.assertEqual((self.root / "docs/engine/specs/x/spec.md").read_text(), "Source: engine/b.rs:1\nTest: `a_test` (engine/b.rs:2)\n")
        self.assertEqual(spec_refs.check(self.root), ([], []))

    def test_what_named_a_deleted_file_goes_with_it(self):
        self.write("engine/gone.rs", "fn g() {}\n")
        self.spec("## R\n\n### Requirement: all gone\nx\nSource: engine/gone.rs:1\n\n### Requirement: part\ny\nSource: engine/gone.rs:1; engine/a.rs:1\nTest: `g` (engine/gone.rs:1)\n")
        self.git("init", "-q")
        self.git("add", "-A")
        self.git("commit", "-qm", "a")
        self.git("rm", "-q", "engine/gone.rs")
        self.assertEqual(len(spec_refs.check(self.root)[0]), 3)
        spec_refs.fix(self.root, *spec_refs.moves(self.root, "HEAD"))
        self.assertEqual((self.root / "docs/engine/specs/x/spec.md").read_text(), "## R\n\n### Requirement: part\ny\nSource: engine/a.rs:1\nTest: no test (it was deleted)\n")
        self.assertEqual(spec_refs.check(self.root), ([], []))


if __name__ == "__main__":
    unittest.main()
