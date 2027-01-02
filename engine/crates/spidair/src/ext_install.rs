//! `spidair ext install <path>`: converts a TypeScript extension into `<extensions dir>/<id>/` with the Node converter
//! (`ext_port`), writes its `extension.toml`, and lists the `TODO(port)` lines by category with the next steps.
//! The id is the extension directory's name. An npm name is not supported yet (exit 2). `--finish` prints the prompt
//! for an agent run that finishes the TODOs; it starts no run.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;
use std::{env, fs, io};

use semver::Version;
use serde_json::{Map, Value};
use spidair_extmgr::Manifest;

use crate::ext_cli::extensions_dir;
use crate::ext_port::{self, PortArgs};

/// The API range a converted extension asks for (the host's API version is 1.x).
const API: &str = "^1";
/// The version when package.json has none.
const DEFAULT_VERSION: &str = "0.1.0";
/// The converter override, as `ext_port` reads it.
const TOOL_ENV: &str = "SPIDAIR_EXT_PORT_TOOL";

/// Runs `spidair ext install`. Errors go to stderr with exit 1; an npm name exits 2.
pub(crate) fn run_cli(target: &str, finish: bool) -> ExitCode {
    match install(target, finish) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("spidair ext install: {message}");
            ExitCode::FAILURE
        }
    }
}

fn install(target: &str, finish: bool) -> Result<ExitCode, String> {
    if crate::packs::KNOWN.contains(&target) {
        println!("{}", crate::packs::switch(target, true)?);
        return Ok(ExitCode::SUCCESS);
    }
    if !is_path(target) {
        eprintln!("spidair ext install: npm install not supported yet, use a path");
        return Ok(ExitCode::from(2));
    }
    let src = spidair_types::canonical_path(Path::new(target)).map_err(|e| format!("cannot read {target}: {e}"))?;
    if !src.join("index.ts").is_file() {
        return Err(format!("no index.ts in {}", src.display()));
    }
    let id = src
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or("the directory name is not UTF-8")?
        .to_string();
    let meta = package_meta(&src, &id)?;
    let requires = source_requires(&src)?;
    let manifest = with_requires(manifest_toml(&id, &meta), &requires);
    Manifest::parse(&manifest, "extension.toml").map_err(|e| {
        format!("cannot use {id} as an extension id: {e}; rename the directory (kebab-case: a-z, 0-9, single dashes)")
    })?;
    let out = extensions_dir()?.join(&id);
    if out.join("Cargo.toml").exists() {
        return Err(format!("{} already exists; remove it to install again", out.display()));
    }
    let args = PortArgs {
        ext_dir: src.clone(),
        out: Some(out.clone()),
        scenarios: None,
    };
    let tool = ext_port::tool_path(env::var_os(TOOL_ENV));
    // The converter's JSON report is captured: install prints the summary and the next steps only.
    let (code, report) = ext_port::run_captured(&args, OsStr::new("node"), &tool)?;
    if code != ExitCode::SUCCESS {
        eprint!("{report}");
        return Ok(code);
    }
    write_file(&out.join("extension.toml"), &manifest)?;
    let summary = summary(&out)?;
    println!("installed {id} into {}", out.display());
    if let Some(note) = requires_note(&id, &requires) {
        println!("{note}");
    }
    print_summary(&summary);
    if finish {
        println!("{}", finish_prompt(&id, &src, &out, summary.lines));
    } else {
        println!("next steps:");
        println!(
            "  1. finish the TODO(port) lines in {}/src (by hand), or run",
            out.display()
        );
        println!("     spidair ext install {target} --finish   (prints the prompt for an agent run)");
        println!("  2. spidair ext build   (builds the binary and copies it next to spidair as spidair-ext)");
    }
    Ok(ExitCode::SUCCESS)
}

/// The manifest with the source's `requires` added, when it has some.
fn with_requires(manifest: String, requires: &[String]) -> String {
    if requires.is_empty() {
        return manifest;
    }
    format!("{manifest}requires = {}\n", Value::from(requires.to_vec()))
}

/// What install says about the `requires` it keeps, or nothing when there are none.
fn requires_note(id: &str, requires: &[String]) -> Option<String> {
    (!requires.is_empty()).then(|| {
        format!(
            "{id} needs {}: it stays off while one of them is off or missing (`spidair ext list` says which)",
            requires.join(", ")
        )
    })
}

/// The `requires` of the source directory's own `extension.toml`, when it has one: the converter writes a new
/// manifest, which keeps them.
fn source_requires(dir: &Path) -> Result<Vec<String>, String> {
    let path = dir.join("extension.toml");
    match fs::read_to_string(&path) {
        Ok(text) => Manifest::parse(&text, &path.display().to_string()).map(|m| m.requires),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// True for a directory or file path; false for an npm package name (`name`, or `@scope/name`).
fn is_path(target: &str) -> bool {
    Path::new(target).exists()
        || target.starts_with(['.', '/', '~'])
        || target.contains('\\')
        || (target.contains('/') && !target.starts_with('@'))
}

/// What package.json says about the extension (all optional).
#[derive(Debug, PartialEq)]
struct Meta {
    name: String,
    version: String,
    description: String,
}

/// The name, version and description: from `<dir>/package.json` when present, else the directory name and defaults.
fn package_meta(dir: &Path, id: &str) -> Result<Meta, String> {
    let path = dir.join("package.json");
    let json: Value = match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Value::Object(Map::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let field = |key: &str| {
        json.get(key)
            .and_then(Value::as_str)
            .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|s| !s.is_empty())
    };
    let version = field("version").unwrap_or_else(|| DEFAULT_VERSION.to_string());
    Version::parse(&version).map_err(|e| format!("{}: version {version:?} is not semver: {e}", path.display()))?;
    Ok(Meta {
        name: field("name").unwrap_or_else(|| id.to_string()),
        version,
        description: field("description").unwrap_or_else(|| format!("Converted from TypeScript: {id}")),
    })
}

/// The extension.toml text: id, name, version, api, `default_on` (off: install does not turn an extension on), and
/// the description. Strings are JSON-quoted, which is valid TOML for these values.
fn manifest_toml(id: &str, meta: &Meta) -> String {
    format!(
        "id = {}\nname = {}\nversion = {}\napi = {}\ndefault_on = false\ndescription = {}\n",
        quote(id),
        quote(&meta.name),
        quote(&meta.version),
        quote(API),
        quote(&meta.description)
    )
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string())
}

/// The TODO(port) figures of a converted extension.
#[derive(Debug, Default, PartialEq)]
struct Summary {
    /// Every TODO(port) line in src/*.rs (report `todoLinesAll`, or counted from src/lib.rs without a report figure).
    lines: u64,
    /// (category, lines), most lines first; the report's categories, or the marker words of src/lib.rs.
    categories: Vec<(String, u64)>,
    /// fail-closed `tool_call` blocks the converter reported (safety items).
    fail_closed: u64,
}

/// Reads `report.json` of the converter. Without per-category counts, groups the TODO(port) lines of src/lib.rs by the
/// first word after the marker.
fn summary(out: &Path) -> Result<Summary, String> {
    let path = out.join("report.json");
    let text = fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let report: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut categories: Vec<(String, u64)> = report
        .get("todoByCategory")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(name, v)| (name.clone(), v.get("lines").and_then(Value::as_u64).unwrap_or(0)))
                .filter(|(_, lines)| *lines > 0)
                .collect()
        })
        .unwrap_or_default();
    let mut lines = report.get("todoLinesAll").and_then(Value::as_u64);
    if categories.is_empty() {
        let grouped = marker_words(&out.join("src/lib.rs"))?;
        lines = lines.or(Some(grouped.values().sum()));
        categories = grouped.into_iter().collect();
    }
    categories.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let fail_closed = report
        .get("safetyItems")
        .and_then(Value::as_array)
        .map_or(0, |a| a.len() as u64);
    Ok(Summary {
        lines: lines.unwrap_or(0),
        categories,
        fail_closed,
    })
}

/// Counts the `TODO(port` lines of a file by the first word after the marker (`other` when there is none).
fn marker_words(path: &Path) -> Result<BTreeMap<String, u64>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    let mut counts = BTreeMap::new();
    for line in text.lines().filter(|l| l.contains("TODO(port")) {
        let after = line.split("TODO(port").nth(1).unwrap_or("");
        let after = after.trim_start_matches(')').trim_start_matches(':').trim_start();
        let word: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        let key = if word.is_empty() { "other".to_string() } else { word };
        *counts.entry(key).or_insert(0) += 1;
    }
    Ok(counts)
}

fn print_summary(summary: &Summary) {
    let groups = if summary.categories.len() == 1 {
        "category"
    } else {
        "categories"
    };
    println!(
        "TODO(port): {} line(s) in {} {groups} (fail-closed tool_call blocks: {})",
        summary.lines,
        summary.categories.len(),
        summary.fail_closed
    );
    let width = summary
        .categories
        .iter()
        .map(|(name, _)| name.len())
        .chain(["CATEGORY".len()])
        .max()
        .unwrap_or(8);
    println!("  {:<width$}  LINES", "CATEGORY");
    for (name, lines) in &summary.categories {
        println!("  {name:<width$}  {lines:>5}");
    }
}

/// The prompt for an agent run that finishes the port. Printed by `--finish`; nothing starts a run.
fn finish_prompt(id: &str, src: &Path, out: &Path, todo_lines: u64) -> String {
    format!(
        "Finish the port of the spidair extension \"{id}\".\n\
         Source: {src}/index.ts (and the modules it imports). Crate: {out}.\n\
         The crate has {todo_lines} TODO(port) line(s). Translate the TypeScript that each marker keeps, in src/*.rs,\n\
         with the mapping rules in docs/engine/EXT.md section 8.7 and the finished pilots in section 8.9.\n\
         Keep the `extension()` entry point and the id in extension.toml. Do not edit the TypeScript.\n\
         Done when `grep -c \"TODO(port\" {out}/src/*.rs` reports 0 for every file and\n\
         `eb cargo test --manifest-path {out}/Cargo.toml` passes.\n\
         Then run `spidair ext build`. Do not push and do not commit unless asked.",
        src = src.display(),
        out = out.display(),
    )
}

fn write_file(path: &Path, text: &str) -> Result<(), String> {
    fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_manifests_requires_are_read() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(source_requires(dir.path()).unwrap(), Vec::<String>::new());
        let manifest = manifest_toml("a", &package_meta(dir.path(), "a").unwrap());
        fs::write(
            dir.path().join("extension.toml"),
            format!("{manifest}requires = [\"voice\"]\n"),
        )
        .unwrap();
        assert_eq!(source_requires(dir.path()).unwrap(), ["voice"]);
    }

    #[test]
    fn a_source_manifest_that_cannot_be_read_is_an_error_not_no_requires() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("extension.toml")).unwrap();
        assert!(source_requires(dir.path()).is_err());
    }

    #[test]
    fn the_requires_are_written_into_the_manifest_and_named_once() {
        let base =
            "id = \"a\"\nname = \"n\"\nversion = \"1.0.0\"\napi = \"^1\"\ndefault_on = false\ndescription = \"d\"\n";
        assert_eq!(with_requires(base.to_owned(), &[]), base);
        let requires = ["voice".to_owned(), "tts".to_owned()];
        let text = with_requires(base.to_owned(), &requires);
        assert_eq!(
            Manifest::parse(&text, "extension.toml").unwrap().requires,
            ["voice", "tts"]
        );
        assert_eq!(requires_note("a", &[]), None);
        assert_eq!(
            requires_note("a", &requires).as_deref(),
            Some(
                "a needs voice, tts: it stays off while one of them is off or missing (`spidair ext list` says which)"
            )
        );
    }

    #[test]
    fn a_path_is_not_an_npm_name() {
        assert!(is_path("./exts/status-line"));
        assert!(is_path("/abs/dir"));
        assert!(is_path("exts/status-line"));
        assert!(is_path("~/ext"));
        assert!(!is_path("@scope/pkg"));
        assert!(!is_path("status-line"));
    }

    #[test]
    fn manifest_has_the_install_fields_and_parses() {
        let meta = Meta {
            name: "Status \"line\"".into(),
            version: "1.2.3".into(),
            description: "one line".into(),
        };
        let text = manifest_toml("status-line", &meta);
        let parsed = Manifest::parse(&text, "extension.toml").expect("valid manifest");
        assert_eq!(parsed.id, "status-line");
        assert_eq!(parsed.name, "Status \"line\"");
        assert_eq!(parsed.version, Version::new(1, 2, 3));
        assert!(!parsed.default_on);
        assert!(parsed.api.matches(&Version::new(1, 0, 0)));
    }

    #[test]
    fn package_json_gives_name_version_and_description() {
        let dir = tempfile::tempdir().expect("tempdir");
        let meta = package_meta(dir.path(), "dir-name").expect("no package.json");
        assert_eq!(meta.name, "dir-name");
        assert_eq!(meta.version, DEFAULT_VERSION);
        fs::write(
            dir.path().join("package.json"),
            r#"{"name": "@x/pkg", "version": "2.0.1", "description": "a  b\nc"}"#,
        )
        .expect("write");
        let meta = package_meta(dir.path(), "dir-name").expect("package.json");
        assert_eq!(meta.name, "@x/pkg");
        assert_eq!(meta.version, "2.0.1");
        assert_eq!(meta.description, "a b c");
        fs::write(dir.path().join("package.json"), r#"{"version": "soon"}"#).expect("write");
        assert!(package_meta(dir.path(), "dir-name").unwrap_err().contains("not semver"));
    }

    #[test]
    fn summary_reads_the_report_categories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = r#"{"todoLinesAll": 7, "todoByCategory": {
            "closure-state": {"statements": 2, "lines": 3},
            "other": {"statements": 0, "lines": 0},
            "timers": {"statements": 1, "lines": 4}}, "safetyItems": [{}]}"#;
        fs::write(dir.path().join("report.json"), report).expect("write");
        let s = summary(dir.path()).expect("summary");
        assert_eq!(s.lines, 7);
        assert_eq!(s.fail_closed, 1);
        assert_eq!(
            s.categories,
            [("timers".to_string(), 4), ("closure-state".to_string(), 3)]
        );
    }

    #[test]
    fn without_categories_the_marker_words_of_lib_rs_are_counted() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src")).expect("mkdir");
        fs::write(dir.path().join("report.json"), "{}").expect("write");
        fs::write(
            dir.path().join("src/lib.rs"),
            "// TODO(port): timers call\n// TODO(port): timers again\n// TODO(port)\nlet x = 1; // TODO(port: async-promise) y\nfn f() {}\n",
        )
        .expect("write");
        let s = summary(dir.path()).expect("summary");
        assert_eq!(s.lines, 4);
        assert_eq!(
            s.categories,
            [
                ("timers".to_string(), 2),
                ("async-promise".to_string(), 1),
                ("other".to_string(), 1)
            ]
        );
    }

    #[test]
    fn install_refuses_an_npm_name_and_a_dir_without_index_ts() {
        assert_eq!(install("@scope/pkg", false).expect("npm name"), ExitCode::from(2));
        let dir = tempfile::tempdir().expect("tempdir");
        let err = install(dir.path().to_str().expect("utf8"), false).unwrap_err();
        assert!(err.contains("no index.ts"), "{err}");
    }

    #[test]
    fn the_finish_prompt_names_the_crate_and_the_done_check() {
        let p = finish_prompt("hello", Path::new("/src/hello"), Path::new("/x/hello"), 3);
        assert!(p.contains("\"hello\"") && p.contains("3 TODO(port) line(s)"));
        assert!(p.contains("/x/hello/src/*.rs") && p.contains("spidair ext build"));
    }
}
