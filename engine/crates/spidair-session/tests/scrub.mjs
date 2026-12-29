// Scrubs a real session for use as a fixture: every string value becomes "x" repeated (up to 8 times, empty stays
// empty), except the structural fields the session tree and context depend on; arrays keep their first 4 items and
// objects nested deeper than 6 levels become {}; ids are renumbered consistently (`id1`, `id2`, ...). Keys, numbers
// and shapes stay.
//   node scrub.mjs <in.jsonl> [first N lines] > out.jsonl
import { readFileSync } from "node:fs";

const KEEP = new Set(["type", "role", "customType", "provider", "model", "modelId", "api", "stopReason", "toolName",
	"timestamp", "thinkingLevel", "mimeType", "name", "version"]);
const IDS = new Set(["id", "parentId", "toolCallId", "firstKeptEntryId", "targetId", "fromId"]);
const ids = new Map();
const renumber = (id) => {
	if (!ids.has(id)) ids.set(id, `id${ids.size + 1}`);
	return ids.get(id);
};
const scrub = (v, key, depth = 0) => {
	if (typeof v === "string" && IDS.has(key)) return renumber(v);
	if (typeof v === "string") return KEEP.has(key) ? v : "x".repeat(Math.min(v.length, 8));
	if (Array.isArray(v)) return v.slice(0, 4).map((x) => scrub(x, key, depth + 1));
	if (v && typeof v === "object") {
		if (depth > 6) return {};
		return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, scrub(x, k, depth + 1)]));
	}
	return v;
};
const lines = readFileSync(process.argv[2], "utf8").split("\n").filter((l) => l.trim());
const n = Number(process.argv[3] ?? lines.length);
for (const line of lines.slice(0, n)) {
	let out;
	try {
		const e = scrub(JSON.parse(line), "");
		if (e.type === "session") e.cwd = "/work";
		out = JSON.stringify(e);
	} catch {
		out = line.replace(/./g, "x");
	}
	process.stdout.write(`${out}\n`);
}
