// Regression for the curious end. Runs the real speaker and the real sox binary on a fixture render, so the chain is
// tested, not a plan. Skipped when sox is not installed. The checks:
//   - no full-scale samples in the final file (Piper output is close to full scale, the test input is too)
//   - the final sample is zero (the 20 ms end fade): no click on stop
//   - no step between samples much larger than the usual step, anywhere, and none in the last 0.1 s
//   - no rise processing: the curious question runs stage 1 and the last pass only, and no sox call trims or pitches
//     a piece of the end
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { WavCache } from "./cache.ts";
import { findOnPath } from "./player.ts";
import { Speaker, spawnRunner, type Runner } from "./speaker.ts";
import { defaultTable, loadTable, planSentence, type Label } from "./table.ts";

const here = dirname(fileURLToPath(import.meta.url));
const FAKE_PIPER = join(here, "fixtures", "fake-piper.sh");
const STUDIO_TABLE = join(here, "..", "..", "voice", "studio", "emotion-table.json");
const RATE = 22050;
const SOX = findOnPath("sox", process.env.PATH ?? "");
const SKIP = SOX === null ? "sox is not installed" : false;

// A harmonic voice at 200 Hz with a soft attack and release, peaking at 0.92 (about -0.7 dBFS, like Piper's loud output).
function fixture(seconds: number): Int16Array {
  const n = Math.round(seconds * RATE);
  const out = new Int16Array(n);
  for (let i = 0; i < n; i++) {
    const t = i / RATE;
    const attack = Math.min(1, t / 0.05);
    const release = Math.min(1, (seconds - t) / 0.08);
    let v = 0;
    for (let h = 1; h <= 8; h++) v += Math.sin(2 * Math.PI * 200 * h * t) / h;
    out[i] = Math.round(v * 0.3 * 0.92 * attack * release * 32767);
  }
  return out;
}

function writeWav(path: string, pcm: Int16Array): void {
  const data = Buffer.from(pcm.buffer, pcm.byteOffset, pcm.byteLength);
  const header = Buffer.alloc(44);
  header.write("RIFF", 0, "ascii");
  header.writeUInt32LE(36 + data.length, 4);
  header.write("WAVE", 8, "ascii");
  header.write("fmt ", 12, "ascii");
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(1, 20);
  header.writeUInt16LE(1, 22);
  header.writeUInt32LE(RATE, 24);
  header.writeUInt32LE(RATE * 2, 28);
  header.writeUInt16LE(2, 32);
  header.writeUInt16LE(16, 34);
  header.write("data", 36, "ascii");
  header.writeUInt32LE(data.length, 40);
  writeFileSync(path, Buffer.concat([header, data]));
}

function readPcm(path: string): Int16Array {
  const buf = readFileSync(path);
  let offset = 12;
  while (offset + 8 <= buf.length) {
    const id = buf.toString("ascii", offset, offset + 4);
    const size = buf.readUInt32LE(offset + 4);
    if (id === "data") {
      const bytes = buf.subarray(offset + 8, offset + 8 + size);
      return new Int16Array(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength));
    }
    offset += 8 + size + (size % 2);
  }
  throw new Error("no data chunk");
}

function steps(pcm: Int16Array): number[] {
  const out: number[] = [];
  for (let i = 1; i < pcm.length; i++) out.push(Math.abs(pcm[i] - pcm[i - 1]));
  return out;
}

function percentile99(values: number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.floor(sorted.length * 0.99)];
}

// Runs one sentence through the real speaker and sox, with the fixture as Piper's output.
async function render(label: Label, sentence: string, seconds: number): Promise<{ played: Int16Array; messages: string[]; failed: number; soxCalls: string[][] }> {
  const dir = mkdtempSync(join(tmpdir(), "voice-effects-"));
  try {
    const source = join(dir, "source.wav");
    writeWav(source, fixture(seconds));
    const played: string[] = [];
    const messages: string[] = [];
    const soxCalls: string[][] = [];
    const run: Runner = (argv, options) => {
      if (argv.includes("-q") && argv[0] === SOX) soxCalls.push(argv.slice(1));
      return spawnRunner(argv, options);
    };
    const speaker = new Speaker({
      piper: [FAKE_PIPER],
      model: join(dir, "voice.onnx"),
      cache: new WavCache(join(dir, "cache"), { maxBytes: 50 * 2 ** 20, maxFiles: 100 }),
      tmpDir: join(dir, "tmp"),
      sox: SOX,
      run,
      play: async (file) => {
        played.push(file);
      },
      env: { FAKE_PIPER_SOURCE: source },
      log: (message) => {
        messages.push(message);
      },
    });
    const table = label === "curious" ? loadTable(STUDIO_TABLE) : defaultTable();
    speaker.enqueue([{ text: sentence, label, params: planSentence(table, label, true).params }]);
    await speaker.drain();
    assert.equal(played.length, 1, "one wav played");
    return { played: readPcm(played[0]), messages, failed: speaker.stats.failed, soxCalls };
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("curious question: no clipping, no end click, no spike, and no rise processing", { skip: SKIP }, async () => {
  const { played, messages, failed, soxCalls } = await render("curious", "Did the migration finish without any errors?", 2.2);
  assert.equal(failed, 0, "no sox or Piper failure");
  assert.deepEqual(messages, [], "nothing logged");

  let clipped = 0;
  for (const v of played) if (v >= 32767 || v <= -32768) clipped++;
  assert.equal(clipped, 0, "no full-scale samples");

  const last = played[played.length - 1];
  assert.ok(Math.abs(last) <= 16, `final sample ${last} is a click, not zero`);

  const d = steps(played);
  const typical = percentile99(d) || 1;
  const worst = Math.max(...d);
  assert.ok(worst <= 4 * typical, `largest step ${worst} is more than 4 times the 99th percentile ${typical}`);
  const tail = d.slice(d.length - Math.round(0.1 * RATE));
  assert.ok(Math.max(...tail) <= 4 * typical, "no spike in the last 0.1 s");

  assert.equal(soxCalls.length, 2, `stage 1 and the last pass only, got ${soxCalls.length} sox calls`);
  assert.ok(soxCalls.every((args) => !args.includes("trim")), "no piece of the end is cut out");
});

test("a short question (0.15 s) renders with the same two passes and no click at the end", { skip: SKIP }, async () => {
  const { played, messages, failed, soxCalls } = await render("curious", "Ready?", 0.15);
  assert.equal(failed, 0, "no sox failure on a short sentence");
  assert.deepEqual(messages, []);
  assert.equal(soxCalls.length, 2);
  assert.ok(Math.abs(played[played.length - 1]) <= 16, `final sample ${played[played.length - 1]} is a click, not zero`);
});
