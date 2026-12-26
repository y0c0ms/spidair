import { test } from "node:test";
import assert from "node:assert/strict";
import { lstatSync, readFileSync, statSync } from "node:fs";
import { installInvalidNameGuard } from "./fs-invalid-name.ts";

installInvalidNameGuard();

test("invalid names read as missing only when the caller asked not to throw", { skip: process.platform !== "win32" }, () => {
  const bad = "C:\\ a|b<c>\n\uD800";
  assert.equal(lstatSync(bad, { throwIfNoEntry: false }), undefined);
  assert.equal(statSync(bad, { throwIfNoEntry: false }), undefined);
  assert.throws(() => lstatSync(bad));
});

test("installing twice is a no-op and normal lookups still work", () => {
  assert.equal(installInvalidNameGuard(), false);
  assert.ok(lstatSync(".").isDirectory());
  assert.equal(lstatSync("definitely-missing-file-xyz", { throwIfNoEntry: false }), undefined);
});

test("cc-safety-net no longer fails closed on a heredoc with path-like invalid text, and still denies real risks", async () => {
  const { checkCommand } = await import("../../node_modules/cc-safety-net/dist/api.js");
  // The real heredoc that made the safety net fail closed (from its deny log).
  const command = readFileSync(new URL("./fixtures/safety-net-failed-closed.sh", import.meta.url), "utf8");
  assert.equal(checkCommand({ command, cwd: process.cwd() }).kind, "allow");
  assert.equal(checkCommand({ command: "rm -rf /", cwd: process.cwd() }).kind, "deny");
});
