import { test } from "node:test";
import assert from "node:assert/strict";
import { createServer, type Server } from "node:http";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  connectionTest,
  detect,
  listenFromArgv,
  listenFromYaml,
  loadSavedLlamaSwap,
  modelIds,
  normalizeRoot,
  rootFromListen,
  runSetup,
  saveLlamaSwap,
  scanLocal,
  type SavedLlamaSwap,
  type SetupUi,
} from "./llama-swap.ts";

// A fake llama-swap on loopback: GET /v1/models and GET /running, like the real server.
async function fakeLlamaSwap(models: string[]): Promise<{ root: string; server: Server }> {
  const server = createServer((req, res) => {
    if (req.url === "/v1/models") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ object: "list", data: models.map((id) => ({ id, object: "model" })) }));
      return;
    }
    if (req.url === "/running") {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify([{ model: models[0], state: "ready" }]));
      return;
    }
    res.writeHead(404);
    res.end();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (typeof address !== "object" || address === null) throw new Error("no address");
  return { root: `http://127.0.0.1:${address.port}`, server };
}

// A loopback port with nothing listening: connections are refused at once.
async function deadRoot(): Promise<string> {
  const server = createServer();
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  await new Promise<void>((resolve) => server.close(() => resolve()));
  if (typeof address !== "object" || address === null) throw new Error("no address");
  return `http://127.0.0.1:${address.port}`;
}

const fetcher = (url: string, init: { signal: AbortSignal }) => fetch(url, init);

// Scripted dialogs. Each answer is taken in order. Titles and notices are recorded for assertions.
function scriptedUi(answers: { select?: (string | undefined)[]; input?: (string | undefined)[] }) {
  const selects = [...(answers.select ?? [])];
  const inputs = [...(answers.input ?? [])];
  const log = { selects: [] as { title: string; options: string[] }[], inputs: [] as string[], notices: [] as string[] };
  const ui: SetupUi = {
    async select(title, options) {
      log.selects.push({ title, options });
      return selects.shift();
    },
    async input(title) {
      log.inputs.push(title);
      return inputs.shift();
    },
    notify(message) {
      log.notices.push(message);
    },
  };
  return { ui, log };
}

function recorder() {
  const saved: SavedLlamaSwap[] = [];
  const registered: SavedLlamaSwap[] = [];
  return {
    saved,
    registered,
    deps: {
      save: (v: SavedLlamaSwap) => saved.push(v),
      register: (v: SavedLlamaSwap) => registered.push(v),
    },
  };
}

test("normalizeRoot: scheme added, trailing slash and /v1 dropped, junk rejected", () => {
  assert.equal(normalizeRoot("127.0.0.1:8080/v1/"), "http://127.0.0.1:8080");
  assert.equal(normalizeRoot("https://x.test/llama/v1"), "https://x.test/llama");
  assert.equal(normalizeRoot("  http://127.0.0.1:11435  "), "http://127.0.0.1:11435");
  assert.equal(normalizeRoot(""), undefined);
  assert.equal(normalizeRoot("http://"), undefined);
});

test("listen values: :port and 0.0.0.0 mean this machine", () => {
  assert.equal(rootFromListen(":8080"), "http://127.0.0.1:8080");
  assert.equal(rootFromListen("0.0.0.0:9000"), "http://127.0.0.1:9000");
  assert.equal(rootFromListen("10.0.0.5:9000"), "http://10.0.0.5:9000");
  assert.equal(listenFromArgv(["-listen", ":8080"]), ":8080");
  assert.equal(listenFromArgv(["--listen=0.0.0.0:9000"]), "0.0.0.0:9000");
  assert.equal(listenFromArgv(["-config", "x.yaml"]), undefined);
  assert.equal(listenFromYaml('models:\nlisten: "127.0.0.1:7070" # local\n'), '"127.0.0.1:7070"');
});

test("modelIds reads the OpenAI list and rejects anything else", () => {
  assert.deepEqual(modelIds({ data: [{ id: "a" }, { id: "b" }, { nope: 1 }] }), ["a", "b"]);
  assert.throws(() => modelIds({ error: "x" }));
  assert.throws(() => modelIds("text"));
});

test("scanLocal: a running llama-swap and its config file are candidates, read only", () => {
  // The code joins paths with the platform separator, so the test builds its paths the same way.
  const cfg = join("/home/u", ".config", "llama-swap", "config.yaml");
  const files: Record<string, string> = { [cfg]: "listen: 127.0.0.1:7070\n" };
  const scan = scanLocal({
    home: "/home/u",
    processArgvs: () => [["/usr/bin/llama-swap", "-listen", ":9090", "-config", "c.yaml"], ["/bin/sleep", "5"]],
    readText: (path) => files[path],
  });
  assert.deepEqual(scan.candidates, [
    { root: "http://127.0.0.1:9090", source: "running process" },
    { root: "http://127.0.0.1:7070", source: cfg },
  ]);
});

test("detection found: the fake server answers /v1/models and /running", async () => {
  const live = await fakeLlamaSwap(["qwen3.6-35b-fast", "inkling-2-mini"]);
  try {
    const found = await detect([live.root, await deadRoot()], fetcher, 800);
    assert.equal(found.length, 1);
    assert.equal(found[0].root, live.root);
    assert.deepEqual(found[0].models, ["qwen3.6-35b-fast", "inkling-2-mini"]);
    assert.deepEqual(found[0].running, ["qwen3.6-35b-fast"]);
  } finally {
    live.server.close();
  }
});

test("detection found, user accepts: the test passes, the URL and models are saved and registered", async () => {
  const live = await fakeLlamaSwap(["qwen3.6-35b-fast"]);
  try {
    const { ui, log } = scriptedUi({ select: [`Use ${live.root}`] });
    const rec = recorder();
    const saved = await runSetup(ui, { candidates: [live.root], probes: [], fetcher, ...rec.deps, timeoutMs: 800 });
    assert.deepEqual(saved, { baseUrl: live.root, models: ["qwen3.6-35b-fast"] });
    assert.deepEqual(rec.saved, [saved]);
    assert.deepEqual(rec.registered, [saved]);
    assert.ok(log.selects[0].title.includes(live.root), log.selects[0].title);
    assert.ok(log.selects[0].title.includes("qwen3.6-35b-fast"), log.selects[0].title);
    assert.ok(log.notices.some((n) => n.includes("connected, 1 models")), log.notices.join("|"));
  } finally {
    live.server.close();
  }
});

test("detection wrong, then corrected: the user types the right URL and the test passes", async () => {
  const wrong = await fakeLlamaSwap(["wrong-model"]);
  const right = await fakeLlamaSwap(["right-model"]);
  try {
    const { ui, log } = scriptedUi({ select: ["Type another URL"], input: [right.root] });
    const rec = recorder();
    const saved = await runSetup(ui, { candidates: [wrong.root], probes: [], fetcher, ...rec.deps, timeoutMs: 800 });
    assert.deepEqual(saved, { baseUrl: right.root, models: ["right-model"] });
    assert.deepEqual(rec.saved, [saved], "only the corrected URL is saved");
    assert.equal(log.inputs.length, 1);
  } finally {
    wrong.server.close();
    right.server.close();
  }
});

test("nothing found, then typed: the user types the URL and the test passes", async () => {
  const live = await fakeLlamaSwap(["typed-model"]);
  try {
    const { ui, log } = scriptedUi({ input: [live.root] });
    const rec = recorder();
    const saved = await runSetup(ui, { candidates: [await deadRoot()], probes: [], fetcher, ...rec.deps, timeoutMs: 800 });
    assert.deepEqual(saved, { baseUrl: live.root, models: ["typed-model"] });
    assert.equal(log.selects.length, 0, "nothing was found, so there was nothing to confirm");
    assert.ok(log.inputs[0].includes("No llama-swap found"), log.inputs[0]);
  } finally {
    live.server.close();
  }
});

test("user declines: Cancel saves nothing and registers nothing", async () => {
  const live = await fakeLlamaSwap(["qwen"]);
  try {
    const { ui } = scriptedUi({ select: ["Cancel"] });
    const rec = recorder();
    const saved = await runSetup(ui, { candidates: [live.root], probes: [], fetcher, ...rec.deps, timeoutMs: 800 });
    assert.equal(saved, undefined);
    assert.equal(rec.saved.length, 0);
    assert.equal(rec.registered.length, 0);
  } finally {
    live.server.close();
  }
});

test("a dialog left empty is a decline: nothing saved", async () => {
  const { ui } = scriptedUi({ input: [undefined] });
  const rec = recorder();
  assert.equal(await runSetup(ui, { candidates: [], probes: [], fetcher, ...rec.deps, timeoutMs: 800 }), undefined);
  assert.equal(rec.saved.length, 0);
});

test("connection test failure: the user can cancel, and nothing is saved", async () => {
  const dead = await deadRoot();
  const { ui, log } = scriptedUi({ input: [dead], select: ["Cancel"] });
  const rec = recorder();
  assert.equal(await runSetup(ui, { candidates: [], probes: [], fetcher, ...rec.deps, timeoutMs: 800 }), undefined);
  assert.equal(rec.saved.length, 0);
  assert.ok(log.notices.some((n) => n.startsWith("Connection test failed")), log.notices.join("|"));
});

test("connectionTest: one GET /v1/models, reports the error, never a value", async () => {
  const live = await fakeLlamaSwap(["m1"]);
  try {
    assert.deepEqual(await connectionTest(live.root, fetcher, 800), { ok: true, models: ["m1"] });
    const bad = await connectionTest(`${live.root}/nope`, fetcher, 800);
    assert.equal(bad.ok, false);
  } finally {
    live.server.close();
  }
});

test("saveLlamaSwap writes only its namespace and keeps the rest of the spidair config", () => {
  const dir = mkdtempSync(join(tmpdir(), "llama-swap-cfg-"));
  const path = join(dir, "config.json");
  writeFileSync(path, JSON.stringify({ "status-line": { icons: "ascii" }, "secret-guard": { mode: "block" } }));
  saveLlamaSwap({ baseUrl: "http://127.0.0.1:8080", models: ["a", "b"] }, path);
  const written = JSON.parse(readFileSync(path, "utf8"));
  assert.deepEqual(written["status-line"], { icons: "ascii" });
  assert.deepEqual(written["secret-guard"], { mode: "block" });
  assert.deepEqual(loadSavedLlamaSwap(path), { baseUrl: "http://127.0.0.1:8080", models: ["a", "b"] });
});

test("loadSavedLlamaSwap: no file is no entry; a broken file throws and is never overwritten", () => {
  const dir = mkdtempSync(join(tmpdir(), "llama-swap-missing-"));
  assert.equal(loadSavedLlamaSwap(join(dir, "none.json")), undefined);
  const broken = join(dir, "broken.json");
  writeFileSync(broken, "{ not json");
  assert.throws(() => loadSavedLlamaSwap(broken));
  assert.throws(() => saveLlamaSwap({ baseUrl: "http://x", models: [] }, broken));
  assert.equal(readFileSync(broken, "utf8"), "{ not json");
});

test("detect skips roots that do not answer, probes in parallel and returns in order", async () => {
  const live = await fakeLlamaSwap(["only"]);
  try {
    const found = await detect([await deadRoot(), live.root, live.root], fetcher, 800);
    assert.deepEqual(found.map((f) => f.root), [live.root]);
  } finally {
    live.server.close();
  }
});
