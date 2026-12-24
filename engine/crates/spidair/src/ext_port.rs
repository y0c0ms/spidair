//! `spidair ext port`: runs the Node converter that turns a TypeScript extension into a Rust crate skeleton
//! (`engine/tools/ext-port/port.mjs`). Thin wrapper: it checks node and the tool's pinned TypeScript, then streams
//! the tool's output and passes its exit code through. Dev tooling only.
//!
//! Tool location: `SPIDAIR_EXT_PORT_TOOL` (path to `port.mjs`) when set. Otherwise the path is compiled in from
//! `CARGO_MANIFEST_DIR`, which is the dev checkout this binary was built from; a copied binary needs the env var.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// Lowest supported Node major version.
const MIN_NODE_MAJOR: u64 = 20;
/// Environment variable overriding the tool location.
const TOOL_ENV: &str = "SPIDAIR_EXT_PORT_TOOL";
/// The tool, relative to the spidair crate (`engine/crates/spidair`).
const TOOL_FROM_CRATE: &str = "../../tools/ext-port/port.mjs";

/// Arguments of `spidair ext port`.
#[derive(Debug, clap::Args)]
pub(crate) struct PortArgs {
    /// The extension directory (must contain index.ts).
    pub(crate) ext_dir: PathBuf,
    /// Output crate directory (the converter writes Cargo.toml, src/lib.rs, tests/ and report.json into it).
    #[arg(long)]
    pub(crate) out: Option<PathBuf>,
    /// Directory of recorded scenarios (`<dir>/<ext>/events.jsonl`); the converter's default when omitted.
    #[arg(long)]
    pub(crate) scenarios: Option<PathBuf>,
}

/// Runs the converter for the CLI: the tool path comes from the environment or the dev checkout, `node` from PATH.
/// Prints the failure reason to stderr and returns a failure code; otherwise returns the tool's exit code.
pub(crate) fn run_cli(args: &PortArgs) -> ExitCode {
    let tool = tool_path(std::env::var_os(TOOL_ENV));
    match run(args, OsStr::new("node"), &tool) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("spidair ext port: {message}");
            ExitCode::FAILURE
        }
    }
}

/// The converter's path: the override when given, else the compiled-in dev checkout path.
pub(crate) fn tool_path(override_path: Option<OsString>) -> PathBuf {
    override_path.map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join(TOOL_FROM_CRATE),
        PathBuf::from,
    )
}

/// Checks node and the tool, then runs `node <tool> <ext_dir> [--out d] [--scenarios d]` with inherited stdio.
pub(crate) fn run(args: &PortArgs, node: &OsStr, tool: &Path) -> Result<ExitCode, String> {
    let mut cmd = converter_command(args, node, tool)?;
    let status = cmd.status().map_err(|e| start_error(&e))?;
    Ok(exit_code(status))
}

/// [`run`] with the converter's stdout captured: returns its exit code and that stdout. Its stderr still goes to
/// stderr. `spidair ext install` uses it, so the converter's JSON report is not printed.
pub(crate) fn run_captured(args: &PortArgs, node: &OsStr, tool: &Path) -> Result<(ExitCode, String), String> {
    let mut cmd = converter_command(args, node, tool)?;
    cmd.stdout(Stdio::piped());
    let out = cmd.output().map_err(|e| start_error(&e))?;
    Ok((exit_code(out.status), String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// The converter command line, after the node and tool checks. Stdin, stdout and stderr are inherited.
fn converter_command(args: &PortArgs, node: &OsStr, tool: &Path) -> Result<Command, String> {
    check_node(node)?;
    check_tool(tool)?;
    let mut cmd = Command::new(node);
    cmd.arg(tool).arg(&args.ext_dir);
    if let Some(out) = &args.out {
        cmd.arg("--out").arg(out);
    }
    if let Some(scenarios) = &args.scenarios {
        cmd.arg("--scenarios").arg(scenarios);
    }
    cmd.stdin(Stdio::inherit()).stderr(Stdio::inherit());
    Ok(cmd)
}

fn start_error(e: &std::io::Error) -> String {
    format!("cannot start node ({e}): install Node {MIN_NODE_MAJOR}+ or put it on PATH")
}

/// The tool's exit code; a signal-killed tool has no code, so it counts as a failure.
fn exit_code(status: std::process::ExitStatus) -> ExitCode {
    status
        .code()
        .and_then(|c| u8::try_from(c).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}

/// `node --version` must run and report major version `MIN_NODE_MAJOR` or later.
fn check_node(node: &OsStr) -> Result<(), String> {
    let hint = format!("install Node {MIN_NODE_MAJOR}+ or put it on PATH");
    let out = Command::new(node)
        .arg("--version")
        .output()
        .map_err(|e| format!("node not found or not runnable ({e}): {hint}"))?;
    if !out.status.success() {
        return Err(format!("`node --version` failed: {hint}"));
    }
    let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    match major_version(&version) {
        Some(major) if major >= MIN_NODE_MAJOR => Ok(()),
        _ => Err(format!("node {version} is too old or unrecognised: {hint}")),
    }
}

/// Major version of a `vMAJOR.MINOR.PATCH` string.
fn major_version(version: &str) -> Option<u64> {
    version.strip_prefix('v')?.split('.').next()?.parse().ok()
}

/// The tool file must exist and its pinned TypeScript must be installed next to it.
fn check_tool(tool: &Path) -> Result<(), String> {
    if !tool.is_file() {
        return Err(format!(
            "converter not found at {} (set {TOOL_ENV} to port.mjs)",
            tool.display()
        ));
    }
    let dir = tool.parent().unwrap_or_else(|| Path::new("."));
    let typescript = dir.join("node_modules/typescript/package.json");
    if !typescript.is_file() {
        return Err(format!(
            "TypeScript is not installed for the converter (missing {}): run `npm install` in {}",
            typescript.display(),
            dir.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(out: Option<&str>, scenarios: Option<&str>) -> PortArgs {
        PortArgs {
            ext_dir: PathBuf::from("ext"),
            out: out.map(PathBuf::from),
            scenarios: scenarios.map(PathBuf::from),
        }
    }

    #[test]
    fn tool_path_prefers_env_then_dev_checkout() {
        assert_eq!(tool_path(Some("/x/port.mjs".into())), PathBuf::from("/x/port.mjs"));
        let compiled = tool_path(None);
        assert!(compiled.ends_with("tools/ext-port/port.mjs"), "{}", compiled.display());
    }

    #[test]
    fn parses_major_version() {
        assert_eq!(major_version("v22.23.1"), Some(22));
        assert_eq!(major_version("v18.0.0"), Some(18));
        assert_eq!(major_version("22.0.0"), None);
        assert_eq!(major_version("vx.y"), None);
    }

    #[test]
    fn missing_node_names_the_fix() {
        let err = check_node(OsStr::new("/nonexistent/spidair-no-node")).unwrap_err();
        assert!(err.contains("not found or not runnable"), "{err}");
        assert!(err.contains("install Node 20+ or put it on PATH"), "{err}");
    }

    #[test]
    fn missing_tool_names_env_override() {
        let dir = tempfile::tempdir().unwrap();
        let err = check_tool(&dir.path().join("port.mjs")).unwrap_err();
        assert!(err.contains("converter not found"), "{err}");
        assert!(err.contains("SPIDAIR_EXT_PORT_TOOL"), "{err}");
    }

    #[test]
    fn missing_deps_says_npm_install() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("port.mjs");
        std::fs::write(&tool, "").unwrap();
        let err = check_tool(&tool).unwrap_err();
        assert!(err.contains("TypeScript is not installed"), "{err}");
        assert!(err.contains("run `npm install` in"), "{err}");
        let ts = dir.path().join("node_modules/typescript");
        std::fs::create_dir_all(&ts).unwrap();
        std::fs::write(ts.join("package.json"), "{}").unwrap();
        assert!(check_tool(&tool).is_ok());
    }

    #[test]
    fn run_stops_before_spawning_when_node_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let err = run(
            &args(Some("o"), None),
            OsStr::new("/nonexistent/spidair-no-node"),
            &dir.path().join("p.mjs"),
        )
        .unwrap_err();
        assert!(err.contains("not found or not runnable"), "{err}");
    }
}
