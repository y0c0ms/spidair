// Prints Pi's SessionManager.open(<file>).buildSessionContext() as JSON: the expected output for the Rust tests,
// and the Node side of the resume measurement.
//   node pi_context.mjs <session.jsonl>          JSON on stdout
//   node pi_context.mjs <session.jsonl> --time   only "open+build_context <ms> ms, <n> messages" on stderr
// The Pi build is taken from $SPIDAIR_HARNESS (default ~/projects/spidair-dev). spidair's in-memory slimming of
// old entries is turned off so the context is Pi's own.
import { homedir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

process.env.SPIDAIR_SESSION_SLIM = "0";
const harness = process.env.SPIDAIR_HARNESS ?? join(homedir(), "projects/spidair-dev");
const module = join(harness, "node_modules/@earendil-works/pi-coding-agent/dist/core/session-manager.js");
const { SessionManager } = await import(pathToFileURL(module).href);
const t0 = performance.now();
const context = SessionManager.open(process.argv[2]).buildSessionContext();
const ms = performance.now() - t0;
if (process.argv[3] === "--time") {
	process.stderr.write(`open+build_context ${ms.toFixed(1)} ms, ${context.messages.length} messages\n`);
} else {
	process.stdout.write(JSON.stringify(context));
}
