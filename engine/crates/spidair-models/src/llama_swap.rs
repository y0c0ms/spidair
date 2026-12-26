//! llama-swap on this machine: read-only detection, a connection test, the setup flow the user confirms, and the
//! saved entry (namespace `llama-swap` of the spidair config file). The crate reads no environment: the caller
//! passes the config file path and the home directory.
//!
//! Port of Node `extensions/model-panels/llama-swap.ts` and the registration in `panels.ts`. Only plain `http://`
//! is used (llama-swap is local). The UI is behind [`SetupUi`]; no UI code lives here.

mod platform;
mod probe;
mod runtime;
mod saved;
mod setup;

use std::path::Path;

pub use probe::{CONNECTION_TIMEOUT, Found, PROBE_TIMEOUT, connection_test, detect};
pub use runtime::{DEFAULT_TIMEOUT as RUNTIME_TIMEOUT, RunningModel, State, parse_running, running, state_of, unload};
pub use saved::{NAMESPACE, SavedLlamaSwap, load_saved, models_config, save_saved};
pub use setup::{Answer, DEFAULT_PROBES, Level, SetupDeps, SetupUi, run_setup};

/// The provider name the saved entry registers under (Node: `llama-swap`).
pub const PROVIDER: &str = "llama-swap";

/// Server root from a typed value: adds `http://` when missing, drops a trailing `/` and `/v1`, keeps the scheme,
/// host (lowercased, default port dropped) and any other path. `None` when empty or not a URL.
pub fn normalize_root(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let (scheme, rest) = with_scheme.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.is_empty() || authority.contains(char::is_whitespace) {
        return None;
    }
    let path = tail.split(['?', '#']).next().unwrap_or("");
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix("/v1").unwrap_or(path);
    let host = strip_default_port(&scheme, &authority.to_ascii_lowercase());
    Some(format!("{scheme}://{host}{path}"))
}

fn strip_default_port(scheme: &str, authority: &str) -> String {
    let default = match scheme {
        "http" => ":80",
        "https" => ":443",
        _ => return authority.to_owned(),
    };
    authority.strip_suffix(default).unwrap_or(authority).to_owned()
}

/// The server root of the catalog's `llama-swap` provider (`config/model-profiles.json`, `providers.llama-swap.baseUrl`),
/// normalized like a typed value. `None` when the file or the entry is missing.
pub fn profile_root(catalog: &Path) -> Option<String> {
    let text = std::fs::read_to_string(catalog).ok()?;
    let root: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let base_url = root.get("providers")?.get(PROVIDER)?.get("baseUrl")?.as_str()?;
    normalize_root(base_url)
}

/// Server root from a llama-swap `listen` value: `:8080` and `0.0.0.0:8080` mean this machine. Quotes are dropped.
pub fn root_from_listen(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let v = trimmed.strip_prefix(['"', '\'']).unwrap_or(trimmed);
    let v = v.strip_suffix(['"', '\'']).unwrap_or(v);
    if v.is_empty() {
        return None;
    }
    if v.starts_with(':') {
        return Some(format!("http://127.0.0.1{v}"));
    }
    match v.strip_prefix("0.0.0.0:") {
        Some(port) => Some(format!("http://127.0.0.1:{port}")),
        None => normalize_root(v),
    }
}

/// The `-listen` value of a llama-swap command line: `-listen X`, `--listen X`, `-listen=X` or `--listen=X`.
/// `None` when the flag is missing or has no value after it.
pub fn listen_from_argv(argv: &[String]) -> Option<&str> {
    for (i, arg) in argv.iter().enumerate() {
        let flag = arg.strip_prefix("--").or_else(|| arg.strip_prefix('-'));
        let Some(rest) = flag.and_then(|f| f.strip_prefix("listen")) else {
            continue;
        };
        if let Some(value) = rest.strip_prefix('=') {
            return Some(value);
        }
        if rest.is_empty() {
            return argv.get(i + 1).map(String::as_str);
        }
    }
    None
}

/// The `listen:` value of a llama-swap `config.yaml` (a top-level key). Comments after `#` and surrounding spaces are
/// dropped; quotes are left for [`root_from_listen`].
pub fn listen_from_yaml(text: &str) -> Option<&str> {
    let line = text.lines().find(|l| l.starts_with("listen:"))?;
    let value = line["listen:".len()..].split('#').next()?.trim();
    (!value.is_empty()).then_some(value)
}

/// Where a candidate root was seen, for the confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Server root (see [`normalize_root`]).
    pub root: String,
    /// `running process` or the config file path.
    pub source: String,
}

/// Read-only inputs of [`scan_local`]: process command lines and file text. Tests pass fakes.
pub trait LocalSource {
    /// Argument vectors of the running processes (`argv[0]` first).
    fn process_argvs(&self) -> Vec<Vec<String>>;
    /// The text of a file, `None` when it is missing or unreadable.
    fn read_text(&self, path: &Path) -> Option<String>;
}

/// The real machine: `/proc` on Linux, PowerShell on Windows (empty elsewhere), and the filesystem.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemSource;

impl LocalSource for SystemSource {
    fn process_argvs(&self) -> Vec<Vec<String>> {
        platform::process_argvs()
    }

    fn read_text(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
}

/// Read-only look for a running llama-swap and its config files (`~/.config/llama-swap/config.yaml`,
/// `/etc/llama-swap/config.yaml`). Roots that do not parse are skipped.
pub fn scan_local(source: &dyn LocalSource, home: &Path) -> Vec<Candidate> {
    let mut out = Vec::new();
    for argv in source.process_argvs() {
        let Some((exe, args)) = argv.split_first() else {
            continue;
        };
        if !exe.rsplit(['/', '\\']).next().unwrap_or("").starts_with("llama-swap") {
            continue;
        }
        let root = listen_from_argv(args).and_then(root_from_listen);
        out.extend(root.map(|root| Candidate {
            root,
            source: "running process".to_owned(),
        }));
    }
    let paths = [
        home.join(".config/llama-swap/config.yaml"),
        Path::new("/etc/llama-swap/config.yaml").to_path_buf(),
    ];
    for path in paths {
        let root = source
            .read_text(&path)
            .and_then(|text| listen_from_yaml(&text).and_then(root_from_listen));
        out.extend(root.map(|root| Candidate {
            root,
            source: path.display().to_string(),
        }));
    }
    out
}
