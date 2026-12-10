import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { buildIndex, capText, estimateTokens, MAX_CHARS, MAX_TOKENS, parseTriggers, search, stripFrontmatter, THRESHOLD, topAboveThreshold, type SkillDoc } from "./match.ts";

const HERE = dirname(fileURLToPath(import.meta.url));
const SKILLS = join(HERE, "..", "..", "skills-homelab");

function loadShipped(): SkillDoc[] {
  return readdirSync(SKILLS).map((dir) => {
    const path = join(SKILLS, dir, "SKILL.md");
    const text = readFileSync(path, "utf8");
    const front = text.match(/^---\n([\s\S]*?)\n---/)?.[1] ?? "";
    const description = front.match(/^description:\s*"?(.*?)"?$/m)?.[1] ?? "";
    return { name: dir, description, triggers: parseTriggers(text) };
  });
}

// Labelled set, written before the test ran. Each positive names the homelab skill it should match.
const POSITIVE: [string, string][] = [
  ["Run kubectl get pods against the k3s API from this machine.", "cluster-access"],
  ["How do I ssh into the worker node and use sudo there?", "cluster-access"],
  ["The WireGuard tunnel is down, so check the k3s API token next.", "cluster-access"],
  ["Which node should the new Ollama workload run on?", "cluster-topology"],
  ["List the namespaces and the CronJobs in the cluster layout.", "cluster-topology"],
  ["I am adding a crypto library, which key exchange should it use?", "crypto-policy"],
  ["Choose a signature algorithm for the post-quantum signing service.", "crypto-policy"],
  ["Deploy the containerized app to k3s with podman.", "deploying-apps"],
  ["Roll out the new release of the app to the cluster registry.", "deploying-apps"],
  ["Edit the manifests in the gitops repo and commit the change.", "gitops-workflow"],
  ["Sync the ArgoCD app once the pre-commit gate passes.", "gitops-workflow"],
  ["What is in the ops-folder12 workspace and where are the runbooks?", "homelab-overview"],
  ["Orient me in this repo: which script runs the backup?", "homelab-overview"],
  ["Add a hostname route in nginx-proxy-manager for the new service.", "ingress-npm"],
  ["Expose the internal endpoint port through the LAN ACL.", "ingress-npm"],
  ["Before you report, verify the live state and write the report in English.", "working-style"],
  ["Give me an honest assessment of the working setup.", "working-style"],
  ["Check the cluster-access permission boundaries before I use sudo.", "cluster-access"],
  ["Ship this app to the homelab registry.", "deploying-apps"],
  ["Which cryptography policy applies when I configure key negotiation?", "crypto-policy"],
];

// Coding prompts that need no skill, plus near misses ("crypto-js", "deploy a button", "node stream").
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
  "Deploy the new button component to the storybook page.",
  "Explain how the crypto-js library encodes base64 strings.",
  "Profile the hot loop and reduce allocations in the encoder.",
  "Explain the difference between a mutex and a semaphore in one paragraph.",
  "Sync the scroll position of the two panels in the editor.",
  "Explain how a node stream handles backpressure in this function.",
  "Write the changelog entry for the parser fix.",
];

test("trigger lists are read from the frontmatter", () => {
  assert.deepEqual(parseTriggers('---\nname: x\ntriggers: ["kubectl", \'deploy\']\n---\nbody'), ["kubectl", "deploy"]);
  assert.deepEqual(parseTriggers("---\nname: x\n---\nbody"), []);
});

test("the body loses its frontmatter", () => {
  assert.equal(stripFrontmatter("---\nname: x\n---\nBody line.\n"), "Body line.\n");
});

test("the threshold is 8 and passes at exactly 8", () => {
  assert.equal(THRESHOLD, 8);
  assert.deepEqual(topAboveThreshold([{ name: "a", score: 8 }]), { name: "a", score: 8 });
  assert.equal(topAboveThreshold([{ name: "a", score: 7.99 }]), undefined);
  assert.equal(topAboveThreshold([]), undefined);
});

test("only the top hit is considered for injection", () => {
  assert.equal(topAboveThreshold([{ name: "a", score: 5 }, { name: "b", score: 20 }]), undefined);
});

test("recall and false activation on the shipped skills", (t) => {
  const index = buildIndex(loadShipped());
  const missed: string[] = [];
  for (const [prompt, want] of POSITIVE) {
    const top = topAboveThreshold(search(index, prompt));
    if (top?.name !== want) missed.push(`${prompt} -> ${top?.name ?? "none"} (want ${want})`);
  }
  const falsely: string[] = [];
  for (const prompt of NEGATIVE) {
    const top = topAboveThreshold(search(index, prompt));
    if (top !== undefined) falsely.push(`${prompt} -> ${top.name} (${top.score.toFixed(2)})`);
  }
  t.diagnostic(`positives ${POSITIVE.length}, injected correctly ${POSITIVE.length - missed.length}`);
  for (const line of missed) t.diagnostic(`  missed: ${line}`);
  t.diagnostic(`negatives ${NEGATIVE.length}, injected ${falsely.length}, false activation ${((100 * falsely.length) / NEGATIVE.length).toFixed(1)}%`);
  for (const line of falsely) t.diagnostic(`  false: ${line}`);
});

test("a long body is cut to the token cap and keeps the full path", () => {
  const path = "/skills/long/SKILL.md";
  const body = Array.from({ length: 5000 }, (_, i) => `line ${i} of a long skill body`).join("\n");
  const text = capText(body, path);
  assert.ok(text.length <= MAX_CHARS, `length ${text.length} over ${MAX_CHARS}`);
  assert.ok(estimateTokens(text.length) <= MAX_TOKENS);
  assert.ok(text.includes(`Full file: ${path}`));
});

test("a short body passes through unchanged", () => {
  assert.equal(capText("short", "/x"), "short");
});

test("the cap is 1,200 tokens at chars / 3.9", () => {
  assert.equal(MAX_TOKENS, 1200);
  assert.equal(MAX_CHARS, 4680);
  assert.equal(estimateTokens(MAX_CHARS), 1200);
});
