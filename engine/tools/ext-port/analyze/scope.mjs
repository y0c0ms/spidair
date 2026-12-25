// scope.mjs: the names a statement list can see, and how each one translates.

/** Scope of translated names. Entries: let / payload / root / field / unavailable. Lookups walk the parent chain. */
export class Scope {
  constructor(parent) {
    this.parent = parent;
    this.map = new Map();
  }
  get(name) {
    for (let s = this; s; s = s.parent) if (s.map.has(name)) return s.map.get(name);
    return undefined;
  }
  set(name, entry) {
    this.map.set(name, entry);
  }
}

export const UNAVAILABLE = { kind: "unavailable" };
/** An unavailable name; `reason` says why (a host read, an import, the host clock), for the TODO report. */
export const unavailable = (reason) => (reason ? { kind: "unavailable", reason } : UNAVAILABLE);

// Value kinds whose Rust value is Copy (no clone needed when a binding is used twice).
const COPY_KINDS = new Set(["bool", "num"]);
/** Whether a Rust bool/number value is Copy (no clone needed when a binding is used twice). */
export const copyKind = (k) => COPY_KINDS.has(k);

/** A closure state field (let/const of the factory, as a struct field). */
export const isField = (e) => e?.kind === "field";
