//! `spidair install`: sets up the managed install from the files of an unpacked release archive, for a PC where
//! `install.sh` cannot be downloaded or run. [`spidair_update::install_local`] does the work; this module is its wording.

use std::fmt::Write as _;
use std::path::Path;
use std::process::ExitCode;

use spidair_update::{Layout, LocalInstall, PathCheck, UpdateError, install_local};

/// The command as it is typed in the folder of an unpacked release (cmd and PowerShell; a Unix shell).
pub(crate) const COMMAND: &str = if cfg!(windows) {
    r".\spidair.exe install"
} else {
    "./spidair install"
};

/// Runs the command; the exit code is 1 when nothing was installed.
pub(crate) fn run() -> ExitCode {
    match install() {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("spidair install: {error}");
            ExitCode::FAILURE
        }
    }
}

fn install() -> Result<String, UpdateError> {
    let layout = Layout::locate()?;
    let exe = std::env::current_exe().map_err(UpdateError::Io)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(UpdateError::Io)?;
    let done = runtime.block_on(install_local(&layout, &exe))?;
    let path = layout.check_path(&std::env::var_os("PATH").unwrap_or_default());
    let agent_dir = spidair_config::AgentDir::locate().ok();
    Ok(report(
        &done,
        &layout,
        &path,
        agent_dir.as_ref().map(spidair_config::AgentDir::path),
    ))
}

/// What was done, what was moved, and what is left to do.
fn report(done: &LocalInstall, layout: &Layout, path: &PathCheck, agent_dir: Option<&Path>) -> String {
    let version = &done.version;
    let mut text = if done.copied {
        format!("spidair {version} is installed.\n")
    } else {
        format!(
            "spidair {version} was installed already; its links are in order.\n  To install another version, unpack its \
             archive and run `{COMMAND}` in that folder.\n"
        )
    };
    let _ = writeln!(text, "  programs: {}", layout.version_dir(version).display());
    let _ = writeln!(text, "  command:  {}", layout.launcher().display());
    if let Some(dir) = agent_dir {
        let _ = writeln!(text, "  settings, keys and sessions: unchanged, in {}", dir.display());
    }
    if let Some(previous) = &done.previous {
        let _ = writeln!(text, "  before:   {previous}, kept for `spidair update --rollback`");
    }
    for kept in &done.set_aside {
        let _ = writeln!(text, "  moved out of the way: {}", kept.display());
    }
    if !done.missing.is_empty() {
        let _ = writeln!(
            text,
            "\nNot found beside this program: {}. Without it, PDFs or voice do not work.\nUnpack the whole archive into \
             one folder and run `{COMMAND}` there again.",
            done.missing.join(", ")
        );
    }
    let bin = layout.bin_dir().display();
    if !path.on_path {
        let _ = writeln!(
            text,
            "\nOne step is left, so that `spidair` is found: add {bin} to your PATH."
        );
        text.push_str(&path_steps(layout.bin_dir()));
    }
    if let Some(other) = &path.other {
        let _ = writeln!(
            text,
            "\nAnother spidair comes first on your PATH and would start instead: {}\nRename or delete it (settings and \
             sessions are not in it).",
            other.display()
        );
    }
    let _ = writeln!(
        text,
        "\nClose the spidair windows that are open, then start `spidair` in a new terminal{}.",
        // Git Bash finds an `.exe` by its bare name, but not a `.cmd`.
        if cfg!(windows) {
            " (Git Bash: `spidair.cmd`)"
        } else {
            ""
        }
    );
    text.push_str("New versions from now on: `spidair update`.");
    text
}

/// How a user without admin rights adds `bin` to `PATH` for good.
fn path_steps(bin: &Path) -> String {
    if cfg!(windows) {
        format!(
            "  Start menu > type \"environment variables\" > \"Edit environment variables for your account\"\n  > Path > \
             Edit > New > {} > OK\n",
            bin.display()
        )
    } else {
        "  Add this line to ~/.profile (zsh: ~/.zprofile) and sign in again:\n  export PATH=\"$HOME/.local/bin:$PATH\"\n".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use semver::Version;
    use std::path::PathBuf;

    fn done() -> LocalInstall {
        LocalInstall {
            version: Version::new(0, 2, 13),
            previous: None,
            copied: true,
            missing: Vec::new(),
            set_aside: Vec::new(),
        }
    }

    fn ready() -> PathCheck {
        PathCheck {
            on_path: true,
            other: None,
        }
    }

    #[test]
    fn a_plain_install_has_no_open_steps() {
        let layout = Layout::for_home(Path::new("/home/x"));
        let text = report(&done(), &layout, &ready(), Some(Path::new("/home/x/agent")));
        assert!(text.starts_with("spidair 0.2.13 is installed.\n"), "{text}");
        assert!(text.contains("unchanged, in /home/x/agent"), "{text}");
        assert!(text.ends_with("New versions from now on: `spidair update`."), "{text}");
        for part in ["PATH", "out of the way", "before:", "Not found"] {
            assert!(!text.contains(part), "{part:?} in {text}");
        }
    }

    #[test]
    fn everything_that_needs_the_user_is_said() {
        let layout = Layout::for_home(Path::new("/home/x"));
        let done = LocalInstall {
            previous: Some(Version::new(0, 2, 12)),
            missing: vec!["spidair-pdf"],
            set_aside: vec![PathBuf::from("/home/x/.local/bin/spidair.old")],
            ..done()
        };
        let path = PathCheck {
            on_path: false,
            other: Some(PathBuf::from("/opt/spidair")),
        };
        let text = report(&done, &layout, &path, None);
        let bin = format!("add {} to your PATH", layout.bin_dir().display());
        for part in [
            "0.2.12, kept for `spidair update --rollback`",
            "moved out of the way: /home/x/.local/bin/spidair.old",
            "Not found beside this program: spidair-pdf.",
            &bin,
            "would start instead: /opt/spidair",
        ] {
            assert!(text.contains(part), "{part:?} in {text}");
        }
        assert!(
            !text.contains("settings, keys"),
            "an unknown folder is not named: {text}"
        );
    }

    #[test]
    fn a_second_run_says_how_another_version_is_installed() {
        let layout = Layout::for_home(Path::new("/home/x"));
        let done = LocalInstall {
            copied: false,
            ..done()
        };
        let text = report(&done, &layout, &ready(), None);
        assert!(text.starts_with("spidair 0.2.13 was installed already"), "{text}");
        assert!(text.contains(COMMAND), "{text}");
    }
}
