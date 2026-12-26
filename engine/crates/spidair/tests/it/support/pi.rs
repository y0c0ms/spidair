//! Pi's RPC mode for the parity tests: where the Pi CLI is, node's version, and the hermetic environment a Pi or a
//! spidair child runs in (the caller's API keys and settings removed, the agent dir and HOME pointed at the test).

use super::IsolateState;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// The Pi CLI to run, or `None` (skip). `SPIDAIR_PI_CLI`, when set, is the only candidate; otherwise the package of the
/// reference install (`npm ci` in `engine/tools/pi-ref`), else that of the operator checkout.
pub(crate) fn pi_cli() -> Option<PathBuf> {
    let rel = "tools/pi-ref/node_modules/@earendil-works/pi-coding-agent/dist/cli.js";
    if let Some(explicit) = std::env::var_os("SPIDAIR_PI_CLI") {
        let explicit = PathBuf::from(explicit);
        return explicit.is_file().then_some(explicit);
    }
    let mut candidates = vec![
        Path::new(&*std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned()))
            .join("../../")
            .join(rel),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join("projects/spidair-dev/engine").join(rel));
    }
    candidates.into_iter().find(|p| p.is_file())
}

/// `node --version`, or `None` when node is not on PATH.
pub(crate) fn node_version() -> Option<String> {
    let out = Command::new("node").arg("--version").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// The `version` of the Pi package that owns `cli` (`dist/cli.js` lives two levels below the package root).
pub(crate) fn pi_version(cli: &Path) -> String {
    let pkg = cli.parent().and_then(Path::parent).map(|p| p.join("package.json"));
    let text = pkg.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    v["version"].as_str().unwrap_or("?").to_owned()
}

/// Applies a hermetic environment to `cmd`: the working directory, the agent dir (in `agent_env`), HOME, no network
/// checks, and none of the caller's `PI_*`/`SPIDAIR_*` settings or provider credentials.
pub(crate) fn apply_hermetic(cmd: &mut Command, agent_env: &str, agent: &Path, cwd: &Path, home: &Path) {
    for (key, _) in std::env::vars_os() {
        if is_inherited_setting(&key.to_string_lossy()) {
            cmd.env_remove(&key);
        }
    }
    cmd.current_dir(cwd)
        .env(agent_env, agent)
        .env("HOME", home)
        .isolate_state(home)
        .env("PI_OFFLINE", "1")
        .env("PI_SKIP_VERSION_CHECK", "1")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("ANTHROPIC_OAUTH_TOKEN");
}

/// Settings a child must not inherit from the caller: harness settings and provider credentials.
fn is_inherited_setting(key: &str) -> bool {
    const PREFIXES: [&str; 2] = ["PI_", "SPIDAIR_"];
    const SUFFIXES: [&str; 4] = ["_API_KEY", "_OAUTH_TOKEN", "_AUTH_TOKEN", "_BASE_URL"];
    PREFIXES.iter().any(|p| key.starts_with(p)) || SUFFIXES.iter().any(|s| key.ends_with(s))
}
