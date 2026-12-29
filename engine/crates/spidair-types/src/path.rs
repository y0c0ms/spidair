//! What the `path` argument of a file tool names, as Pi's `path-utils.js` and `utils/paths.js` read it: unicode spaces become
//! plain spaces, a leading `@` is dropped, `~` is the home directory, `file://` URLs are paths, relative paths resolve against
//! the session cwd, `.` and `..` are folded lexically (like Node's `path.resolve`).
//!
//! One rule for everyone who has to know which file a call touches: the tools that open it, the guard that protects secret
//! files, the approval gate that protects the agent's own files, and the checkpoints that keep its content. When each had its
//! own, `@~/.ssh/config` was one file for the guard and another for the tool.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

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
    expand_home(&shell_path(s), home)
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
        return PathBuf::from(shell_path(&file_url_path(path, cfg!(windows))));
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

/// The path that the shell of the bash tool opens for `s`, as the other tools have to write it: on Windows a drive path of
/// Git Bash (`/c/x`) is `C:\x`, and `/tmp` is the user's temp folder. Anything else is `s`, and so is everything on other
/// systems.
pub fn shell_path(s: &str) -> String {
    static TEMP: OnceLock<String> = OnceLock::new();
    if cfg!(windows) {
        windows_shell_path(s, TEMP.get_or_init(|| in_full(&std::env::temp_dir())))
    } else {
        s.to_owned()
    }
}

/// The folder `named` in full: `TEMP` may name it in the short form (`C:\Users\JOOSIL~1\...`), and the session's folder is not
/// written that way. As it is named when it is not there, or on a share.
fn in_full(named: &Path) -> String {
    let full = named.canonicalize().ok();
    match full.as_deref().and_then(Path::to_str).and_then(plain) {
        Some(full) => full.to_owned(),
        None => named.to_string_lossy().trim_end_matches(['\\', '/']).to_owned(),
    }
}

/// `full`, a path as Windows gives it (`\\?\C:\x`), without the mark in front; `None` for one of a share (`\\?\UNC\server\x`).
fn plain(full: &str) -> Option<&str> {
    let path = full.strip_prefix(r"\\?\").unwrap_or(full);
    (!path.starts_with(r"UNC\")).then_some(path)
}

/// Git Bash, MSYS, Cygwin and WSL drive paths (`/c/x`, `/mnt/c/x`, `/cygdrive/c/x`) as Windows paths (`C:\x`), and `/tmp` as
/// `temp`. `.` and `..` are folded first, as the shell does: `/tmp/../c/x` is not in the temp folder.
fn windows_shell_path(s: &str, temp: &str) -> String {
    // `//server/share` is a share; more slashes are one.
    if !s.starts_with('/') || (s.starts_with("//") && !s.starts_with("///")) {
        return s.to_owned();
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in s.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    if parts.first() == Some(&"tmp") {
        parts[0] = temp;
        return parts.join("\\");
    }
    if s.contains('\\') {
        return s.to_owned();
    }
    let folded = format!("/{}", parts.join("/"));
    let s = if s.contains("/..") { folded.as_str() } else { s };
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
            ("file:///srv/x%2Eenv", "/srv/x.env"),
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
        let windows_shell_path = |s| windows_shell_path(s, "C:\\T e");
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

    /// One folder for all tools: the one that Git Bash has mounted as `/tmp`.
    #[test]
    fn tmp_is_the_temp_folder_of_windows() {
        let windows_shell_path = |s| windows_shell_path(s, "C:\\T e");
        for (written, opened) in [
            ("/tmp", "C:\\T e"),
            ("/tmp/", "C:\\T e"),
            ("/tmp/a b/c.txt", "C:\\T e\\a b\\c.txt"),
            ("/tmp/*", "C:\\T e\\*"),
            ("///tmp/x", "C:\\T e\\x"),
            ("/./tmp//x", "C:\\T e\\x"),
            ("/c/../tmp/x", "C:\\T e\\x"),
            ("/tmp\\a\\b", "C:\\T e\\a\\b"),
            ("/tmp/a/../../tmp/b", "C:\\T e\\b"),
            // Out of it again: what the shell opens, not the folder above the temp folder.
            ("/tmp/../c/Users/x", "C:\\Users\\x"),
            ("/tmp/../xx", "/xx"),
            ("/tmp/..", "/"),
            ("/tmpfile", "/tmpfile"),
            ("/var/tmp/x", "/var/tmp/x"),
            ("//tmp/x", "//tmp/x"),
            ("tmp/x", "tmp/x"),
        ] {
            assert_eq!(windows_shell_path(written), opened, "{written}");
        }
    }

    #[test]
    fn a_folder_is_named_in_full() {
        assert_eq!(plain(r"\\?\C:\Users\x"), Some(r"C:\Users\x"));
        assert_eq!(plain(r"\\?\UNC\server\x"), None);
        assert_eq!(plain("/tmp"), Some("/tmp"));
        let gone = std::env::temp_dir().join("spidair-no-such-folder");
        let named = format!("{}/", gone.display());
        assert_eq!(in_full(Path::new(&named)), gone.display().to_string());
        // The working folder of a test is its crate's.
        let here = in_full(Path::new("."));
        assert!(Path::new(&here).is_absolute() && !here.starts_with(r"\\"), "{here}");
        assert_eq!(Path::new(&here).canonicalize().ok(), Path::new(".").canonicalize().ok());
    }

    /// The tools, the guard and the approval gate all read a path with this.
    #[test]
    fn a_path_argument_in_tmp_is_the_file_the_shell_opens() {
        let temp = shell_path("/tmp");
        let want = Path::new(&temp).join("x.txt");
        for written in ["/tmp/x.txt", "@/tmp/x.txt", "file:///tmp/x.txt", "/tmp/a/../x.txt"] {
            let got = resolve(written, Path::new("/w"), Path::new("/home/u"));
            assert_eq!(got, want, "{written}");
        }
        if cfg!(windows) {
            let same = Path::new(&temp).canonicalize().ok();
            assert_eq!(same, std::env::temp_dir().canonicalize().ok());
            assert!(!temp.starts_with(r"\\") && !temp.ends_with('\\'), "{temp}");
        } else {
            assert_eq!(temp, "/tmp");
        }
    }
}
