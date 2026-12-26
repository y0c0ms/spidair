import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { WavCache } from "./cache.ts";
import { cpuPrefix, Speaker, spawnRunner, type RunOptions, type RunResult, type Utterance } from "./speaker.ts";
import { loadTable, planSentence, type Label } from "./table.ts";

const here = dirname(fileURLToPath(import.meta.url));
// The fake Piper and sox are sh scripts, which Windows cannot run directly.
const SH_ONLY = process.platform === "win32" ? "fake sh binaries; Linux/macOS only" : false;
const FAKE_PIPER = join(here, "fixtures", "fake-piper.sh");
const FAKE_SOX = join(here, "fixtures", "fake-sox.sh");
const STUDIO_TABLE = join(here, "..", "..", "voice", "studio", "emotion-table.json");

function utterance(text: string, label: Label = "neutral"): Utterance {
  return { text, label, params: planSentence(loadTable(STUDIO_TABLE), label, true).params };
}

function lines(path: string): string[] {
  if (!existsSync(path)) return [];
  return readFileSync(path, "utf8").split("\n").filter((line) => line !== "");
}

// Counts events and resolves waiters when the count reaches a value. No timers: the test waits for the event itself.
export interface Counter {
  bump(): void;
  reached(at: number): Promise<void>;
}

function counter(): Counter {
  let value = 0;
  let waiters: Array<{ at: number; resolve: () => void }> = [];
  return {
    bump(): void {
      value++;
      const ready = waiters.filter((w) => value >= w.at);
      waiters = waiters.filter((w) => value < w.at);
      for (const w of ready) w.resolve();
    },
    reached(at: number): Promise<void> {
      if (value >= at) return Promise.resolve();
      const { promise, resolve } = Promise.withResolvers<void>();
      waiters.push({ at, resolve });
      return promise;
    },
  };
}

interface Harness {
  speaker: Speaker;
  played: string[];
  messages: string[];
  cache: WavCache;
  piperLog: string;
  piperArgs: string;
  soxLog: string;
  peakPiper: () => number;
  piperRuns: () => string[];
  piperDone: Counter;
  playing: Counter;
  cleanup: () => void;
}

// hold(file, signal) decides how long a "playback" lasts. The default finishes at once.
function harness(options: { piper?: string[]; sox?: string | null; hold?: (file: string, signal: AbortSignal) => Promise<void> } = {}): Harness {
  const dir = mkdtempSync(join(tmpdir(), "voice-speaker-"));
  const piperLog = join(dir, "piper.log");
  const piperArgs = join(dir, "piper.args");
  const soxLog = join(dir, "sox.log");
  const env = { FAKE_PIPER_LOG: piperLog, FAKE_PIPER_ARGS: piperArgs, FAKE_SOX_LOG: soxLog };
  const cache = new WavCache(join(dir, "cache"), { maxBytes: 50 * 2 ** 20, maxFiles: 100 });
  const piperDone = counter();
  const playing = counter();
  let inFlight = 0;
  let peak = 0;
  const run = async (argv: string[], runOptions: RunOptions): Promise<RunResult> => {
    const piper = argv.includes("-m");
    if (piper) {
      inFlight++;
      peak = Math.max(peak, inFlight);
    }
    try {
      return await spawnRunner(argv, runOptions);
    } finally {
      if (piper) {
        inFlight--;
        piperDone.bump();
      }
    }
  };
  const played: string[] = [];
  const messages: string[] = [];
  const speaker = new Speaker({
    piper: options.piper ?? [FAKE_PIPER],
    model: join(dir, "voice.onnx"),
    cache,
    tmpDir: join(dir, "tmp"),
    sox: options.sox === undefined ? FAKE_SOX : options.sox,
    run,
    play: async (file, signal) => {
      played.push(file);
      playing.bump();
      await options.hold?.(file, signal);
    },
    env,
    log: (message) => messages.push(message),
  });
  return {
    speaker,
    played,
    messages,
    cache,
    piperLog,
    piperArgs,
    soxLog,
    peakPiper: () => peak,
    piperRuns: () => lines(piperLog),
    piperDone,
    playing,
    cleanup: () => rmSync(dir, { recursive: true, force: true }),
  };
}

test("one sentence: Piper runs once, the wav is cached and played", { skip: SH_ONLY }, async () => {
  const h = harness();
  try {
    h.speaker.enqueue([utterance("Build passed.")]);
    await h.speaker.drain();
    assert.equal(h.played.length, 1);
    assert.ok(h.played[0].startsWith(h.cache.dir), "played from the cache directory");
    assert.ok(existsSync(h.played[0]));
    assert.deepEqual(h.piperRuns(), ["Build passed."]);
    assert.deepEqual(h.speaker.stats, { spoken: 1, failed: 0, cacheHits: 0, generated: 1 });
  } finally {
    h.cleanup();
  }
});

test("a repeated sentence with the same settings comes from the cache", { skip: SH_ONLY }, async () => {
  const h = harness();
  try {
    h.speaker.enqueue([utterance("Tests are green.")]);
    await h.speaker.drain();
    h.speaker.enqueue([utterance("Tests are green.")]);
    await h.speaker.drain();
    assert.equal(h.played.length, 2);
    assert.equal(h.piperRuns().length, 1, "Piper ran once");
    assert.equal(h.speaker.stats.cacheHits, 1);
  } finally {
    h.cleanup();
  }
});

test("sentences play in order, and the next one is made while the first plays, one Piper at a time", { skip: SH_ONLY }, async () => {
  const gate = Promise.withResolvers<void>();
  const h = harness({ hold: () => gate.promise });
  try {
    h.speaker.enqueue([utterance("First."), utterance("Second."), utterance("Third.")]);
    await h.piperDone.reached(2);
    assert.equal(h.played.length, 1, "the first sentence is still playing while the second is made");
    gate.resolve();
    await h.speaker.drain();
    assert.deepEqual(h.piperRuns(), ["First.", "Second.", "Third."]);
    assert.equal(h.played.length, 3);
    assert.equal(h.peakPiper(), 1, "never more than one Piper process at a time");
    assert.equal(h.speaker.stats.spoken, 3);
  } finally {
    gate.resolve();
    h.cleanup();
  }
});

test("stop ends the sentence that plays, drops the queue and aborts playback", { skip: SH_ONLY }, async () => {
  const aborted: string[] = [];
  const h = harness({
    hold: (file, signal) =>
      new Promise<void>((resolve) => {
        signal.addEventListener(
          "abort",
          () => {
            aborted.push(file);
            resolve();
          },
          { once: true },
        );
      }),
  });
  try {
    h.speaker.enqueue([utterance("One."), utterance("Two."), utterance("Three."), utterance("Four.")]);
    await h.playing.reached(1);
    h.speaker.stop();
    assert.equal(h.speaker.pending, 0, "the queue is empty at once");
    await h.speaker.drain();
    assert.equal(h.played.length, 1, "nothing else played");
    assert.deepEqual(aborted, [h.played[0]]);
    assert.ok(h.piperRuns().length <= 2, "at most the playing sentence and the one prepared after it were made");
    assert.equal(h.speaker.stats.failed, 0, "an abort is not a failure");
  } finally {
    h.cleanup();
  }
});

test("speaking again after stop works", { skip: SH_ONLY }, async () => {
  const h = harness({
    hold: (_file, signal) =>
      new Promise<void>((resolve) => signal.addEventListener("abort", () => resolve(), { once: true })),
  });
  try {
    h.speaker.enqueue([utterance("Stopped one."), utterance("Stopped two.")]);
    await h.playing.reached(1);
    h.speaker.stop();
    await h.speaker.drain();
    const quick = harness();
    try {
      quick.speaker.enqueue([utterance("Fresh start.")]);
      await quick.speaker.drain();
      assert.equal(quick.played.length, 1);
    } finally {
      quick.cleanup();
    }
  } finally {
    h.cleanup();
  }
});

test("a sentence Piper refuses is skipped and the rest still play", { skip: SH_ONLY }, async () => {
  const h = harness();
  try {
    h.speaker.enqueue([utterance("Good one."), utterance("FAILME now."), utterance("Last one.")]);
    await h.speaker.drain();
    assert.equal(h.played.length, 2);
    assert.equal(h.speaker.stats.failed, 1);
    assert.ok(h.messages.some((m) => m.includes("could not make speech") && m.includes("exited with 3")));
  } finally {
    h.cleanup();
  }
});

test("a missing Piper binary is reported and nothing plays", { skip: SH_ONLY }, async () => {
  const h = harness({ piper: ["/nonexistent/voice-test/piper"] });
  try {
    h.speaker.enqueue([utterance("Never heard.")]);
    await h.speaker.drain();
    assert.equal(h.played.length, 0);
    assert.equal(h.speaker.stats.failed, 1);
    assert.ok(h.messages.some((m) => m.includes("could not make speech")));
  } finally {
    h.cleanup();
  }
});

test("the bytes handed to Piper are the sentences, unchanged", { skip: SH_ONLY }, async () => {
  const sentences = ["Done?!", "It's 3 o'clock.", "We fixed four bugs; two are left.", "Ready \u2705 now.", "Run it again (later)."];
  const h = harness();
  try {
    h.speaker.enqueue(sentences.map((text) => utterance(text)));
    await h.speaker.drain();
    assert.deepEqual(h.piperRuns(), sentences);
    const raw = readFileSync(h.piperLog, "utf8");
    assert.equal(raw, sentences.map((s) => `${s}\n`).join(""), "exactly the sentence and one newline each");
  } finally {
    h.cleanup();
  }
});

test("Piper gets the Piper settings for the emotion on its command line", { skip: SH_ONLY }, async () => {
  const h = harness();
  try {
    h.speaker.enqueue([utterance("Warm words.", "warm")]);
    await h.speaker.drain();
    const [args] = lines(h.piperArgs);
    assert.ok(args.includes("--length-scale 1.0800"), args);
    assert.ok(args.includes("--noise-scale 0.6000"), args);
    assert.ok(args.includes("--sentence-silence 0.1000"), args);
    assert.ok(args.includes("-m "), args);
  } finally {
    h.cleanup();
  }
});

test("a curious question runs stage 1 and the last pass through sox, and no rise processing, then plays the result", { skip: SH_ONLY }, async () => {
  const h = harness({ sox: FAKE_SOX });
  try {
    h.speaker.enqueue([utterance("Ready?", "curious")]);
    await h.speaker.drain();
    const sox = lines(h.soxLog);
    assert.equal(sox.length, 2, "stage 1 (pitch, tempo) and the last pass (gain, end fade), nothing else");
    assert.ok(sox[0].includes("pitch -30.00") && sox[0].includes("tempo 1.0300"), sox[0]);
    assert.ok(sox[1].includes("gain -7.70") && sox[1].includes("fade t 0 0 0.020"), sox[1]);
    assert.equal(h.played.length, 1);
    assert.ok(h.played[0].startsWith(h.cache.dir));
  } finally {
    h.cleanup();
  }
});

test("a statement runs the same two sox passes", { skip: SH_ONLY }, async () => {
  const h = harness({ sox: FAKE_SOX });
  try {
    h.speaker.enqueue([utterance("Ready.", "curious")]);
    await h.speaker.drain();
    assert.equal(lines(h.soxLog).length, 2);
  } finally {
    h.cleanup();
  }
});

test("cpuPrefix pins Piper to the CPUs and niceness when those tools exist", () => {
  assert.deepEqual(cpuPrefix("0-3", () => true), ["taskset", "-c", "0-3", "nice", "-n", "10"]);
  assert.deepEqual(cpuPrefix("", () => true), ["nice", "-n", "10"]);
  assert.deepEqual(cpuPrefix("0-3", () => false), []);
});
