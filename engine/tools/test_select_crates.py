"""Tests for tools/select_crates.py on a synthetic workspace graph (no cargo needed).

Graph (workspace members under crates/):
  app   -> mid            (normal dependency)
  mid   -> base           (normal dependency)
  leaf  -> app            (dev-dependency: still a reverse dependency)
  base                    (no workspace deps)
  unrelated               (no workspace deps, depends on nothing that changes below)
  base-extra              (name prefix of base's dir: must not be matched as crates/base)
  spidair-search          (the gemini-gated crate; nothing in the synthetic graph depends on it except spidair)
  spidair -> spidair-search   (the binary: a crate that depends on spidair-search)
  spidair-anim            (no dependency on search: its change must not trigger the spidair-search passes)
Run: python3 -m unittest discover -s tools -p test_select_crates.py
"""
import io
import json
import os
import pathlib
import tempfile
import unittest

import select_crates as sc

ROOT = "/work/engine"
MEMBERS = {"app": "crates/app", "mid": "crates/mid", "leaf": "crates/leaf", "base": "crates/base",
           "unrelated": "crates/unrelated", "base-extra": "crates/base-extra",
           "spidair-search": "crates/spidair-search", "spidair": "crates/spidair", "spidair-anim": "crates/spidair-anim"}
EDGES = {"app": ["mid"], "mid": ["base"], "leaf": ["app"], "base": [], "unrelated": [], "base-extra": [],
         "spidair-search": [], "spidair": ["spidair-search"], "spidair-anim": []}


def pid(name):
    return f"path+file://{ROOT}/crates/{name}#0.1.0"


def synthetic_metadata(edges=EDGES, members=MEMBERS):
    """cargo-metadata-shaped dict: packages, workspace_members, workspace_root and the resolve graph."""
    packages = [{"id": pid(n), "name": n, "manifest_path": f"{ROOT}/{d}/Cargo.toml"} for n, d in members.items()]
    packages.append({"id": "registry+https://example.invalid#serde@1.0.0", "name": "serde",
                     "manifest_path": "/cargo/registry/serde/Cargo.toml"})
    nodes = [{"id": pid(n), "deps": [{"pkg": pid(d), "name": d} for d in edges.get(n, [])]} for n in members]
    nodes.append({"id": "registry+https://example.invalid#serde@1.0.0", "deps": []})
    return {"packages": packages, "workspace_members": [pid(n) for n in members], "workspace_root": ROOT,
            "resolve": {"nodes": nodes}}


def run(changed, meta=None):
    return sc.select(changed, meta or synthetic_metadata())


class SelectTests(unittest.TestCase):
    def test_one_crate_selects_it_and_its_reverse_deps_only(self):
        # base <- mid <- app <- leaf (dev-dep): all four; unrelated and base-extra are not selected
        self.assertEqual(run(["engine/crates/base/src/lib.rs"]), "-p app -p base -p leaf -p mid")

    def test_leaf_change_selects_no_dependents(self):
        self.assertEqual(run(["engine/crates/leaf/src/lib.rs"]), "-p leaf")

    def test_unrelated_crate_is_not_selected(self):
        self.assertEqual(run(["engine/crates/unrelated/src/lib.rs"]), "-p unrelated")

    def test_crate_dir_prefix_must_match_whole_component(self):
        self.assertEqual(run(["engine/crates/base-extra/src/lib.rs"]), "-p base-extra")

    def test_several_changed_crates_union_their_closures(self):
        self.assertEqual(run(["engine/crates/mid/a.rs", "engine/crates/unrelated/b.rs"]),
                         "-p app -p leaf -p mid -p unrelated")

    def test_output_is_deterministic(self):
        changed = ["engine/crates/mid/a.rs", "engine/crates/base/b.rs"]
        self.assertEqual(run(changed), run(list(reversed(changed))))

    def test_cargo_lock_change_falls_back(self):
        self.assertEqual(run(["engine/Cargo.lock", "engine/crates/leaf/x.rs"]), "workspace")

    def test_root_manifest_change_falls_back(self):
        self.assertEqual(run(["engine/Cargo.toml"]), "workspace")

    def test_tools_change_falls_back(self):
        self.assertEqual(run(["engine/tools/gate.sh"]), "workspace")
        self.assertEqual(run(["engine/tools/select_crates.py"]), "workspace")
        self.assertEqual(run(["engine/tools/budgets.toml"]), "workspace")

    def test_tools_change_with_crate_change_falls_back(self):
        self.assertEqual(run(["engine/crates/leaf/x.rs", "engine/tools/gate.sh"]), "workspace")

    def test_empty_change_falls_back(self):
        self.assertEqual(run([]), "workspace")

    def test_path_outside_crates_falls_back(self):
        self.assertEqual(run(["engine/deny.toml"]), "workspace")
        self.assertEqual(run(["engine/crates/leaf/x.rs", "engine/clippy.toml"]), "workspace")

    def test_path_outside_engine_falls_back(self):
        self.assertEqual(run(["docs/engine/SWARM-BRIEF.md"]), "workspace")
        self.assertEqual(run(["config/agents/x.md"]), "workspace")

    def test_toolchain_and_cargo_config_fall_back(self):
        self.assertEqual(run(["engine/rust-toolchain.toml"]), "workspace")
        self.assertEqual(run(["engine/.cargo/config.toml"]), "workspace")

    def test_crate_path_without_member_falls_back(self):
        self.assertEqual(run(["engine/crates/deleted/src/lib.rs"]), "workspace")

    def test_own_test_file_alone_falls_back_and_is_otherwise_ignored(self):
        self.assertEqual(run(["engine/tools/test_select_crates.py"]), "workspace")
        self.assertEqual(run(["engine/tools/test_select_crates.py", "engine/crates/leaf/x.rs"]), "-p leaf")


class NogeminiTests(unittest.TestCase):
    """The spidair-search non-gemini passes run only when spidair-search or a crate depending on it is selected."""

    def decide(self, changed):
        meta = synthetic_metadata()
        return sc.needs_nogemini(run(changed, meta), meta)

    def test_anim_only_change_skips_the_nogemini_passes(self):
        self.assertEqual(run(["engine/crates/spidair-anim/src/lib.rs"]), "-p spidair-anim")
        self.assertFalse(self.decide(["engine/crates/spidair-anim/src/lib.rs"]))

    def test_unrelated_change_skips_the_nogemini_passes(self):
        self.assertFalse(self.decide(["engine/crates/mid/src/lib.rs"]))

    def test_spidair_search_change_runs_the_nogemini_passes(self):
        self.assertEqual(run(["engine/crates/spidair-search/src/lib.rs"]), "-p spidair -p spidair-search")
        self.assertTrue(self.decide(["engine/crates/spidair-search/src/lib.rs"]))

    def test_dependent_crate_change_runs_the_nogemini_passes(self):
        self.assertEqual(run(["engine/crates/spidair/src/main.rs"]), "-p spidair")
        self.assertTrue(self.decide(["engine/crates/spidair/src/main.rs"]))

    def test_workspace_fallback_runs_the_nogemini_passes(self):
        self.assertTrue(self.decide(["engine/Cargo.lock"]))
        self.assertTrue(sc.needs_nogemini("--workspace", synthetic_metadata()))
        self.assertTrue(sc.needs_nogemini("workspace", synthetic_metadata()))

    def test_unknown_package_or_missing_search_runs_the_passes(self):
        self.assertTrue(sc.needs_nogemini("-p no-such-crate", synthetic_metadata()))
        meta = synthetic_metadata(members={n: d for n, d in MEMBERS.items() if n != "spidair-search"})
        self.assertTrue(sc.needs_nogemini("-p spidair-anim", meta))

    def test_cli_prints_yes_or_no(self):
        with tempfile.TemporaryDirectory() as d:
            path = pathlib.Path(d, "metadata.json")
            path.write_text(json.dumps(synthetic_metadata()), encoding="utf-8")
            for selection, want in [("-p spidair-anim", "no\n"), ("-p spidair-search -p spidair", "yes\n"),
                                    ("--workspace", "yes\n")]:
                out, err = io.StringIO(), io.StringIO()
                self.assertEqual(sc.main(["select_crates.py", "--nogemini", str(path), selection],
                                         io.StringIO(""), out, err), 0)
                self.assertEqual(out.getvalue(), want, selection)
            out, err = io.StringIO(), io.StringIO()
            sc.main(["select_crates.py", "--nogemini", str(pathlib.Path(d, "missing.json")), "-p spidair-anim"],
                    io.StringIO(""), out, err)
            self.assertEqual(out.getvalue(), "yes\n")
            self.assertIn("running the spidair-search non-gemini passes", err.getvalue())


class MainTests(unittest.TestCase):
    def call(self, meta_text, stdin_text):
        with tempfile.TemporaryDirectory() as d:
            path = pathlib.Path(d, "metadata.json")
            if meta_text is not None:
                path.write_text(meta_text, encoding="utf-8")
            out, err = io.StringIO(), io.StringIO()
            rc = sc.main(["select_crates.py", str(path)], io.StringIO(stdin_text), out, err)
            return rc, out.getvalue(), err.getvalue()

    def test_reads_metadata_file_and_changed_paths(self):
        rc, out, _ = self.call(json.dumps(synthetic_metadata()), "engine/crates/mid/src/lib.rs\n")
        self.assertEqual((rc, out), (0, "-p app -p leaf -p mid\n"))

    def test_unreadable_metadata_falls_back(self):
        rc, out, err = self.call(None, "engine/crates/mid/src/lib.rs\n")
        self.assertEqual((rc, out), (0, "workspace\n"))
        self.assertIn("running the whole workspace", err)

    def test_invalid_metadata_falls_back(self):
        rc, out, _ = self.call("{not json", "engine/crates/mid/src/lib.rs\n")
        self.assertEqual((rc, out), (0, "workspace\n"))


if __name__ == "__main__":
    unittest.main()
