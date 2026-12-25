// Tests for the Cargo.toml form of a port: workspace member (--out inside engine/crates/) or standalone (any other
// --out). Covers port-emit.mjs (emitCargo, emitReplayTest, crateName) and port.mjs (isWorkspaceOut, port).
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname, relative, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { crateName, emitCargo, emitReplayTest } from "../port-emit.mjs";
import { isWorkspaceOut, port, spidairPathFrom } from "../port.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const fixtures = join(here, "fixtures", "port-state");
const SPIDAIR_EXT = join(here, "../../../crates/spidair-ext");

test("workspace form: ext-<ext> inherits the workspace fields and lints, spidair-ext from the workspace table", () => {
  const cargo = emitCargo({ ext: "away", spidairPath: SPIDAIR_EXT, workspace: true });
  assert.match(cargo, /^name = "ext-away"$/m);
  assert.match(cargo, /^version\.workspace = true$/m);
  assert.match(cargo, /^edition\.workspace = true$/m);
  assert.match(cargo, /^rust-version\.workspace = true$/m);
  assert.match(cargo, /^license\.workspace = true$/m);
  assert.match(cargo, /^publish\.workspace = true$/m);
  assert.match(cargo, /^\[lints\]\nworkspace = true$/m);
  assert.match(cargo, /^spidair-ext = \{ workspace = true \}$/m);
  assert.match(cargo, /^serde_json\.workspace = true$/m);
  assert.doesNotMatch(cargo, /\[workspace\]/);
  assert.doesNotMatch(cargo, /path =/);
  assert.doesNotMatch(cargo, /publish = false/);
});

test("standalone form: spidair-ext-port-<ext> with its own [workspace] table and a path dependency", () => {
  const cargo = emitCargo({ ext: "away", spidairPath: SPIDAIR_EXT });
  assert.match(cargo, /^name = "spidair-ext-port-away"$/m);
  assert.match(cargo, /^version = "0\.0\.0"$/m);
  assert.match(cargo, /^publish = false$/m);
  assert.ok(cargo.includes(`spidair-ext = { path = ${JSON.stringify(SPIDAIR_EXT)} }`));
  assert.match(cargo, /^\[workspace\]$/m);
  assert.doesNotMatch(cargo, /workspace = true/);
  assert.equal(emitCargo({ ext: "away", spidairPath: SPIDAIR_EXT, workspace: false }), cargo);
});

test("crateName and the replay test import follow the form", () => {
  assert.equal(crateName({ ext: "thinking-guard", workspace: true }), "ext-thinking-guard");
  assert.equal(crateName({ ext: "thinking-guard" }), "spidair-ext-port-thinking-guard");
  assert.match(emitReplayTest({ ext: "thinking-guard", workspace: true }), /^use ext_thinking_guard::PortedExt;$/m);
  assert.match(emitReplayTest({ ext: "away" }), /^use spidair_ext_port_away::PortedExt;$/m);
});

test("isWorkspaceOut: engine/crates/<name> and engine/crates/ext/<name> are workspace members, nothing else", () => {
  const crates = join(here, "../../../crates");
  assert.equal(isWorkspaceOut(join(crates, "ext-away")), true);
  assert.equal(isWorkspaceOut(join(crates, "spidair-away")), true);
  assert.equal(isWorkspaceOut(join(crates, "ext", "away")), true);
  assert.equal(isWorkspaceOut(join(crates, "ext", "away", "nested")), false);
  assert.equal(isWorkspaceOut(join(crates, "ext-away", "nested")), false);
  assert.equal(isWorkspaceOut(join(crates, "ext")), false);
  assert.equal(isWorkspaceOut(crates), false);
  assert.equal(isWorkspaceOut(join(here, "..")), false);
  assert.equal(isWorkspaceOut(join(crates, "..", "..", "..", "..", "build", "ext-port", "away")), false);
  assert.equal(isWorkspaceOut(join(tmpdir(), "port-cargo-x")), false);
});

test("port() to engine/crates/ext/<name> writes the workspace-member form, no path, no [workspace] table", () => {
  const crates = join(here, "../../../crates");
  const out = join(crates, "ext", "x");
  const cargo = emitCargo({ ext: "x", spidairPath: spidairPathFrom(out), workspace: isWorkspaceOut(out) });
  assert.ok(cargo.includes("\nspidair-ext = { workspace = true }\n"), cargo);
  assert.match(cargo, /^name = "ext-x"$/m);
  assert.match(cargo, /^\[lints\]\nworkspace = true$/m);
  assert.doesNotMatch(cargo, /\[workspace\]/);
  assert.doesNotMatch(cargo, /path =/);
});

test("port() writes the standalone form for an --out outside engine/crates/", () => {
  const out = mkdtempSync(join(tmpdir(), "port-cargo-"));
  try {
    port({ extDir: join(fixtures, "counter"), outDir: out, scenariosDir: join(out, "none") });
    const cargo = readFileSync(join(out, "Cargo.toml"), "utf8");
    assert.match(cargo, /^name = "spidair-ext-port-counter"$/m);
    assert.match(cargo, /^\[workspace\]$/m);
    assert.match(readFileSync(join(out, "tests/replay.rs"), "utf8"), /use spidair_ext_port_counter::PortedExt;/);
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});

test("an out dir outside engine/crates is standalone; its path dependency is computed from that out dir", () => {
  // engine/build/ext/x is three levels below engine/: the path climbs to engine/ and back down into crates/.
  const engine = join(here, "../../..");
  const out = join(engine, "build", "ext", "x");
  assert.equal(isWorkspaceOut(out), false);
  assert.equal(spidairPathFrom(out), "../../../crates/spidair-ext");
  const cargo = emitCargo({ ext: "x", spidairPath: spidairPathFrom(out), workspace: false });
  assert.ok(cargo.includes('spidair-ext = { path = "../../../crates/spidair-ext" }'), cargo);
  assert.match(cargo, /^\[workspace\]$/m);
  assert.match(cargo, /^name = "spidair-ext-port-x"$/m);
});

test("spidairPathFrom: the spidair-ext path dependency is relative to the real out dir", () => {
  const crates = join(here, "../../../crates");
  // engine/crates/ext/<name> is a workspace member (its Cargo.toml has no path); the path is still computed from it
  assert.equal(spidairPathFrom(join(crates, "ext", "x")), "../../spidair-ext");
  assert.equal(spidairPathFrom(join(crates, "ext-x")), "../spidair-ext");
  assert.equal(spidairPathFrom(join(crates, "ext", "x", "deeper")), "../../../spidair-ext");
});

test("port() to a nested out dir writes a standalone Cargo.toml with the relative path dependency", () => {
  const base = mkdtempSync(join(tmpdir(), "port-nested-"));
  const out = join(base, "ext", "counter");
  try {
    port({ extDir: join(fixtures, "counter"), outDir: out, scenariosDir: join(base, "none") });
    const cargo = readFileSync(join(out, "Cargo.toml"), "utf8");
    assert.match(cargo, /^name = "spidair-ext-port-counter"$/m);
    assert.match(cargo, /^\[workspace\]$/m);
    const rel = relative(out, SPIDAIR_EXT).split(sep).join("/");
    assert.ok(cargo.includes(`spidair-ext = { path = "${rel}" }`), cargo);
    assert.doesNotMatch(cargo, /workspace = true/);
  } finally {
    rmSync(base, { recursive: true, force: true });
  }
});

test("port() writes lib.rs with the extension() entry point the user-extension workspace calls", () => {
  const out = mkdtempSync(join(tmpdir(), "port-entry-"));
  try {
    port({ extDir: join(fixtures, "counter"), outDir: out, scenariosDir: join(out, "none") });
    const lib = readFileSync(join(out, "src/lib.rs"), "utf8");
    assert.match(lib, /^pub fn extension\(\) -> Box<dyn spidair_ext::registry::Extension> \{$/m);
    assert.match(lib, /^    Box::new\(PortedExt::default\(\)\)$/m);
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});
