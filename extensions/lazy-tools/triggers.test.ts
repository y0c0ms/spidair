import { test } from "node:test";
import assert from "node:assert/strict";
import { BUNDLES, DORMANT_TOOLS, matchBundles, nextActiveSet, toolsFor } from "./triggers.ts";

// Labelled set. Written after the phrase lists were frozen. Each positive names the bundle it must activate.
const POSITIVE: [string, string][] = [
  ["Use a subagent to review this diff independently.", "subagent"],
  ["Delegate the schema check to a specialist agent.", "subagent"],
  ["Fork a run that tests the migration in isolation.", "subagent"],
  ["I want an independent review of this pull request from another agent.", "subagent"],
  ["Spin up a subagent for the docs pass.", "subagent"],
  ["Delegate the task of renaming the config keys to a helper run.", "subagent"],
  ["Supervise the child runs and report how each one is doing.", "subagent"],
  ["Reply to the child run that is waiting on approval.", "subagent"],
  ["Start a background job for the build and check it later.", "subagent"],
  ["Check on the background task we started earlier.", "subagent"],
  ["What is the supervisor waiting for right now?", "subagent"],
  ["Search the web for the current Node.js LTS version.", "web"],
  ["Look online for news about the release date.", "web"],
  ["Fetch this webpage and summarize the pricing table.", "web"],
  ["Check the source for this claim before we rely on it.", "web"],
  ["Show me the saved search results from the last run.", "web"],
  ["Cite the source for the retry limit in that RFC.", "web"],
  ["Connect to the GitHub MCP server and list open issues.", "mcp"],
  ["Use the database connector through MCP to run a query on staging.", "mcp"],
  ["Which model context protocol tools does the staging server expose?", "mcp"],
  ["What did we decide about the database migration in an earlier session?", "vcc_recall"],
  ["Recall the naming decision from the previous session.", "vcc_recall"],
  ["Remember what we agreed before compaction dropped it.", "vcc_recall"],
  ["Look at this screenshot and tell me what the error dialog says.", "describe_image"],
  ["Describe this photo of the router label.", "describe_image"],
  ["Analyze this image file and list the labels in it.", "describe_image"],
  ["Describe the image attached to the bug report.", "describe_image"],
  ["Does the vision model read the numbers on this jpg?", "describe_image"],
];

// Coding prompts that need no dormant tool. Includes near misses: "image", "png", "search the codebase", "remember to".
const NEGATIVE: string[] = [
  "Refactor the parser function to remove the duplicated branch.",
  "Write a unit test for the date formatter.",
  "Rename the variable userId to accountId across the module.",
  "Why is this loop not terminating? Look at the counter update.",
  "Add a timeout to the HTTP client in lib/net.ts.",
  "Explain what this regex matches and simplify it.",
  "Fix the off-by-one error in the pagination helper.",
  "Update the README install section for the new flag.",
  "Make the config loader return defaults when the file is missing.",
  "Run the linter and fix the reported warnings in utils.",
  "Convert this callback code to async and await.",
  "The build fails with a type error in routes.ts, please fix it.",
  "Add input validation to the create-user endpoint.",
  "Deploy the new image to the staging namespace.",
  "Search the codebase for every call to parseConfig and list the files.",
  "Remember to keep the public API stable when you rename this.",
  "Delegate nothing here; just fix the failing assertion in parser.test.ts.",
  "What does the reducer do when the action type is unknown?",
  "Create a migration that adds an index on created_at.",
  "Show the git diff for the last commit and summarize it.",
  "Profile the hot loop and reduce allocations in the encoder.",
  "Explain the difference between a mutex and a semaphore in one paragraph.",
  "The web app login form double-submits; fix the handler.",
  "Read the page of the spec about pagination, then implement the helper.",
  "Check the types in the store module before the refactor.",
  "Why does the png encoder in tools/ use a fixed buffer?",
];

test("the labelled set has at least 20 positives and 20 negatives", () => {
  assert.ok(POSITIVE.length >= 20);
  assert.ok(NEGATIVE.length >= 20);
});

test("every positive activates its bundle", () => {
  const missed = POSITIVE.filter(([prompt, id]) => !matchBundles(prompt).some((b) => b.id === id)).map(([p]) => p);
  assert.deepEqual(missed, []);
});

test("false activation on the negative set", (t) => {
  const falsely = NEGATIVE.filter((prompt) => matchBundles(prompt).length > 0);
  const rate = falsely.length / NEGATIVE.length;
  t.diagnostic(`negatives ${NEGATIVE.length}, activated ${falsely.length}, rate ${(100 * rate).toFixed(1)}%`);
  for (const prompt of falsely) t.diagnostic(`  false: ${prompt} -> ${matchBundles(prompt).map((b) => b.id).join(",")}`);
});

test("a phrase matches on word boundaries only", () => {
  assert.deepEqual(matchBundles("The mcpx tool is broken."), []);
  assert.deepEqual(matchBundles("Use the MCP server."), [BUNDLES.find((b) => b.id === "mcp")]);
});

test("the dormant set is exactly the thirteen tools: the bundles plus their two loaders", () => {
  assert.deepEqual(
    [...DORMANT_TOOLS].sort(),
    ["bg_wait", "contact_supervisor", "describe_image", "fetch_content", "get_search_content", "mcp", "source_check", "subagent", "subagent_supervisor", "subagents_enable", "vcc_recall", "web_enable", "web_search"].sort(),
  );
});

test("toolsFor lists each bundle's tools once", () => {
  assert.deepEqual(toolsFor([...BUNDLES, ...BUNDLES]).length, DORMANT_TOOLS.length);
});

test("nextActiveSet drops dormant tools, keeps other tools, adds the activation", () => {
  const active = ["read", "bash", "edit", "write", "subagent", "web_search", "voice_speak", "tool_search"];
  assert.deepEqual(nextActiveSet(active, ["tool_search", "mcp"]), ["read", "bash", "edit", "write", "voice_speak", "tool_search", "mcp"]);
});

test("a pasted image path alone does not activate describe_image on a vision model", () => {
  const pasted = "The user refers to attached images by number.\n[Image #1: /home/x/.cache/tmp/pi-clipboard-abc.png] why did the cache get busted";
  const textOnly = BUNDLES;
  const visionUsable = BUNDLES.filter((b) => b.id !== "describe_image");
  assert.ok(matchBundles(pasted, textOnly).some((b) => b.id === "describe_image"), "text-only model still gets the bundle");
  assert.equal(matchBundles(pasted, visionUsable).some((b) => b.id === "describe_image"), false, "vision model does not");
});
