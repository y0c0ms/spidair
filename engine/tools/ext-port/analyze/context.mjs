// context.mjs: how the analysis modules reach each other.
//
// analyzeOnce (port-analyze.mjs) builds one context object C. It holds the source file, the scan results (scan.mjs),
// and the shared containers (fields, handlers, totals, ...). Each module exports an installer `installX(C)` that
// defines its functions and returns them; the entry point copies them into C. A function that another module defines
// is called through `late(C, names)`, which forwards to C at call time (the installers run in no fixed order).

/**
 * Forwarders for functions that another module installs into C. Each call looks the function up on C when it runs.
 * @param {object} C the analysis context
 * @param {string[]} names function names of C
 * @returns {Record<string, (...args: unknown[]) => unknown>}
 */
export function late(C, names) {
  const out = {};
  for (const name of names) out[name] = (...args) => C[name](...args);
  return out;
}
