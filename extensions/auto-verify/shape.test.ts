import { test } from "node:test";
import assert from "node:assert/strict";
import { failedNames, resultCounts, shapeTestOutput, SHAPE_CAP } from "./shape.ts";

// Hand-written in the shape each runner prints. Long enough that shaping applies.

const PYTEST_FAIL = `============================= test session starts ==============================
platform linux -- Python 3.12.3, pytest-8.3.2, pluggy-1.5.0
rootdir: /tmp/robot-name
collected 6 items

tests/test_robot_name.py ..F..FF                                         [100%]

=================================== FAILURES ===================================
__________________________ test_reset_changes_name ___________________________

    def test_reset_changes_name():
        robot = Robot()
        before = robot.name
        robot.reset()
>       assert robot.name != before
E       AssertionError: assert 'AB123' != 'AB123'
E        +  where 'AB123' = <robot_name.Robot object at 0x7f3c2a1b2c10>.name

tests/test_robot_name.py:27: AssertionError
__________________________ test_names_are_unique ___________________________

    def test_names_are_unique():
        names = {Robot().name for _ in range(50)}
>       assert len(names) == 50
E       assert 49 == 50
E        +  where 49 = len({'AB123', 'CD456', 'EF789', 'GH012', 'IJ345', 'KL678', 'MN901', 'OP234', 'QR567', 'ST890', 'UV123', 'WX456', 'YZ789', 'AA012', 'BB345', 'CC678', 'DD901', 'EE234', 'FF567', 'GG890', 'HH123'})

tests/test_robot_name.py:41: AssertionError
__________________________ test_name_is_letters_then_digits ___________________________

    def test_name_is_letters_then_digits():
        assert re.fullmatch(r"[A-Z]{2}\\d{3}", Robot().name)
E       AssertionError: marker-third-block
E       assert None

tests/test_robot_name.py:55: AssertionError
__________________________ test_name_is_stable ___________________________

    def test_name_is_stable():
        assert Robot().name == Robot().name
E       AssertionError: assert 'AB123' == 'EF789'

tests/test_robot_name.py:63: AssertionError
============================== warnings summary ===============================
tests/test_robot_name.py::test_names_are_unique
  /tmp/robot-name/robot_name.py:12: DeprecationWarning: random.seed is deprecated
    random.seed(self._seed)
tests/test_robot_name.py::test_name_is_stable
  /tmp/robot-name/robot_name.py:12: DeprecationWarning: random.seed is deprecated
    random.seed(self._seed)
  -- Docs: https://docs.pytest.org/en/stable/how-to/capture-warnings.html
=========================== short test summary info ============================
FAILED tests/test_robot_name.py::test_reset_changes_name - AssertionError: assert 'AB123' != 'AB123'
FAILED tests/test_robot_name.py::test_names_are_unique - assert 49 == 50
FAILED tests/test_robot_name.py::test_name_is_letters_then_digits - AssertionError: marker-third-block
FAILED tests/test_robot_name.py::test_name_is_stable - AssertionError: assert 'AB123' == 'EF789'
=========================== 4 failed, 2 passed in 0.14s ============================
`;

const NODE_PASSING = Array.from({ length: 30 }, (_, i) => `  ✔ generates case ${i} (0.742ms)`).join("\n");

const NODE_FAIL = `▶ RobotName
${NODE_PASSING}
  ✖ reset changes the name (1.318ms)
    AssertionError [ERR_ASSERTION]: Expected values to be strictly unequal:

    'AB123' !== 'AB123'

        at TestContext.<anonymous> (file:///tmp/robot-name/test/robot-name.test.js:21:12)
        at Test.runInAsyncScope (node:async_hooks:206:9)
  ✖ names are unique (4.902ms)
    AssertionError [ERR_ASSERTION]: Expected values to be strictly equal:

    49 !== 50

        at TestContext.<anonymous> (file:///tmp/robot-name/test/robot-name.test.js:31:12)
  ✖ names are letters then digits (0.301ms)
    marker-third-block
        at TestContext.<anonymous> (file:///tmp/robot-name/test/robot-name.test.js:44:12)
  ▶ RobotName (14.02ms)
ℹ failing tests:

✖ reset changes the name
  AssertionError [ERR_ASSERTION]: Expected values to be strictly unequal:

  'AB123' !== 'AB123'

✖ names are unique
  AssertionError [ERR_ASSERTION]: Expected values to be strictly equal:

  49 !== 50

ℹ tests 4
ℹ suites 1
ℹ pass 1
ℹ fail 3
ℹ cancelled 0
ℹ skipped 0
ℹ todo 0
ℹ duration_ms 58.4
`;

const GO_FAIL = [
  ...Array.from({ length: 25 }, (_, i) => `=== RUN   TestRobotNameCase${i}\n--- PASS: TestRobotNameCase${i} (0.00s)`),
  "=== RUN   TestRobotNameReset",
  '    robot_name_test.go:22: name after reset is "AB123", want a different name',
  "--- FAIL: TestRobotNameReset (0.00s)",
  "=== RUN   TestRobotNameUnique",
  '    robot_name_test.go:41: duplicate name "CD456" issued twice in 50 robots',
  "--- FAIL: TestRobotNameUnique (0.00s)",
  "=== RUN   TestRobotNameLetters",
  '    robot_name_test.go:58: name "a1B23" has the wrong shape, marker-third-block',
  "--- FAIL: TestRobotNameLetters (0.00s)",
  "FAIL",
  "exit status 1",
  "FAIL\trobotname\t0.021s",
  "",
].join("\n");

const CARGO_FAIL = [
  ...Array.from({ length: 40 }, (_, i) => `test robot::case_${i} ... ok`),
  "",
  "failures:",
  "",
  "---- robot::tests::reset_changes_name stdout ----",
  "thread 'robot::tests::reset_changes_name' panicked at src/robot.rs:30:9:",
  "assertion `left != right` failed",
  "  left: \"AB123\"",
  " right: \"AB123\"",
  "",
  "---- robot::tests::unique_names stdout ----",
  "thread 'robot::tests::unique_names' panicked at src/robot.rs:44:9:",
  "assertion `left == right` failed: marker-third-block",
  "",
  "failures:",
  "    robot::tests::reset_changes_name",
  "    robot::tests::unique_names",
  "",
  "test result: FAILED. 40 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s",
  "",
].join("\n");

test("pytest failures keep the names, the first two blocks and the summary, within the cap", () => {
  assert.ok(PYTEST_FAIL.length > SHAPE_CAP, "fixture must need shaping");
  const shaped = shapeTestOutput("pytest", PYTEST_FAIL);
  assert.ok(shaped.length <= SHAPE_CAP);
  assert.match(shaped, /^Failed: tests\/test_robot_name\.py::test_reset_changes_name, tests\/test_robot_name\.py::test_names_are_unique, /);
  assert.ok(shaped.includes("tests/test_robot_name.py::test_name_is_stable"));
  assert.ok(shaped.includes("__ test_reset_changes_name __") || shaped.includes("test_reset_changes_name"));
  assert.ok(shaped.includes("E       AssertionError: assert 'AB123' != 'AB123'"));
  assert.ok(shaped.includes("E       assert 49 == 50"));
  assert.ok(!shaped.includes("marker-third-block"), "the third block is dropped");
  assert.ok(!shaped.includes("warnings summary"));
  assert.ok(shaped.endsWith("=========================== 4 failed, 2 passed in 0.14s ============================"));
});

test("node --test failures keep the names, the first two blocks and the ℹ summary", () => {
  assert.ok(NODE_FAIL.length > SHAPE_CAP, "fixture must need shaping");
  const shaped = shapeTestOutput("js", NODE_FAIL);
  assert.ok(shaped.length <= SHAPE_CAP);
  assert.match(shaped, /^Failed: reset changes the name, names are unique, names are letters then digits/);
  assert.ok(shaped.includes("AssertionError [ERR_ASSERTION]: Expected values to be strictly unequal:"));
  assert.ok(shaped.includes("49 !== 50"));
  assert.ok(!shaped.includes("marker-third-block"));
  assert.ok(shaped.includes("ℹ fail 3"));
  assert.ok(shaped.includes("ℹ tests 4"));
  assert.ok(shaped.includes("ℹ duration_ms 58.4"));
});

test("go test failures keep the names, the first two blocks and the package summary", () => {
  assert.ok(GO_FAIL.length > SHAPE_CAP, "fixture must need shaping");
  const shaped = shapeTestOutput("go", GO_FAIL);
  assert.ok(shaped.length <= SHAPE_CAP);
  assert.match(shaped, /^Failed: TestRobotNameReset, TestRobotNameUnique, TestRobotNameLetters/);
  assert.ok(shaped.includes('robot_name_test.go:22: name after reset is "AB123", want a different name'));
  assert.ok(shaped.includes('duplicate name "CD456" issued twice in 50 robots'));
  assert.ok(!shaped.includes("marker-third-block"));
  assert.ok(!shaped.includes("TestRobotNameCase3"), "passing output is dropped");
  assert.ok(shaped.endsWith("FAIL\trobotname\t0.021s"));
});

test("cargo test failures keep the names, the first block and the result line", () => {
  assert.ok(CARGO_FAIL.length > SHAPE_CAP, "fixture must need shaping");
  const shaped = shapeTestOutput("cargo", CARGO_FAIL);
  assert.ok(shaped.length <= SHAPE_CAP);
  assert.match(shaped, /^Failed: robot::tests::reset_changes_name, robot::tests::unique_names/);
  assert.ok(shaped.includes("assertion `left != right` failed"));
  assert.ok(shaped.endsWith("test result: FAILED. 40 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"));
});

test("long passing output keeps only the summary line", () => {
  const passing = `collected 1600 items\n${".".repeat(1600)}\n=== 1600 passed in 1.20s ===`;
  assert.equal(shapeTestOutput("pytest", passing), "=== 1600 passed in 1.20s ===");
});

test("output that is already short is returned unchanged, failures included", () => {
  const short = "=== FAILURES ===\n___ test_x ___\nE   assert 1 == 2\n=== 1 failed in 0.01s ===";
  assert.equal(shapeTestOutput("pytest", short), short);
});

test("an unknown runner is returned unchanged, however long", () => {
  const long = `${"make: step ok\n".repeat(200)}make: 3 errors`;
  assert.ok(long.length > SHAPE_CAP);
  assert.equal(shapeTestOutput(null, long), long);
});

test("a failure without a block or name falls back to the last lines, within the cap", () => {
  const noise = Array.from({ length: 300 }, (_, i) => `progress line ${i}`).join("\n");
  const shaped = shapeTestOutput("js", `${noise}\nthe run crashed with exit 9`);
  assert.ok(shaped.length <= SHAPE_CAP);
  assert.ok(shaped.endsWith("the run crashed with exit 9"));
});

test("resultCounts reads the summary of each runner's output, and null when there is none", () => {
  assert.deepEqual(resultCounts("pytest", "2 passed in 0.01s"), { pass: 2, fail: 0 });
  assert.deepEqual(resultCounts("pytest", "=== 1 failed, 4 passed, 1 error in 0.1s ==="), { pass: 4, fail: 2 });
  assert.deepEqual(resultCounts("cargo", "test result: ok. 3 passed; 0 failed; 0 ignored\n\ntest result: FAILED. 1 passed; 2 failed;"), { pass: 4, fail: 2 });
  assert.deepEqual(resultCounts("js", "ℹ tests 3\nℹ pass 2\nℹ fail 1"), { pass: 2, fail: 1 });
  assert.deepEqual(resultCounts("js", "Tests:       1 failed, 2 passed, 3 total"), { pass: 2, fail: 1 });
  assert.equal(resultCounts("go", "ok  	example.com/x	0.01s"), null);
  // A line that is not a summary does not count, even when it has the words.
  assert.equal(resultCounts("pytest", "connect: 3 failed to reach the host"), null);
});

test("failedNames lists each failing test once, in order", () => {
  assert.deepEqual(failedNames("pytest", "FAILED a.py::t1 - x\nFAILED a.py::t2 - y\nFAILED a.py::t1 - x"), ["a.py::t1", "a.py::t2"]);
  assert.deepEqual(failedNames("go", "--- FAIL: TestA (0.00s)\n--- FAIL: TestB (0.00s)"), ["TestA", "TestB"]);
  assert.deepEqual(failedNames("pytest", "all good"), []);
});
