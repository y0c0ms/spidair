//! The shell of the Jobs tab's shell pane, as Settings → Harness → Jobs → Shell chooses it: the shells found on this
//! machine (the row's choices, each with its path), the default detection picks, and the program a saved or an
//! environment choice resolves to.
//!
//! Detection reads the environment, the PATH and the file system through [`Host`], so its tests inject them;
//! [`detected`] is the result on this machine, detected once per process.
//!
//! Unix: the default is the login shell (`$SHELL`, else the user's entry in `/etc/passwd`), and the choices are the
//! shells of `/etc/shells` that exist. Windows: the default is the default profile of Windows Terminal (its `settings.json`,
//! packaged or not, when it is readable and names an existing program), else `pwsh.exe` on PATH, else `powershell.exe`;
//! the choices are PowerShell 7, Windows PowerShell, Git Bash, `cmd.exe` and `wsl.exe`, whichever exist.

use std::sync::OnceLock;

use serde_json::Value;

/// What detection reads: environment variables, whether the shells are Windows programs, and files and folders.
pub trait Host {
    /// The value of environment variable `name`, `None` when it is not set.
    fn var(&self, name: &str) -> Option<String>;
    /// Whether this is Windows: PATH is split at `;` and paths are joined with `\`.
    fn windows(&self) -> bool;
    /// Whether `path` is an existing file.
    fn is_file(&self, path: &str) -> bool;
    /// The text of the file at `path`, `None` when it cannot be read.
    fn read(&self, path: &str) -> Option<String>;
    /// The paths of the folders directly inside `dir`, `None` or an empty list when it cannot be read.
    fn subdirs(&self, dir: &str) -> Vec<String>;
    /// Whether a WSL distribution is registered for the user (the `Lxss` key of the registry has entries). Always false
    /// off Windows.
    fn wsl_installed(&self) -> bool;
}

/// The host of this process: its environment and its file system.
pub struct SystemHost;

impl Host for SystemHost {
    fn var(&self, name: &str) -> Option<String> {
        if name == "PATH" {
            // Without the folders that do not answer.
            let dirs = std::env::join_paths(spidair_types::path_dirs()).ok()?;
            return dirs.into_string().ok();
        }
        std::env::var(name).ok()
    }

    fn windows(&self) -> bool {
        cfg!(windows)
    }

    fn is_file(&self, path: &str) -> bool {
        std::path::Path::new(path).is_file()
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }

    fn subdirs(&self, dir: &str) -> Vec<String> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    #[cfg(windows)]
    fn wsl_installed(&self) -> bool {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
            .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Lxss")
            .is_ok_and(|lxss| lxss.enum_keys().next().is_some())
    }

    #[cfg(not(windows))]
    fn wsl_installed(&self) -> bool {
        false
    }
}

/// The shells this machine has, and the one detection picks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    /// The shell used when nothing is saved and no environment variable names one.
    pub default: String,
    /// The shells the Shell row offers, each a program path. The default is always one of them.
    pub choices: Vec<String>,
}

/// The detection on this machine, made on the first call and kept for the process.
pub fn detected() -> &'static Detected {
    static DETECTED: OnceLock<Detected> = OnceLock::new();
    DETECTED.get_or_init(|| detect(&SystemHost))
}

/// The detection on `host`: the default and the choices of its platform.
pub fn detect(host: &dyn Host) -> Detected {
    if host.windows() { windows(host) } else { unix(host) }
}

/// The name the Shell row shows for `program`: the Windows shells by their programs (`PowerShell 7`, `Windows PowerShell`,
/// `cmd`, `Git Bash`, `WSL`), any other by its file name without `.exe`.
pub fn shell_name(program: &str) -> String {
    let file = program
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    match file.as_str() {
        "pwsh.exe" => "PowerShell 7".to_owned(),
        "powershell.exe" => "Windows PowerShell".to_owned(),
        "cmd.exe" => "cmd".to_owned(),
        "bash.exe" => "Git Bash".to_owned(),
        "wsl.exe" => "WSL".to_owned(),
        _ => file.strip_suffix(".exe").unwrap_or(&file).to_owned(),
    }
}

/// Where the program the shell starts with comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// `SPIDAIR_SHELL`, which overrides the other choices.
    Environment,
    /// The shell saved in settings.json (`jobs.shell`), which is an existing file.
    Saved,
    /// The detected default.
    Detected,
}

/// The program the shell starts with, where it came from, and the saved shell that was not found (the default is used
/// instead of it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    /// The program to start.
    pub program: String,
    /// Where [`Resolution::program`] came from.
    pub source: Source,
    /// The saved shell when it is not an existing file.
    pub missing: Option<String>,
}

/// The program to start: `environment` (`SPIDAIR_SHELL`) when it names one, else the `saved` shell when it exists, else
/// the detected default. A saved shell that does not exist is reported in [`Resolution::missing`].
pub fn resolve(host: &dyn Host, detected: &Detected, saved: Option<&str>, environment: Option<&str>) -> Resolution {
    if let Some(program) = non_empty(environment) {
        return Resolution {
            program: program.to_owned(),
            source: Source::Environment,
            missing: None,
        };
    }
    match non_empty(saved) {
        Some(path) if host.is_file(path) => Resolution {
            program: path.to_owned(),
            source: Source::Saved,
            missing: None,
        },
        Some(path) => Resolution {
            program: detected.default.clone(),
            source: Source::Detected,
            missing: Some(path.to_owned()),
        },
        None => Resolution {
            program: detected.default.clone(),
            source: Source::Detected,
            missing: None,
        },
    }
}

/// The notice for a saved shell that was not found: the path and the default used instead.
pub fn missing_notice(resolution: &Resolution) -> Option<String> {
    resolution
        .missing
        .as_ref()
        .map(|path| format!("shell {path} is not found: {} is used", resolution.program))
}

fn non_empty(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty())
}

fn unix(host: &dyn Host) -> Detected {
    let login = non_empty(host.var("SHELL").as_deref())
        .map(str::to_owned)
        .or_else(|| passwd_shell(host))
        .filter(|path| host.is_file(path))
        .unwrap_or_else(|| "/bin/sh".to_owned());
    let mut choices: Vec<String> = Vec::new();
    for line in host.read("/etc/shells").unwrap_or_default().lines() {
        let path = line.trim();
        if !path.is_empty() && !path.starts_with('#') && host.is_file(path) && !choices.iter().any(|c| c == path) {
            choices.push(path.to_owned());
        }
    }
    if !choices.contains(&login) {
        choices.insert(0, login.clone());
    }
    Detected {
        default: login,
        choices,
    }
}

/// The login shell of the user in `$USER` (or `$LOGNAME`), from the seventh field of its `/etc/passwd` line.
fn passwd_shell(host: &dyn Host) -> Option<String> {
    let user = host.var("USER").or_else(|| host.var("LOGNAME"))?;
    let passwd = host.read("/etc/passwd")?;
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.first() == Some(&user.as_str()))
            .then(|| fields.get(6).map(|shell| (*shell).to_owned()))
            .flatten()
            .filter(|shell| !shell.is_empty())
    })
}

fn windows(host: &dyn Host) -> Detected {
    let root = host
        .var("SystemRoot")
        .or_else(|| host.var("WINDIR"))
        .unwrap_or_else(|| "C:\\Windows".to_owned());
    let default = terminal_default(host)
        .or_else(|| find_on_path(host, "pwsh.exe"))
        .or_else(|| find_on_path(host, "powershell.exe"))
        .unwrap_or_else(|| join(host, &root, "System32\\WindowsPowerShell\\v1.0\\powershell.exe"));
    let program_files = host
        .var("ProgramFiles")
        .unwrap_or_else(|| "C:\\Program Files".to_owned());
    let candidates = [
        find_on_path(host, "pwsh.exe"),
        existing(
            host,
            join(host, &root, "System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
        )
        .or_else(|| find_on_path(host, "powershell.exe")),
        existing(host, join(host, &program_files, "Git\\bin\\bash.exe")).or_else(|| git_bash(host)),
        existing(host, join(host, &root, "System32\\cmd.exe")).or_else(|| find_on_path(host, "cmd.exe")),
        existing(host, join(host, &root, "System32\\wsl.exe")).filter(|_| host.wsl_installed()),
    ];
    let mut choices: Vec<String> = Vec::new();
    for path in candidates.into_iter().flatten() {
        if !choices.contains(&path) {
            choices.push(path);
        }
    }
    if !choices.contains(&default) {
        choices.insert(0, default.clone());
    }
    Detected { default, choices }
}

/// The program of the default profile of Windows Terminal: its `settings.json` in the packaged install (any
/// `Microsoft.WindowsTerminal_*` package) or the unpackaged one, the first that can be read. `None` when none can be read,
/// when the profile has no command line, or when its program does not exist.
fn terminal_default(host: &dyn Host) -> Option<String> {
    let local = host.var("LOCALAPPDATA")?;
    let mut files: Vec<String> = host
        .subdirs(&join(host, &local, "Packages"))
        .into_iter()
        .filter(|dir| {
            dir.rsplit('\\')
                .next()
                .is_some_and(|name| name.starts_with("Microsoft.WindowsTerminal_"))
        })
        .map(|dir| join(host, &dir, "LocalState\\settings.json"))
        .collect();
    files.push(join(host, &local, "Microsoft\\Windows Terminal\\settings.json"));
    let text = files.iter().find_map(|file| host.read(file))?;
    let commandline = default_commandline(&text)?;
    executable(host, &commandline)
}

/// The command line of the default profile in a Windows Terminal `settings.json` (the profile named by `defaultProfile`,
/// else the first one). Lines that start with `//` are skipped, as Windows Terminal allows comments.
fn default_commandline(text: &str) -> Option<String> {
    let without_comments: String = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let settings: Value = serde_json::from_str(&without_comments).ok()?;
    let profiles = settings
        .pointer("/profiles/list")
        .or_else(|| settings.get("profiles"))?
        .as_array()?;
    let profile = match settings.get("defaultProfile").and_then(Value::as_str) {
        Some(guid) => profiles
            .iter()
            .find(|profile| profile.get("guid").and_then(Value::as_str) == Some(guid))?,
        None => profiles.first()?,
    };
    profile.get("commandline").and_then(Value::as_str).map(str::to_owned)
}

/// The existing program a command line starts (its first word, or the quoted one), with `%NAME%` variables expanded. A
/// bare name is looked up on PATH. `None` when it is not an existing file.
fn executable(host: &dyn Host, commandline: &str) -> Option<String> {
    let expanded = expand_variables(host, commandline.trim());
    let program = match expanded.strip_prefix('"') {
        Some(rest) => rest.split_once('"').map(|(program, _)| program.to_owned())?,
        None => expanded.split_whitespace().next()?.to_owned(),
    };
    if program.contains(['\\', '/']) {
        existing(host, program)
    } else {
        find_on_path(host, &program)
    }
}

/// `text` with each `%NAME%` that is a set variable replaced by its value; an unset one is kept as written, and a `%`
/// that no other closes is kept too.
fn expand_variables(host: &dyn Host, text: &str) -> String {
    // The pieces alternate: text, then a name closed by the next `%`, then text, and so on.
    let pieces: Vec<&str> = text.split('%').collect();
    let mut out = String::new();
    let mut at = 0;
    while let Some(piece) = pieces.get(at) {
        out.push_str(piece);
        match (pieces.get(at + 1), pieces.get(at + 2)) {
            (Some(name), Some(_)) => {
                out.push_str(&host.var(name).unwrap_or_else(|| format!("%{name}%")));
                at += 2;
            }
            (Some(rest), None) => {
                out.push('%');
                out.push_str(rest);
                break;
            }
            (None, _) => break,
        }
    }
    out
}

/// The first existing `name` in the folders of PATH.
fn find_on_path(host: &dyn Host, name: &str) -> Option<String> {
    let separator = if host.windows() { ';' } else { ':' };
    host.var("PATH")?
        .split(separator)
        .filter(|dir| !dir.is_empty())
        .map(|dir| join(host, dir, name))
        .find(|path| host.is_file(path))
}

/// Git Bash of a Git for Windows install: the `bin\bash.exe` of the install that holds a `git.exe` on PATH, else the
/// per-user install in `%LOCALAPPDATA%\Programs\Git`.
fn git_bash(host: &dyn Host) -> Option<String> {
    let from_path = host
        .var("PATH")
        .unwrap_or_default()
        .split(';')
        .filter(|dir| !dir.is_empty())
        .filter(|dir| host.is_file(&join(host, dir, "git.exe")))
        .find_map(|dir| git_bash_above(host, dir));
    from_path.or_else(|| {
        let local = host.var("LOCALAPPDATA")?;
        existing(host, join(host, &local, "Programs\\Git\\bin\\bash.exe"))
    })
}

/// The `bin\bash.exe` of the folder `dir` (where a `git.exe` is) or of one of its three ancestors: `Git\cmd`, `Git\bin`
/// and `Git\mingw64\bin` all lead to the install's `Git` folder.
fn git_bash_above(host: &dyn Host, dir: &str) -> Option<String> {
    let mut folder = dir;
    for _ in 0..4 {
        if let Some(bash) = existing(host, join(host, folder, "bin\\bash.exe")) {
            return Some(bash);
        }
        folder = parent(folder)?;
    }
    None
}

/// The folder above `path` (`…\cmd` for `…\cmd\git.exe`), `None` at the top.
fn parent(path: &str) -> Option<&str> {
    path.rsplit_once(['\\', '/']).map(|(dir, _)| dir)
}

fn existing(host: &dyn Host, path: String) -> Option<String> {
    host.is_file(&path).then_some(path)
}

/// `dir` and `relative` joined with the platform's separator, without a doubled separator at the join.
fn join(host: &dyn Host, dir: &str, relative: &str) -> String {
    let separator = if host.windows() { '\\' } else { '/' };
    format!("{}{separator}{relative}", dir.trim_end_matches(['\\', '/']))
}

#[cfg(test)]
#[path = "shell_detect_tests.rs"]
mod tests;
