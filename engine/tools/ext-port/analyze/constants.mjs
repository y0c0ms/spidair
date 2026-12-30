// constants.mjs: fixed sets and symbols of the analysis (no state, no TypeScript API).

/** Marker of a value that cannot be resolved to a JS literal. */
export const NOPE = Symbol("not-resolvable");

// Effects on ctx.ui and pi that spidair has a counterpart for (the rest are Unsupported or TODO).
export const MAPPED_PI = new Set([
  "on",
  "sendMessage",
  "sendUserMessage",
  "appendEntry",
  "registerTool",
  "registerCommand",
  "events.emit",
]);
export const MAPPED_CTX = new Set(["ui.notify", "ui.setStatus", "ui.setWidget", "abort"]);

export const RUST_KEYWORDS = new Set(
  "as break const continue crate else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while async await dyn abstract become box do final macro override priv typeof unsized virtual yield try gen".split(" "),
);
// Names the generated code uses itself: a Rust binding with one of these names would shadow them.
export const RESERVED_BINDINGS = new Set(["_", "event", "cx", "json", "serde_json", "truthy", "value", "answer", "args", "self", "name", "load", "command"]);
// Dialog members of ctx.ui (no spidair answer yet).
export const DIALOG_MEMBERS = new Set(["select", "confirm", "input", "custom", "editor"]);
// Words whose untranslated statement drops an exit (see translateBlock).
export const EXIT_WORD = /\b(return|throw|await)\b/;
// Value kinds a ternary arm may have, scalar kinds that format!/json! take as they are, and kinds usable in json!.
export const TERNARY_KINDS = new Set(["str", "num", "bool", "value"]);
export const SCALAR_KINDS = new Set(["str", "num", "bool"]);
export const SCALAR_OR_VALUE = new Set(["str", "num", "bool", "value"]);
