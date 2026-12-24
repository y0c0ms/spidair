//! Bakes what this binary says about its build into it, for `--version`, the restart line and `spidair.log` (see
//! `build_identity.rs`): the commit, whether the tracked tree was dirty, the UTC build date, whether a release workflow
//! built it, and the checkout it came from (the behind-main check reads that checkout).
//!
//! The commit is read from git at build time; a build outside a checkout (a shipped tarball) says `unknown`.
//! `SPIDAIR_BUILD_COMMIT` overrides it, and the release workflow sets it, which makes the build a release (`kind`).
//! The script reruns when the git `HEAD` moves (its log says so: on a branch the file `HEAD` itself stays the same), so a
//! commit made before a rebuild is what the new binary reports, and on any file of this crate, so an edit is a rebuild
//! even without a commit. It watches no file that does not exist: cargo takes a missing one as changed and rebuilt this
//! crate, and every test binary of it, on each command. A dirty flag only changes on a rebuild of
//! this crate: an edit to another crate after the last build is not seen until this one rebuilds.
//!
//! It also extracts the operator's rules (the `## Operator rules` section of the repo's `DECISIONS.md`) into `OUT_DIR`,
//! where `prompt.rs` compiles them in. Outside the repo (the public export) the section comes from
//! `operator_rules.md` beside this crate's manifest, which the export writes; a build with neither warns and compiles an
//! empty section.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// The heading of the operator's rules section in `DECISIONS.md`.
const OPERATOR_RULES_HEADING: &str = "## Operator rules";

fn main() {
    println!("cargo:rerun-if-env-changed=SPIDAIR_BUILD_COMMIT");
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").map_or_else(|| Path::new(".").to_path_buf(), Into::into);
    for path in watched(&manifest) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let release = std::env::var("SPIDAIR_BUILD_COMMIT").is_ok_and(|value| !value.trim().is_empty());
    let commit = std::env::var("SPIDAIR_BUILD_COMMIT")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| git(&manifest, &["rev-parse", "--short=12", "HEAD"]).ok())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=SPIDAIR_BUILD_COMMIT={commit}");
    println!(
        "cargo:rustc-env=SPIDAIR_BUILD_KIND={}",
        if release { "release" } else { "dev" }
    );
    // Tracked changes only: an untracked file is not compiled in.
    let dirty = git(&manifest, &["status", "--porcelain", "--untracked-files=no"]).is_ok();
    println!("cargo:rustc-env=SPIDAIR_BUILD_DIRTY={}", u8::from(dirty));
    println!("cargo:rustc-env=SPIDAIR_BUILD_DATE={}", utc_date(SystemTime::now()));
    let repo = git(&manifest, &["rev-parse", "--show-toplevel"]).unwrap_or_default();
    println!("cargo:rustc-env=SPIDAIR_BUILD_REPO={repo}");
    write_operator_rules(&manifest);
}

/// The files and folders a change of which reruns this script.
pub(crate) fn watched(manifest: &Path) -> Vec<PathBuf> {
    let mut paths = vec![manifest.join("build.rs"), manifest.join("src")];
    if let Ok(git_dir) = git(manifest, &["rev-parse", "--git-dir"]) {
        // An absolute path (a worktree's) replaces the manifest's in the join.
        let git_dir = manifest.join(git_dir);
        paths.extend([git_dir.join("HEAD"), git_dir.join("logs/HEAD")]);
    }
    paths.retain(|path| path.exists());
    // With neither file the missing one stays watched: the script runs each time, until there are rules to compile in.
    let [root, export] = rules_files(manifest);
    paths.push(if root.is_file() { root } else { export });
    paths
}

/// Where the operator rules come from: the repo's `DECISIONS.md`, else the copy the public export writes.
fn rules_files(manifest: &Path) -> [PathBuf; 2] {
    [
        manifest.join("../../../DECISIONS.md"),
        manifest.join("operator_rules.md"),
    ]
}

/// Writes the operator rules to `OUT_DIR/operator_rules.md`: the root `DECISIONS.md`'s section when that file exists, else
/// the export's `operator_rules.md`. With neither file the section is empty and the build says so with a `cargo:warning`.
fn write_operator_rules(manifest: &Path) {
    let [root, export] = rules_files(manifest);
    let rules = if root.is_file() {
        let text = std::fs::read_to_string(&root).unwrap_or_else(|e| panic!("reading {}: {e}", root.display()));
        operator_rules_section(&text).unwrap_or_else(|| {
            panic!(
                "{} has no non-empty \"{OPERATOR_RULES_HEADING}\" section",
                root.display()
            )
        })
    } else if export.is_file() {
        let text = std::fs::read_to_string(&export).unwrap_or_else(|e| panic!("reading {}: {e}", export.display()));
        let text = text.trim().to_owned();
        assert!(!text.is_empty(), "{} is empty", export.display());
        text
    } else {
        println!(
            "cargo:warning=no operator rules: neither {} (the repo's DECISIONS.md) nor {} (the export's copy) exists; the prompt's operator_rules section is empty",
            root.display(),
            export.display()
        );
        String::new()
    };
    let out = std::env::var_os("OUT_DIR").unwrap_or_else(|| panic!("cargo sets OUT_DIR"));
    std::fs::write(Path::new(&out).join("operator_rules.md"), rules)
        .unwrap_or_else(|e| panic!("writing the operator rules: {e}"));
}

/// The text under the `## Operator rules` heading of `decisions`, up to the next `## ` heading, trimmed. `None` when the
/// heading is missing or the section is empty.
fn operator_rules_section(decisions: &str) -> Option<String> {
    let mut lines = decisions.lines();
    lines.by_ref().find(|line| line.trim_end() == OPERATOR_RULES_HEADING)?;
    let body: Vec<&str> = lines.take_while(|line| !line.starts_with("## ")).collect();
    let text = body.join("\n").trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// The trimmed stdout of `git -C dir <args>`, or `Err` when git is missing, the command fails or prints nothing.
fn git(dir: &Path, args: &[&str]) -> Result<String, ()> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|_| ())?;
    if !out.status.success() {
        return Err(());
    }
    String::from_utf8(out.stdout)
        .map(|text| text.trim().to_owned())
        .map_err(|_| ())
        .and_then(|text| if text.is_empty() { Err(()) } else { Ok(text) })
}

/// The UTC calendar date of `now`, `YYYY-MM-DD` (days since the epoch to a civil date: Howard Hinnant's algorithm).
fn utc_date(now: SystemTime) -> String {
    let days = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs() / 86_400).ok())
        .unwrap_or(0);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}
