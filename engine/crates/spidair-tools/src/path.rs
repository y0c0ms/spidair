//! Path resolution for tool arguments: the rule of [`spidair_types::path`] with this process's home directory, and the
//! spellings tried for a file to read that does not exist.

use std::path::{Path, PathBuf};

use spidair_types::path;
use unicode_normalization::UnicodeNormalization;

/// Expands a tool path argument without resolving it: unicode spaces, `@` prefix, `~`, `file://` (Pi's `expandPath`).
/// The rule is [`spidair_types::path`]'s, which the guard, the approval gate and the checkpoints read too.
pub fn expand_path(input: &str) -> PathBuf {
    path::expand(input, &home())
}

/// Resolves a tool path argument against `cwd` (Pi's `resolveToCwd`).
pub fn resolve_to_cwd(input: &str, cwd: &Path) -> PathBuf {
    path::resolve(input, cwd, &home())
}

/// How a result names the file at `abs` that the argument `input` gave: as it was given, but in full when an `@` at the start
/// was dropped. The model that meant a folder called `@types` would believe its file is there.
///
/// Windows drops the dots and spaces at the end of a file's name: then the name is the one on the disk.
pub(crate) fn named(input: &str, abs: &Path) -> String {
    if let Some(real) = name_on_disk(abs).filter(|_| cfg!(windows)) {
        return format!(
            "{} (Windows drops the dots and spaces at the end of a name)",
            real.display()
        );
    }
    match input.strip_prefix('@') {
        Some(rest) => format!("{} (the @ at the start is dropped; ./@{rest} keeps it)", abs.display()),
        None => input.to_owned(),
    }
}

/// `path` without the dots and spaces at the end of its name; `None` when it has none.
fn name_on_disk(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let kept = name.trim_end_matches(['.', ' ']);
    (kept != name && !kept.is_empty()).then(|| path.with_file_name(kept))
}

fn home() -> PathBuf {
    std::env::home_dir().unwrap_or_default()
}

/// Resolves a path to read; when it does not exist, tries the spellings macOS uses in screenshot names (narrow
/// no-break space before AM/PM, NFD, curly apostrophe) and returns the first that exists (Pi's `resolveReadPath`).
pub fn resolve_read_path(input: &str, cwd: &Path) -> PathBuf {
    let resolved = resolve_to_cwd(input, cwd);
    if resolved.exists() {
        return resolved;
    }
    let text = resolved.to_string_lossy().into_owned();
    let nfd: String = text.nfd().collect();
    let variants = [
        am_pm_variant(&text),
        nfd.clone(),
        curly_variant(&text),
        curly_variant(&nfd),
    ];
    variants
        .into_iter()
        .filter(|v| *v != text)
        .map(PathBuf::from)
        .find(|v| v.exists())
        .unwrap_or(resolved)
}

/// `" AM."` / `" PM."` (any case) with a narrow no-break space instead of the space.
fn am_pm_variant(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(' ') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        let marker = tail.get(..3).filter(|m| {
            let m = m.to_ascii_uppercase();
            m == "AM." || m == "PM."
        });
        out.push(if marker.is_some() { '\u{202F}' } else { ' ' });
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn curly_variant(s: &str) -> String {
    s.replace('\'', "\u{2019}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_like_pi() {
        assert_eq!(expand_path("~"), home());
        assert_eq!(expand_path("~/a/b"), home().join("a/b"));
        assert_eq!(expand_path("@src/x.rs"), PathBuf::from("src/x.rs"));
        assert_eq!(expand_path("a\u{00A0}b\u{3000}c"), PathBuf::from("a b c"));
        assert_eq!(expand_path("file:///srv/a%20b"), PathBuf::from("/srv/a b"));
        assert_eq!(expand_path("file://localhost/x%zz"), PathBuf::from("/x%zz"));
        assert_eq!(expand_path("~user/x"), PathBuf::from("~user/x"));
    }

    #[test]
    fn resolves_against_cwd() {
        // An absolute cwd on this platform (`/work/proj` on Unix, `D:\work\proj` on Windows) and its root.
        let cwd = std::env::current_dir().unwrap().join("work").join("proj");
        let root = cwd.ancestors().last().unwrap();
        assert_eq!(resolve_to_cwd("src/../lib/./a.rs", &cwd), cwd.join("lib").join("a.rs"));
        // A rooted path without a drive is rooted on the current drive (Node's `path.resolve` on Windows too).
        assert_eq!(resolve_to_cwd("/etc/../xx", &cwd), root.join("xx"));
        assert_eq!(resolve_to_cwd(&"../".repeat(64), &cwd), root);
        assert_eq!(resolve_to_cwd(".", &cwd), cwd);
        assert_eq!(resolve_to_cwd("~/x", &cwd), home().join("x"));
        assert_eq!(resolve_to_cwd("x", Path::new("~")), home().join("x"));
        let rel = resolve_to_cwd("x", Path::new("rel"));
        assert_eq!(rel, std::env::current_dir().unwrap().join("rel/x"));
    }

    #[test]
    fn windows_drops_the_end_of_a_name() {
        let on_disk = |name: &str| name_on_disk(&Path::new("d. ").join(name));
        assert_eq!(on_disk("trail.txt. "), Some(Path::new("d. ").join("trail.txt")));
        assert_eq!(on_disk("a..txt"), None);
        assert_eq!(on_disk(" . "), None);
        let abs = std::env::temp_dir().join("trail.txt. ");
        let shown = named("trail.txt. ", &abs);
        if cfg!(windows) {
            assert!(
                shown.starts_with(&format!("{} (Windows", abs.with_file_name("trail.txt").display())),
                "{shown}"
            );
        } else {
            assert_eq!(shown, "trail.txt. ");
        }
    }

    #[test]
    fn read_path_variants() {
        let dir = tempfile::tempdir().unwrap();
        let shot = "Screenshot 2024 at 10.00.00\u{202F}AM.png";
        std::fs::write(dir.path().join(shot), "x").unwrap();
        std::fs::write(dir.path().join("Capture d\u{2019}e\u{0301}cran.png"), "x").unwrap();
        std::fs::write(dir.path().join("plain.txt"), "x").unwrap();
        let got = resolve_read_path("Screenshot 2024 at 10.00.00 AM.png", dir.path());
        assert_eq!(got, dir.path().join(shot));
        let got = resolve_read_path("Capture d'\u{e9}cran.png", dir.path());
        assert_eq!(got, dir.path().join("Capture d\u{2019}e\u{0301}cran.png"));
        assert_eq!(resolve_read_path("plain.txt", dir.path()), dir.path().join("plain.txt"));
        assert_eq!(
            resolve_read_path("none 1 pm.txt", dir.path()),
            dir.path().join("none 1 pm.txt")
        );
        assert_eq!(am_pm_variant("a pm.b PM. c"), "a\u{202F}pm.b\u{202F}PM. c");
    }
}
