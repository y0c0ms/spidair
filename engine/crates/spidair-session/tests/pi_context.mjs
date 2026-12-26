// Prints Pi's SessionManager.open(<file>).buildSessionContext() as JSON: the expected output for the Rust tests,
// and the Node side of the resume measurement.
//   node pi_context.mjs <session.jsonl>          JSON on stdout
//   node pi_context.mjs <session.jsonl> --time   only "open+build_context <ms> ms, <n> messages" on stderr
// The Pi build is the reference package of engine/tools/pi-ref (`npm ci` there), else $SPIDAIR_PI_ROOT (a
// node_modules directory), else that of the operator's checkout, else what the removed Node harness installed at the
// checkout's root.
import { existsSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const own = fileURLToPath(new URL("../../../tools/pi-ref/node_modules", import.meta.url));
const checkout = join(homedir(), "projects/spidair-dev");
const places = [own, join(checkout, "engine/tools/pi-ref/node_modules"), join(checkout, "node_modules")];
const root = process.env.SPIDAIR_PI_ROOT ?? places.find((place) => existsSync(place)) ?? own;
const module = join(root, "@earendil-works/pi-coding-agent/dist/core/session-manager.js");
const { SessionManager } = await import(pathToFileURL(module).href);
const t0 = performance.now();
const context = SessionManager.open(process.argv[2]).buildSessionContext();
const ms = performance.now() - t0;
if (process.argv[3] === "--time") {
	process.stderr.write(`open+build_context ${ms.toFixed(1)} ms, ${context.messages.length} messages\n`);
} else {
	process.stdout.write(JSON.stringify(context));
}
