//! `spidair ext build`: writes the generated workspace (`spidair-userexts`) for the enabled user extensions that have a
//! converted crate, builds its binary (`eb cargo` when `eb` is on PATH, else `cargo`), and copies the binary next to
//! this executable as `spidair-ext`. The workspace is `<extensions dir>/build/`; the build is not run by any test.

use std::path::Path;
use std::process::ExitCode;
use std::{env, fs};

use spidair_extmgr::{Entry, ExtState, Origin};
use spidair_userexts::{UserExt, build_command, engine_dir, output_binary, write_workspace};

use crate::ext_cli::{Setup, extensions_dir};

/// The generated workspace, under the user extensions dir.
const BUILD_DIR: &str = "build";
/// The name of the built binary next to `spidair`.
const BIN_NAME: &str = "spidair-ext";

/// Runs `spidair ext build`. Errors go to stderr with exit 1.
pub(crate) fn run_cli() -> ExitCode {
    match build() {
        Ok(code) => code,
        Err(message) => {
            eprintln!("spidair ext build: {message}");
            ExitCode::FAILURE
        }
    }
}

fn build() -> Result<ExitCode, String> {
    let ext_dir = extensions_dir()?;
    let setup = Setup::load(&[])?;
    let config = setup.config()?;
    let root = ext_dir.join(BUILD_DIR);
    let exts = prepare(&setup.entries(&config), &ext_dir, &root, &engine_dir())?;
    let ids: Vec<&str> = exts.iter().map(|e| e.id.as_str()).collect();
    println!(
        "workspace: {} ({} user extension(s){})",
        root.display(),
        exts.len(),
        if ids.is_empty() {
            String::new()
        } else {
            format!(": {}", ids.join(", "))
        }
    );
    let status = build_command(&root)
        .status()
        .map_err(|e| format!("cannot start the build (eb or cargo): {e}"))?;
    if !status.success() {
        return Err(format!(
            "the build failed ({status}); the workspace is kept in {}",
            root.display()
        ));
    }
    let dest = installed_path()?;
    replace_binary(&output_binary(&root), &dest)?;
    println!("built {}", dest.display());
    println!("list the linked extensions: {} ext list", dest.display());
    Ok(ExitCode::SUCCESS)
}

/// Writes the workspace at `root` for the enabled user extensions in `entries` whose crate is in `<ext_dir>/<id>`
/// (Cargo.toml and src/lib.rs). Other enabled ones are reported on stderr and left out. Returns the linked ones.
pub(crate) fn prepare(entries: &[Entry], ext_dir: &Path, root: &Path, engine: &Path) -> Result<Vec<UserExt>, String> {
    let mut exts = Vec::new();
    for entry in entries {
        let enabled = matches!(entry.state, ExtState::Validated | ExtState::Active);
        if entry.origin != Origin::User || !enabled {
            continue;
        }
        let dir = ext_dir.join(&entry.id);
        if dir.join("Cargo.toml").is_file() && dir.join("src/lib.rs").is_file() {
            exts.push(UserExt {
                id: entry.id.clone(),
                dir,
            });
        } else {
            eprintln!(
                "skipped {}: no converted crate in {} (run spidair ext install)",
                entry.id,
                dir.display()
            );
        }
    }
    write_workspace(root, engine, &exts).map_err(|e| format!("cannot write {}: {e}", root.display()))?;
    Ok(exts)
}

/// Puts the built binary at `dest`: copied beside it first, then renamed over it, so a reader or a running `spidair-ext`
/// never sees a partial file (on Unix a running executable can be renamed over; writing it in place fails).
fn replace_binary(built: &Path, dest: &Path) -> Result<(), String> {
    let tmp = dest.with_extension(format!("tmp-{}", std::process::id()));
    let copy = fs::copy(built, &tmp).map_err(|e| format!("cannot copy the binary to {}: {e}", tmp.display()));
    if let Err(e) = copy {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = spidair_types::replace_file(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot replace {}: {e}", dest.display()));
    }
    Ok(())
}

/// `spidair-ext` next to the running executable (`.exe` on Windows).
fn installed_path() -> Result<std::path::PathBuf, String> {
    let exe = env::current_exe().map_err(|e| format!("cannot find this executable: {e}"))?;
    let dir = exe.parent().ok_or("this executable has no directory")?;
    Ok(dir.join(format!("{BIN_NAME}{}", env::consts::EXE_SUFFIX)))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use spidair_extmgr::{Entry, ExtState, Origin};

    use super::prepare;

    fn entry(id: &str, origin: Origin, state: ExtState) -> Entry {
        Entry {
            id: id.to_string(),
            origin,
            state,
            message: None,
        }
    }

    /// The engine checkout at run time: nextest and cargo set `CARGO_MANIFEST_DIR` for the test process (also under
    /// `--workspace-remap`, so a Windows test copy names the tree it was extracted into). The compile-time path is only
    /// the fallback, and it is a Linux build path in a cross-built Windows binary.
    fn engine() -> PathBuf {
        std::env::var_os("CARGO_MANIFEST_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from)
            .join("../..")
    }

    fn fixture_crate(dir: &Path, id: &str) {
        fs::create_dir_all(dir.join("src")).expect("mkdir");
        fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"ext-{id}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nspidair-ext = {{ path = \"../../x\" }}\n"),
        )
        .expect("write");
        fs::write(dir.join("src/lib.rs"), "pub fn extension() {}\n").expect("write");
        fs::write(
            dir.join("extension.toml"),
            format!("id = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\napi = \"^1\"\ndefault_on = false\ndescription = \"x\"\n"),
        )
        .expect("write");
    }

    #[test]
    fn zero_user_extensions_write_a_workspace_with_empty_manifests() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("build");
        let exts = prepare(
            &[entry("away", Origin::Builtin, ExtState::Active)],
            tmp.path(),
            &root,
            &engine(),
        )
        .expect("prepare");
        assert_eq!(exts.len(), 0);
        let lib = fs::read_to_string(root.join("spidair-user-exts/src/lib.rs")).expect("lib.rs");
        assert!(
            lib.contains("pub fn manifests() -> Vec<&'static str> {\n    vec![\n\n    ]"),
            "{lib}"
        );
        assert!(!lib.contains("include_str!"), "{lib}");
        assert!(!root.join("exts").exists());
        assert!(root.join("spidair-bin/src/main.rs").is_file());
    }

    #[test]
    fn only_enabled_user_extensions_with_a_crate_are_linked() {
        let tmp = tempfile::tempdir().expect("tempdir");
        fixture_crate(&tmp.path().join("hello"), "hello");
        // The disabled one has a crate too: only its state keeps it out.
        fixture_crate(&tmp.path().join("off"), "off");
        fs::create_dir_all(tmp.path().join("bare")).expect("mkdir");
        let root = tmp.path().join("build");
        let entries = [
            entry("hello", Origin::User, ExtState::Validated),
            entry("bare", Origin::User, ExtState::Validated),
            entry("off", Origin::User, ExtState::Disabled),
        ];
        let exts = prepare(&entries, tmp.path(), &root, &engine()).expect("prepare");
        assert_eq!(exts.len(), 1);
        assert_eq!(exts[0].id, "hello");
        let lib = fs::read_to_string(root.join("spidair-user-exts/src/lib.rs")).expect("lib.rs");
        assert!(lib.contains("ext_hello::extension()"), "{lib}");
        assert!(lib.contains("extension.toml"), "{lib}");
        assert!(root.join("exts/hello/src/lib.rs").is_file());
    }

    /// A new build replaces a running `spidair-ext` atomically: the destination is the new bytes, never a partial copy.
    #[cfg(unix)]
    #[test]
    fn a_running_binary_is_replaced_atomically() {
        use std::os::unix::fs::PermissionsExt as _;
        let sleep = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .find(|p| Path::new(p).is_file())
            .expect("sleep binary");
        let tmp = tempfile::tempdir().expect("tempdir");
        let dest = tmp.path().join("spidair-ext");
        fs::copy(sleep, &dest).expect("copy old binary");
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut running = std::process::Command::new(&dest).arg("30").spawn().expect("run old");
        let built = tmp.path().join("built");
        fs::write(&built, "new binary bytes").expect("write new");
        let result = super::replace_binary(&built, &dest);
        let _ = running.kill();
        let _ = running.wait();
        result.expect("a running binary is replaced by rename");
        assert_eq!(fs::read_to_string(&dest).expect("read new"), "new binary bytes");
    }
}
