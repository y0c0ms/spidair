//! What the `path` argument of a file tool names, as Pi's `path-utils.js` and `utils/paths.js` read it: unicode spaces become
//! plain spaces, a leading `@` is dropped, `~` is the home directory, `file://` URLs are paths, relative paths resolve against
//! the session cwd, `.` and `..` are folded lexically (like Node's `path.resolve`).
//!
//! One rule for everyone who has to know which file a call touches: the tools that open it, the guard that protects secret
//! files, the approval gate that protects the agent's own files, and the checkpoints that keep its content. When each had its
//! own, `@~/.ssh/config` was one file for the guard and another for the tool.

use std::path::{Component, Path, PathBuf};

/// Unicode space characters Pi replaces with a plain space (`[\u00A0\u2000-\u200A\u202F\u205F\u3000]`).
fn is_unicode_space(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

/// Expands a tool path argument without resolving it: unicode spaces, `@` prefix, `~`, `file://` (Pi's `expandPath`). `~`
/// is `home`.
pub fn expand(input: &str, home: &Path) -> PathBuf {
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
    expand_home(&s, home)
}

fn expand_home(s: &str, home: &Path) -> PathBuf {
    if s == "~" {
        return home.to_path_buf();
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
    if !s.starts_with('/') || s.contains('\\') {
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
pub fn normalize(path: &Path) -> PathBuf {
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
pub fn resolve(input: &str, cwd: &Path, home: &Path) -> PathBuf {
    let path = expand(input, home);
    if path.is_absolute() {
        return normalize(&path);
    }
    let cwd = expand_home(&cwd.to_string_lossy(), home);
    let base = if cwd.is_absolute() {
        cwd
    } else {
        std::env::current_dir().unwrap_or_default().join(cwd)
    };
    normalize(&base.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_argument_is_the_file_the_tools_open() {
        let home = Path::new("/home/u");
        for (input, want) in [
            ("~", "/home/u"),
            ("@~/a/b", "/home/u/a/b"),
            ("@src/x.rs", "src/x.rs"),
            ("a\u{00A0}b", "a b"),
            ("file:///p/x%2Eenv", "/p/x.env"),
            ("~user/x", "~user/x"),
        ] {
            assert_eq!(expand(input, home), Path::new(want), "{input}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_argument_is_read_in_the_working_folder() {
        for (input, cwd, want) in [
            ("src/../a.rs", "/w", "/w/a.rs"),
            ("./a.rs", "/w/", "/w/a.rs"),
            ("/etc/../a", "/w", "/a"),
            ("../../../a", "/w", "/a"),
            ("@~/a", "/w", "/home/u/a"),
            ("a", "~/p", "/home/u/p/a"),
        ] {
            assert_eq!(
                resolve(input, Path::new(cwd), Path::new("/home/u")),
                Path::new(want),
                "{input}"
            );
        }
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
    fn windows_shell_paths() {
        assert_eq!(windows_shell_path("/c/Users/x"), "C:\\Users\\x");
        assert_eq!(windows_shell_path("/mnt/d"), "D:\\");
        assert_eq!(windows_shell_path("/cygdrive/e/a/b"), "E:\\a\\b");
        assert_eq!(windows_shell_path("/usr/bin"), "/usr/bin");
        assert_eq!(windows_shell_path("//server/share"), "//server/share");
        assert_eq!(windows_shell_path("rel/c"), "rel/c");
        assert_eq!(windows_shell_path("ac/x"), "ac/x");
        assert_eq!(windows_shell_path("/c/a\\b"), "/c/a\\b");
        assert_eq!(windows_shell_path("/c\\x"), "/c\\x");
    }
}
