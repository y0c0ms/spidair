import { test } from "node:test";
import assert from "node:assert/strict";
import { clearPastes, insertedForm, recordPaste, submitPastes, takeSubmittedPastes } from "./paste-registry.ts";

test("insertedForm: line endings become \\n, a tab becomes four spaces, other control characters go", () => {
  assert.equal(insertedForm("a\r\nb\rc\td\x07\x1b"), "a\nb\nc    d");
  assert.equal(insertedForm("keeps\x7fdel"), "keeps\x7fdel");
});

test("a submitted paste set is taken once, in record order", () => {
  clearPastes();
  recordPaste("one\n");
  recordPaste("two");
  submitPastes();
  assert.deepEqual(takeSubmittedPastes(), ["one\n", "two"]);
  assert.deepEqual(takeSubmittedPastes(), []);
});

test("pastes after a submit wait for the next submit", () => {
  clearPastes();
  recordPaste("first");
  submitPastes();
  recordPaste("second");
  assert.deepEqual(takeSubmittedPastes(), ["first"]);
  submitPastes();
  assert.deepEqual(takeSubmittedPastes(), ["second"]);
});

test("a later submit replaces a submitted set nobody took", () => {
  clearPastes();
  recordPaste("stale");
  submitPastes();
  recordPaste("fresh");
  submitPastes();
  assert.deepEqual(takeSubmittedPastes(), ["fresh"]);
});

test("an empty paste is not recorded", () => {
  clearPastes();
  recordPaste("");
  submitPastes();
  assert.deepEqual(takeSubmittedPastes(), []);
});

test("clearPastes drops both the live and the submitted set", () => {
  clearPastes();
  recordPaste("live");
  submitPastes();
  recordPaste("next");
  clearPastes();
  submitPastes();
  assert.deepEqual(takeSubmittedPastes(), []);
});
