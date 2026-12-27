//! Secret-looking paths and content. Matches are never printed: the rules answer yes or no.
//!
//! The path rules are a copy of the Node brief's rules (secret-guard's list plus key files and `auth.json`). They
//! duplicate, and do not reuse, the private rules in spidair-guard: that crate exposes no public path check. The content is
//! judged by the guard's redaction rules (what a tool result would hide) and by the Node brief's own wider list.

use regex::Regex;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

/// Bytes of a file scanned for secret-looking content.
const CONTENT_SCAN_BYTES: u64 = 64 * 1024;

/// Basenames (lower case) that always look like secrets.
const SECRET_NAMES: &[&str] = &[
    ".npmrc",
    ".netrc",
    ".git-credentials",
    "auth.json",
    ".pgpass",
    "htpasswd",
    ".htpasswd",
    "kubeconfig",
];
/// Basename prefixes (lower case): SSH private keys.
const SECRET_PREFIXES: &[&str] = &["id_rsa", "id_ed25519", "id_ecdsa"];
/// Basename suffixes (lower case): key and certificate files.
const SECRET_SUFFIXES: &[&str] = &[".pem", ".p12", ".key"];

/// Content patterns of secret-looking text (the Node brief's list).
const CONTENT_PATTERNS: [&str; 6] = [
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----",
    r"AKIA[0-9A-Z]{16}",
    r"sk-[A-Za-z0-9_-]{20,}",
    r"ghp_[A-Za-z0-9]{36}",
    r"xox[baprs]-",
    // A name may go on (`AWS_SECRET_ACCESS_KEY=`) and, in JSON, ends in a quote (`"password": "…"`).
    r#"(?i)(api[_-]?key|secret|token|password)([_-][A-Za-z0-9]+)*["']?\s*[:=]\s*\S{8,}"#,
];

/// True for a path that looks like it holds secrets (see the module doc). Matches on the basename and on `/proc`.
pub(crate) fn is_secret_path(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let proc_environ = path.starts_with("/proc") && name == "environ";
    // Any `*.env` file holds dotenv-style values (`cloudflare.env`, `app.env`), as in the command guard's list.
    let dotenv = name.starts_with(".env.") || Path::new(&name).extension().is_some_and(|e| e == "env");
    proc_environ
        || SECRET_NAMES.contains(&name.as_str())
        || name == ".env"
        || dotenv
        || SECRET_PREFIXES.iter().any(|p| name.starts_with(p))
        || SECRET_SUFFIXES.iter().any(|s| name.ends_with(s))
}

fn content_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| CONTENT_PATTERNS.iter().filter_map(|p| Regex::new(p).ok()).collect())
}

/// True when the first 64 KB of the file match a secret-looking pattern. An unreadable file counts as a secret.
pub(crate) fn looks_like_secret(path: &Path) -> bool {
    let Ok(file) = File::open(path) else { return true };
    let mut buf = Vec::new();
    if file.take(CONTENT_SCAN_BYTES).read_to_end(&mut buf).is_err() {
        return true;
    }
    let text = String::from_utf8_lossy(&buf);
    content_patterns().iter().any(|re| re.is_match(&text)) || !spidair_guard::redact::secret_spans(&text).is_empty()
}

#[cfg(test)]
mod tests {
    use super::is_secret_path;
    use std::path::Path;

    // The brief never carries a process's environment (`/proc/<pid>/environ` holds every variable) and never drops a
    // key file or a dotenv; ordinary files and `/proc` metadata still go in.
    #[test]
    fn a_process_environment_and_key_files_are_secret() {
        let secret = [
            "/proc/self/environ",
            "/proc/1/environ",
            "/home/u/.npmrc",
            "/home/u/.netrc",
            "/home/u/.git-credentials",
            "/home/u/.config/spidair/agent/auth.json",
            "/home/u/.ssh/id_ed25519",
            "/work/server.pem",
            "/work/.env",
            "/work/cloudflare.env",
            "/home/u/.pgpass",
            "/srv/htpasswd",
            "/srv/www/.htpasswd",
            "/home/u/kubeconfig",
        ];
        for path in secret {
            assert!(is_secret_path(Path::new(path)), "{path}");
        }
        let visible = [
            "/proc/self/status",
            "/proc/self/cmdline",
            "/work/src/environ",
            "/work/environment.txt",
            "/work/README.md",
            "/work/docs/kubeconfig.md",
        ];
        for path in visible {
            assert!(!is_secret_path(Path::new(path)), "{path}");
        }
    }
}
