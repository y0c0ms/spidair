import { test } from "node:test";
import assert from "node:assert/strict";
import { isTestPath, parseRunner, pickRunner, runnerFromPrompt } from "./detect.ts";

test("prompts with a backticked known runner give the runner", () => {
  const cases: [string, string, string][] = [
    ["Fix the robot. Run `pytest -q` when done.", "pytest -q", "pytest"],
    ["Check with `python3 -m pytest tests/`", "python3 -m pytest tests/", "pytest"],
    ["Use `python -m pytest`", "python -m pytest", "pytest"],
    ["Verify with `npm test`", "npm test", "js"],
    ["Verify with `pnpm test`", "pnpm test", "js"],
    ["Verify with `yarn test`", "yarn test", "js"],
    ["Run `go test ./...`", "go test ./...", "go"],
    ["Run `cargo test`", "cargo test", "cargo"],
    ["Run `node --test`", "node --test", "js"],
    ["Run `jest --ci`", "jest --ci", "js"],
    ["Run `vitest run`", "vitest run", "js"],
  ];
  for (const [prompt, command, family] of cases) {
    const runner = runnerFromPrompt(prompt);
    assert.ok(runner, prompt);
    assert.equal(runner.command, command);
    assert.equal(runner.family, family);
  }
});

test("the first backticked runner in the prompt wins, and other spans are skipped", () => {
  assert.equal(runnerFromPrompt("Look at `ls` then `pytest` and `npm test`")?.command, "pytest");
});

test("prompts without a usable backticked runner give nothing", () => {
  const negatives = [
    "run pytest on the tests",
    "Run `rm -rf build` and then `ls`",
    "Use `echo pytest`",
    "Install with `npm install`",
    "Use `python -c pytest`",
    "Run `pytest -q; rm -rf /`",
    "Run `pytest && echo ok`",
    "Run `pytest | tee log`",
    "Run `pytest > out.txt`",
    "Run `$(pytest)`",
    "Run `pytest $HOME`",
    "Run `pytest {a,b}`",
    'Run `pytest "-k x"`',
    "Run `pytest '-k x'`",
    "Run `pytest -k x*`",
    "Run `pytest ~/x`",
    "",
  ];
  for (const prompt of negatives) assert.equal(runnerFromPrompt(prompt), null, prompt);
});

test("a metacharacter anywhere in the command rejects it", () => {
  for (const c of [";", "&", "|", "<", ">", "`", "$", "(", ")", "{", "}", "\n"]) {
    assert.equal(parseRunner(`pytest -q ${c} x`), null, `metacharacter ${JSON.stringify(c)}`);
    assert.equal(parseRunner(`pytest${c}-q`), null, `metacharacter ${JSON.stringify(c)} without spaces`);
  }
});

test("parseRunner needs the exact runner words in front and plain words after them", () => {
  assert.deepEqual(parseRunner("  go   test  -run=TestFoo ./pkg/...  "), {
    command: "go test -run=TestFoo ./pkg/...",
    program: "go",
    args: ["test", "-run=TestFoo", "./pkg/..."],
    family: "go",
  });
  assert.equal(parseRunner("go vet ./..."), null);
  assert.equal(parseRunner("npm run test"), null);
  assert.equal(parseRunner("/usr/bin/pytest"), null);
  assert.equal(parseRunner("pytest\\ -q"), null);
  assert.equal(parseRunner(""), null);
  assert.equal(parseRunner("   "), null);
});

test("the setting wins over the environment, the environment over the prompt", () => {
  const prompt = runnerFromPrompt("Run `pytest`");
  assert.equal(pickRunner("npm test", "go test", prompt)?.command, "npm test");
  assert.equal(pickRunner("", "go test", prompt)?.command, "go test");
  assert.equal(pickRunner(null, undefined, prompt)?.command, "pytest");
  assert.equal(pickRunner(undefined, "  ", prompt)?.command, "pytest");
});

test("a configured command that does not parse gives nothing, even when the prompt has a runner", () => {
  const prompt = runnerFromPrompt("Run `pytest`");
  assert.equal(pickRunner("rm -rf .", undefined, prompt), null);
  assert.equal(pickRunner(undefined, "pytest; rm -rf /", prompt), null);
});

test("no source gives nothing", () => {
  assert.equal(pickRunner(null, undefined, null), null);
});

test("test files are recognised by name and by a tests directory", () => {
  for (const path of [
    "test_robot.py",
    "robot_test.py",
    "pkg/test_robot.py",
    "robot.test.ts",
    "src/robot.test.js",
    "src/robot.spec.js",
    "pkg/robot_test.go",
    "tests/helpers.py",
    "app/tests/util/x.txt",
    "@tests/x.py",
    "tests\\win\\x.py",
  ]) {
    assert.equal(isTestPath(path), true, path);
  }
});

test("source files are not test files", () => {
  for (const path of ["robot.py", "robot.go", "src/contest.ts", "src/latest.py", "docs/tests.md", "tests.py", "pkg/robot/x.go"]) {
    assert.equal(isTestPath(path), false, path);
  }
});
