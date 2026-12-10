import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PACKAGE_GROUPS, PACKAGES_NAMESPACE } from "../../lib/packages/allow.mjs";
import { collectRows, registerSettingRows, saveRow, type SettingRow } from "../_shared/settings-page.ts";
import { PACKAGES_GROUP, packageRows } from "./rows.ts";

const savedFrom = (obj: Record<string, unknown>) => () => obj[PACKAGES_NAMESPACE] ?? {};

test("one toggle row per package group, under the Packages heading, each saved to packages.<group>", () => {
  const rows = packageRows(savedFrom({}));
  assert.deepEqual(rows.map((r) => r.id), Object.keys(PACKAGE_GROUPS).map((g) => `packages.${g}`));
  for (const row of rows) {
    assert.equal(row.group, PACKAGES_GROUP);
    assert.equal(row.kind, "toggle");
    assert.equal(row.save?.namespace, PACKAGES_NAMESPACE);
    assert.match(row.help, /Takes effect at the next session start\.$/, "the help says when it applies");
  }
});

test("the value is the saved config until the page changes it, and the page's change shows at once", () => {
  const rows = packageRows(savedFrom({ packages: { web: false } }));
  const web = rows.find((r) => r.id === "packages.web") as SettingRow;
  assert.equal(web.value(), false, "the saved value");
  web.set(true);
  assert.equal(web.value(), true, "the page's value");
  const mcp = rows.find((r) => r.id === "packages.mcp") as SettingRow;
  assert.equal(mcp.value(), true, "untouched rows keep their default");
});

test("warnings say what switching a group off or on really does", () => {
  const rows = packageRows(savedFrom({}));
  const warn = (id: string, value: boolean) => (rows.find((r) => r.id === id) as SettingRow).warn?.(value);
  assert.match(warn("packages.safety", false) ?? "", /destructive shell commands are not blocked/);
  assert.equal(warn("packages.safety", true), undefined);
  assert.match(warn("packages.compaction-cut", true) ?? "", /Blocked: not loaded/);
  assert.match(warn("packages.voice", true) ?? "", /Blocked: not loaded/);
  assert.match(warn("packages.code-intel", true) ?? "", /Loads at the next start/);
});

test("collectRows gathers one row per group through the registry", () => {
  registerSettingRows("packages", () => packageRows(savedFrom({})));
  assert.equal(collectRows().length, Object.keys(PACKAGE_GROUPS).length);
});

test("saving a row writes the packages namespace and keeps the other keys", () => {
  const dir = mkdtempSync(join(tmpdir(), "packages-rows-"));
  const file = join(dir, "spidair.config.json");
  writeFileSync(file, JSON.stringify({ "status-line": { mascot: false }, packages: { web: true } }));
  const rows = packageRows(savedFrom({}));
  const compaction = rows.find((r) => r.id === "packages.compaction") as SettingRow;
  saveRow(compaction, false, file);
  const out = JSON.parse(readFileSync(file, "utf8"));
  assert.equal(out.packages.compaction, false);
  assert.equal(out.packages.web, true, "other groups are kept");
  assert.deepEqual(out["status-line"], { mascot: false }, "other namespaces are kept");
});
