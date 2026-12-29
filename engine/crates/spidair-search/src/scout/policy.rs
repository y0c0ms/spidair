//! License policy: the allow list of `engine/deny.toml` and the SPDX expression check (port of Node `policy.ts`).
//! Pure, no I/O.

/// The allowed licenses in `engine/deny.toml`.
pub(crate) const DEFAULT_ALLOW: &[&str] = &[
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
    "MIT-0",
];

/// Reads the `allow = [...]` array of the `[licenses]` table of a deny.toml text.
#[cfg(test)]
pub(crate) fn read_deny_allow(text: &str) -> Vec<String> {
    let mut in_licenses = false;
    let mut body = String::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("");
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let header = &trimmed[1..trimmed.len() - 1];
            in_licenses = header.trim() == "licenses";
            continue;
        }
        if in_licenses {
            body.push_str(line);
            body.push('\n');
        }
    }
    let Some(at) = body.find("allow") else {
        return Vec::new();
    };
    let rest = &body[at + "allow".len()..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let after = &rest[open + 1..];
    let Some(close) = after.find(']') else {
        return Vec::new();
    };
    let arr = &after[..close];
    let mut out = Vec::new();
    let mut chars = arr.chars();
    while let Some(ch) = chars.next() {
        if ch != '"' {
            continue;
        }
        let mut value = String::new();
        for c in chars.by_ref() {
            if c == '"' {
                break;
            }
            value.push(c);
        }
        out.push(value);
    }
    out
}

/// crates.io writes `MIT/Apache-2.0` for an OR: a slash between SPDX ids reads as ` OR `, except after `WITH` or
/// with an empty side.
fn slash_to_or(expr: &str) -> String {
    let tokens: Vec<&str> = expr.split(' ').collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let prev_with = i > 0 && tokens[i - 1] == "WITH";
        if tok.contains('/') && !prev_with {
            let ids: Vec<&str> = tok.split('/').collect();
            if ids.iter().all(|id| !id.is_empty()) {
                out.push(ids.join(" OR "));
                i += 1;
                continue;
            }
        }
        out.push(tok.to_owned());
        i += 1;
    }
    out.join(" ")
}

fn term_allowed(term: &str, allow: &[String]) -> bool {
    let t = term.trim();
    if t.is_empty() {
        return false;
    }
    if allow.iter().any(|a| a == t) {
        return true;
    }
    if let Some((base, _)) = t.split_once(" WITH ") {
        return allow.iter().any(|a| a == base.trim());
    }
    false
}

/// True when the SPDX expression is allowed. OR: any alternative; AND: all terms; `X WITH Y`: the full string or X.
pub(crate) fn license_allowed(expr: Option<&str>, allow: &[String]) -> bool {
    let Some(expr) = expr else {
        return false;
    };
    // SPDX ids never contain parentheses, so grouping is dropped before splitting.
    let cleaned: String = expr
        .chars()
        .map(|c| if c == '(' || c == ')' { ' ' } else { c })
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let e = slash_to_or(&normalized);
    if e.is_empty() {
        return false;
    }
    e.split(" OR ")
        .any(|alt| alt.split(" AND ").map(str::trim).all(|term| term_allowed(term, allow)))
}

/// The default allow list as Strings (for [`license_allowed`]).
pub(crate) fn default_allow() -> Vec<String> {
    DEFAULT_ALLOW.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_allow_matches_deny_toml() {
        let deny = include_str!("../../../../deny.toml");
        let from_file = read_deny_allow(deny);
        let default = default_allow();
        assert_eq!(default, from_file);
        assert!(default.iter().any(|l| l == "Apache-2.0 WITH LLVM-exception"));
    }

    #[test]
    fn read_deny_allow_reads_only_the_licenses_table() {
        let text = "[bans]\nallow = [\"GPL\"]\n[licenses]\nversion = 2\nallow = [\n  \"MIT\", # comment\n  \"ISC\",\n]\n[sources]\nallow = [\"X\"]\n";
        assert_eq!(read_deny_allow(text), ["MIT", "ISC"]);
        assert_eq!(read_deny_allow("[bans]\n"), Vec::<String>::new());
    }

    #[test]
    #[expect(
        clippy::cognitive_complexity,
        reason = "the Node license table is checked in one test"
    )]
    fn license_expression_rules() {
        let allow: Vec<String> = ["MIT", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-3-Clause"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert!(!license_allowed(None, &allow));
        assert!(!license_allowed(Some(""), &allow));
        assert!(!license_allowed(Some("   "), &allow));
        assert!(license_allowed(Some("MIT"), &allow));
        assert!(!license_allowed(Some("GPL-3.0-only"), &allow));
        assert!(!license_allowed(Some("mit"), &allow));
        assert!(license_allowed(Some("MIT OR GPL-3.0-only"), &allow));
        assert!(!license_allowed(Some("GPL-3.0-only OR AGPL-3.0-only"), &allow));
        assert!(license_allowed(Some("MIT AND BSD-3-Clause"), &allow));
        assert!(!license_allowed(Some("MIT AND GPL-3.0-only"), &allow));
        assert!(license_allowed(Some("(MIT OR Apache-2.0)"), &allow));
        assert!(!license_allowed(Some("((GPL-2.0))"), &allow));
        assert!(!license_allowed(Some("()"), &allow));
        assert!(license_allowed(Some("Apache-2.0 WITH LLVM-exception"), &allow));
        assert!(license_allowed(Some("MIT WITH LLVM-exception"), &allow));
        assert!(!license_allowed(Some("GPL-2.0 WITH Classpath-exception-2.0"), &allow));
        assert!(!license_allowed(Some("GPL-2.0 OR (MIT AND ISC)"), &allow));
        assert!(license_allowed(Some("GPL-2.0 OR (MIT AND BSD-3-Clause)"), &allow));
        assert!(license_allowed(Some("Unlicense/MIT"), &allow));
        assert!(license_allowed(Some("MIT/Apache-2.0"), &allow));
        assert!(license_allowed(Some("GPL-3.0/MIT"), &allow));
        assert!(!license_allowed(Some("GPL-3.0/LGPL-2.1"), &allow));
        assert!(!license_allowed(Some("MIT AND GPL-3.0"), &allow));
        assert!(!license_allowed(Some("MIT/"), &allow));
        assert!(!license_allowed(Some("/MIT"), &allow));
        assert!(!license_allowed(Some("GPL-2.0 WITH LLVM-exception/MIT"), &allow));
    }
}
