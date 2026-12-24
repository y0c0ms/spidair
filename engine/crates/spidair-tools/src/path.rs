//! Path resolution for tool arguments, as Pi's `path-utils.js` and `utils/paths.js`: unicode spaces become plain
//! spaces, a leading `@` is dropped, `~` is the home directory, `file://` URLs are paths, relative paths resolve
//! against the session cwd, `.` and `..` are folded lexically (like Node's `path.resolve`).

use std::path::{Component, Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

/// Unicode space characters Pi replaces with a plain space (`[\u00A0\u2000-\u200A\u202F\u205F\u3000]`).
fn is_unicode_space(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// Expands a tool path argument without resolving it: unicode spaces, `@` prefix, `~`, `file://` (Pi's `expandPath`).
pub fn expand_path(input: &str) -> PathBuf {
    let spaced: String = input
        .chars()
        .map(|c| if is_unicode_space(c) { ' ' } else { c })
        .collect();
    let s = spaced.strip_prefix('@').unwrap_or(&spaced);
    let s = if cfg!(windows) {
        windows_shell_path(s)
    } else {
        s.to_owned()
    };
    expand_home(&s)
}

fn expand_home(s: &str) -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    if s == "~" {
        return home;
    }
    if let Some(rest) = s
        .strip_prefix("~/")
        .or_else(|| s.strip_prefix("~\\").filter(|_| cfg!(windows)))
    {
        return home.join(rest);
    }
    if let Some(url) = s.strip_prefix("file://") {
        let path = url.strip_prefix("localhost").unwrap_or(url);
        return PathBuf::from(file_url_path(path, cfg!(windows)));
    }
    PathBuf::from(s)
}

/// The path of a `file://` URL (after `localhost`), decoded. On Windows `/C:/x` is `C:/x`; any other rooted path
/// stays rooted (`/tmp/x` is `\tmp\x`, on the current drive), as Node's `fileURLToPath` does.
fn file_url_path(path: &str, windows: bool) -> String {
    let decoded = percent_decode(path);
    let b = decoded.as_bytes();
    if windows && b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        decoded[1..].to_owned()
    } else {
        decoded
    }
}

/// Decodes `%XX` escapes of a `file://` URL path (invalid escapes stay as they are).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Git Bash, MSYS, Cygwin and WSL drive paths (`/c/x`, `/mnt/c/x`, `/cygdrive/c/x`) as Windows paths (`C:\x`).
fn windows_shell_path(s: &str) -> String {
    if !s.starts_with('/') || s.starts_with("//") || s.contains('\\') {
        return s.to_owned();
    }
    let rest = &s[1..];
    let rest = rest
        .strip_prefix("mnt/")
        .or_else(|| rest.strip_prefix("cygdrive/"))
        .unwrap_or(rest);
    let mut parts = rest.splitn(2, '/');
    let drive = parts.next().unwrap_or_default();
    if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() {
        return s.to_owned();
    }
    let suffix = parts.next().unwrap_or_default().replace('/', "\\");
    format!("{}:\\{suffix}", drive.to_ascii_uppercase())
}

/// Folds `.` and `..` without touching the filesystem (Node's `path.resolve` normalisation).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Resolves a tool path argument against `cwd` (Pi's `resolveToCwd`).
pub fn resolve_to_cwd(input: &str, cwd: &Path) -> PathBuf {
    let path = expand_path(input);
    if path.is_absolute() {
        return normalize(&path);
    }
    let cwd = expand_home(&cwd.to_string_lossy());
    let base = if cwd.is_absolute() {
        cwd
    } else {
        std::env::current_dir().unwrap_or_default().join(cwd)
    };
    normalize(&base.join(path))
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

    fn home() -> PathBuf {
        std::env::home_dir().unwrap()
    }

    #[test]
    fn expands_like_pi() {
        assert_eq!(expand_path("~"), home());
        assert_eq!(expand_path("~/a/b"), home().join("a/b"));
        assert_eq!(expand_path("@src/x.rs"), PathBuf::from("src/x.rs"));
        assert_eq!(expand_path("a\u{00A0}b\u{3000}c"), PathBuf::from("a b c"));
        assert_eq!(expand_path("file:///tmp/a%20b"), PathBuf::from("/tmp/a b"));
        assert_eq!(expand_path("file://localhost/x%zz"), PathBuf::from("/x%zz"));
        assert_eq!(expand_path("~user/x"), PathBuf::from("~user/x"));
    }

    #[test]
    fn file_url_paths_per_platform() {
        assert_eq!(file_url_path("/C:/x%20y", true), "C:/x y");
        assert_eq!(file_url_path("/c:/x", false), "/c:/x");
        assert_eq!(file_url_path("/tmp/a%20b", true), "/tmp/a b");
        assert_eq!(file_url_path("/tmp/a%20b", false), "/tmp/a b");
        assert_eq!(file_url_path("/C", true), "/C");
    }

    #[test]
    fn resolves_against_cwd() {
        // An absolute cwd on this platform (`/work/proj` on Unix, `D:\work\proj` on Windows) and its root.
        let cwd = std::env::current_dir().unwrap().join("work").join("proj");
        let root = cwd.ancestors().last().unwrap();
        assert_eq!(resolve_to_cwd("src/../lib/./a.rs", &cwd), cwd.join("lib").join("a.rs"));
        // A rooted path without a drive is rooted on the current drive (Node's `path.resolve` on Windows too).
        assert_eq!(resolve_to_cwd("/etc/../x", &cwd), root.join("x"));
        assert_eq!(resolve_to_cwd(&"../".repeat(64), &cwd), root);
        assert_eq!(resolve_to_cwd(".", &cwd), cwd);
        assert_eq!(resolve_to_cwd("~/x", &cwd), home().join("x"));
        assert_eq!(resolve_to_cwd("x", Path::new("~")), home().join("x"));
        let rel = resolve_to_cwd("x", Path::new("rel"));
        assert_eq!(rel, std::env::current_dir().unwrap().join("rel/x"));
    }

    #[test]
    fn windows_shell_paths() {
        assert_eq!(windows_shell_path("/c/Users/x"), "C:\\Users\\x");
        assert_eq!(windows_shell_path("/mnt/d"), "D:\\");
        assert_eq!(windows_shell_path("/cygdrive/e/a/b"), "E:\\a\\b");
        assert_eq!(windows_shell_path("/usr/bin"), "/usr/bin");
        assert_eq!(windows_shell_path("//server/share"), "//server/share");
        assert_eq!(windows_shell_path("rel/c"), "rel/c");
        assert_eq!(windows_shell_path("/c\\x"), "/c\\x");
        assert_eq!(
            windows_shell_path("/c/a\\b"),
            "/c/a\\b",
            "a backslash: not a shell's path"
        );
        assert_eq!(windows_shell_path("xc/foo"), "xc/foo", "a relative path");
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
