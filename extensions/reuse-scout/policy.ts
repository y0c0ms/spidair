// License policy: the allow list of engine/deny.toml and the SPDX expression check. Pure, no I/O.

export const DEFAULT_ALLOW: readonly string[] = [
  "MIT",
  "Apache-2.0",
  "Apache-2.0 WITH LLVM-exception",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "ISC",
  "Zlib",
  "Unicode-3.0",
  "Unicode-DFS-2016",
  "MPL-2.0",
  "CC0-1.0",
  "Unlicense",
  "BSL-1.0",
  "CDLA-Permissive-2.0",
];

// Reads the `allow = [...]` array of the [licenses] table of a deny.toml text.
export function readDenyAllow(text: string): string[] {
  let inLicenses = false;
  let body = "";
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.replace(/#.*$/, "");
    const header = line.match(/^\s*\[([^\]]+)\]\s*$/);
    if (header) {
      inLicenses = header[1].trim() === "licenses";
      continue;
    }
    if (inLicenses) body += line + "\n";
  }
  const arr = body.match(/allow\s*=\s*\[([\s\S]*?)\]/);
  if (!arr) return [];
  return [...arr[1].matchAll(/"([^"]*)"/g)].map((m) => m[1]);
}

// True when the SPDX expression is allowed. OR: any alternative; AND: all terms; "X WITH Y": full string or X allowed.
export function licenseAllowed(expr: string | undefined, allow: readonly string[]): boolean {
  if (expr === undefined) return false;
  // SPDX ids never contain parentheses, so grouping is dropped before splitting.
  const e = expr.replace(/[()]/g, " ").replace(/\s+/g, " ").trim();
  if (e === "") return false;
  return e.split(" OR ").some((alt) => {
    const terms = alt.split(" AND ").map((t) => t.trim());
    return terms.every((term) => termAllowed(term, allow));
  });
}

function termAllowed(term: string, allow: readonly string[]): boolean {
  const t = term.trim();
  if (t === "") return false;
  if (allow.includes(t)) return true;
  const with_ = t.indexOf(" WITH ");
  if (with_ >= 0) {
    const base = t.slice(0, with_).trim();
    return allow.includes(base);
  }
  return false;
}
