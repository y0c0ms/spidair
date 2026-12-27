//! `spidair browser setup [--dir P] [--repo URL]`: clones and builds the `BrowserMCP` fork where
//! [`crate::browser_lookup`] looks for it, on Linux and on Windows without administrator rights.
//!
//! The work is split like the lookup is: [`plan`] is pure (platform flag, environment, PATH and existence check are
//! passed in, see [`Env`]) and returns the [`Step`]s to run; [`Runner`] runs them (a fake in the tests, [`RealRunner`]
//! streaming the output of the real ones); [`setup`] ties the two. Nothing here touches the network in tests.
//!
//! Steps: `git clone` (the directory is missing) or `git fetch origin` (it is a clean checkout; a dirty one is
//! refused), `git checkout --detach` [`FORK_COMMIT`], pnpm, `pnpm install --frozen-lockfile`, `pnpm build`.
//!
//! pnpm needs no administrator rights, in this order: (1) `pnpm` already on PATH; (2) `corepack enable
//! --install-directory <tools> pnpm`; (3) `npm install --prefix <tools> pnpm@12.9.1`, which puts it in
//! `<tools>/node_modules/.bin`; (4) neither: stop and say to install Node.js 24 (the per-user installer needs no
//! admin rights). `<tools>` is `<home>/.config/spidair/tools` ([`tools_dir`]); its bin directory is put first on the
//! PATH of every child. On Windows `npm`, `pnpm` and `corepack` are `.cmd` shims: the plan names the explicit `.cmd`
//! file found on PATH and the runner starts it with `std::process::Command`, which runs batch files deliberately.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

use crate::browser_lookup::{built_paths, fork_dir, join};

/// The fork commit the setup checks out: `forgejo/main` of `y0c0ms/browsermcp-spidair`. Bump it here.
pub(crate) const FORK_COMMIT: &str = "02ca4baa0ed00b8d863e4d6a0d8eca7c2b488bfa";
/// The environment variable that names the fork's clone URL. No repository is built in: a missing checkout needs one.
pub(crate) const REPO_ENV: &str = "SPIDAIR_BROWSERMCP_REPO";
/// What a missing checkout needs when no clone URL is given.
const NO_REPO: &str =
    "no BrowserMCP fork repository is set: pass --repo, or set SPIDAIR_BROWSERMCP_REPO to its clone URL";
/// The pnpm version the fork pins (`packageManager` in its package.json).
const PNPM_VERSION: &str = "12.9.1";
/// The tools directory under the home directory.
const TOOLS_DIR: &[&str] = &[".config", "spidair", "tools"];
/// What is printed when the build worked.
const NEXT: &str = "Next: start spidair, open the Browser tab (alt+3), press F6, type a URL, Enter.";

/// What [`plan`] looks at. The real call passes `std::env`, the home directory, the PATH split and `Path::exists`.
pub(crate) struct Env<'a> {
    /// Windows layout (`.cmd` shims, backslashes) when true.
    pub(crate) windows: bool,
    pub(crate) var: &'a dyn Fn(&str) -> Option<OsString>,
    pub(crate) home: &'a Path,
    pub(crate) path_dirs: &'a [PathBuf],
    pub(crate) exists: &'a dyn Fn(&Path) -> bool,
}

/// The command line options.
#[derive(Debug, Clone, Default)]
pub(crate) struct Options {
    /// The checkout directory; the lookup's fork directory when absent.
    pub(crate) dir: Option<PathBuf>,
    /// The clone URL; `SPIDAIR_BROWSERMCP_REPO` when absent. A missing checkout needs one.
    pub(crate) repo: Option<String>,
}

/// What the checkout directory holds, found by the caller (it takes a `git status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirState {
    Missing,
    Clean,
    Dirty,
}

/// One command to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    /// What it does, printed before it runs.
    pub(crate) label: String,
    /// The program: the file found on PATH, or the file an earlier step creates.
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<String>,
    /// The working directory; the current one when absent.
    pub(crate) cwd: Option<PathBuf>,
    /// Directories put in front of the child's PATH.
    pub(crate) path_extra: Vec<PathBuf>,
}

/// The steps, in order, and where they work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) dir: PathBuf,
    pub(crate) repo: String,
    /// Created before the first step when the plan installs pnpm into it.
    pub(crate) tools_dir: Option<PathBuf>,
    pub(crate) steps: Vec<Step>,
}

/// Runs steps. The fake in the tests records them.
pub(crate) trait Runner {
    /// Runs the step with output shown to the user; an error says what failed.
    fn run(&mut self, step: &Step) -> Result<(), String>;
    /// Runs the step and returns its stdout.
    fn capture(&mut self, step: &Step) -> Result<String, String>;
    /// Creates the directory and its parents.
    fn ensure_dir(&mut self, dir: &Path) -> Result<(), String>;
}

/// The repository URL: the option, else the environment; empty when neither names one.
pub(crate) fn repo_url(env: &dyn Fn(&str) -> Option<OsString>, option: Option<&str>) -> String {
    option
        .map(str::to_owned)
        .or_else(|| {
            env(REPO_ENV)
                .map(|v| v.to_string_lossy().into_owned())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_default()
}

/// The directory the pnpm install goes to.
pub(crate) fn tools_dir(windows: bool, home: &Path) -> PathBuf {
    join(windows, home, TOOLS_DIR)
}

/// The exact commands that do by hand what the setup does, for PowerShell (Windows) or sh (Linux). One list is used
/// by the setup failure and by the lookup's "fork not built" text.
pub(crate) fn manual_commands(windows: bool, repo: &str, dir: &Path) -> String {
    let repo = if repo.is_empty() { "<clone URL>" } else { repo };
    let dir = dir.display();
    let lines: Vec<String> = if windows {
        let dir = windows_dir(&dir.to_string());
        vec![
            format!("git clone {repo} {dir}"),
            format!("cd {dir}"),
            format!("git checkout {FORK_COMMIT}"),
            format!("npm install -g pnpm@{PNPM_VERSION}   # per-user %APPDATA%\\npm, no admin rights"),
            "pnpm install --frozen-lockfile".to_owned(),
            "pnpm build".to_owned(),
        ]
    } else {
        vec![
            format!("git clone {repo} '{dir}'"),
            format!("cd '{dir}'"),
            format!("git checkout {FORK_COMMIT}"),
            format!(
                "npm install -g --prefix \"$HOME/.local\" pnpm@{PNPM_VERSION}   # no root; needs $HOME/.local/bin on PATH"
            ),
            "pnpm install --frozen-lockfile".to_owned(),
            "pnpm build".to_owned(),
        ]
    };
    lines.iter().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n")
}

/// A Windows path for PowerShell: `"$env:USERPROFILE\..."` when it starts with the user profile, else quoted as is.
fn windows_dir(dir: &str) -> String {
    let home_tail = dir
        .strip_prefix("C:\\Users\\")
        .and_then(|rest| rest.split_once('\\'))
        .map(|(_, tail)| tail);
    match home_tail {
        Some(tail) => format!("\"$env:USERPROFILE\\{tail}\""),
        None => format!("\"{dir}\""),
    }
}

/// The first existing `names` file in the PATH directories.
fn find(env: &Env<'_>, names: &[String]) -> Option<PathBuf> {
    env.path_dirs
        .iter()
        .flat_map(|dir| names.iter().map(move |name| join(env.windows, dir, &[name.as_str()])))
        .find(|path| (env.exists)(path))
}

/// `name` as a program file: `name.exe` then `name.cmd` on Windows, the bare name elsewhere.
fn names(windows: bool, name: &str, shim_only: bool) -> Vec<String> {
    match (windows, shim_only) {
        (false, _) => vec![name.to_owned()],
        (true, false) => vec![format!("{name}.exe")],
        (true, true) => vec![format!("{name}.exe"), format!("{name}.cmd")],
    }
}

/// Where pnpm comes from: the pnpm program, the step that installs it, the directory that step fills, and the PATH
/// directories the children need.
type Route = (PathBuf, Option<Step>, Option<PathBuf>, Vec<PathBuf>);

/// The pnpm route in the order of the module docs; an error when no Node tool is on PATH.
fn pnpm_route(env: &Env<'_>) -> Result<Route, String> {
    let tools = tools_dir(env.windows, env.home);
    let shim = |name: &str| find(env, &names(env.windows, name, true));
    let pnpm_name = if env.windows { "pnpm.cmd" } else { "pnpm" };
    if let Some(pnpm) = shim("pnpm") {
        Ok((pnpm, None, None, Vec::new()))
    } else if let Some(corepack) = shim("corepack") {
        let step = Step {
            label: "enable pnpm with corepack".to_owned(),
            program: corepack,
            args: ["enable", "--install-directory", &tools.to_string_lossy(), "pnpm"]
                .map(str::to_owned)
                .to_vec(),
            cwd: None,
            path_extra: vec![tools.clone()],
        };
        Ok((
            join(env.windows, &tools, &[pnpm_name]),
            Some(step),
            Some(tools.clone()),
            vec![tools],
        ))
    } else if let Some(npm) = shim("npm") {
        let bin = join(env.windows, &tools, &["node_modules", ".bin"]);
        let step = Step {
            label: format!("install pnpm {PNPM_VERSION} with npm"),
            program: npm,
            args: [
                "install",
                "--prefix",
                &tools.to_string_lossy(),
                &format!("pnpm@{PNPM_VERSION}"),
            ]
            .map(str::to_owned)
            .to_vec(),
            cwd: None,
            path_extra: vec![bin.clone()],
        };
        Ok((
            join(env.windows, &bin, &[pnpm_name]),
            Some(step),
            Some(tools),
            vec![bin],
        ))
    } else {
        Err(
            "Neither pnpm, corepack nor npm was found on PATH. Install Node.js 24 (the per-user installer needs \
             no admin rights), open a new terminal, and run the setup again."
                .to_owned(),
        )
    }
}

/// The steps for `options` in the environment `env`, given what the checkout directory holds. An error is the
/// sentence that says what is missing or refused.
pub(crate) fn plan(env: &Env<'_>, options: &Options, dir_state: DirState) -> Result<Plan, String> {
    let dir = options.dir.clone().unwrap_or_else(|| fork_dir(env.windows, env.home));
    let repo = repo_url(env.var, options.repo.as_deref());
    let git = find(env, &names(env.windows, "git", false)).ok_or_else(|| {
        let hint = if env.windows {
            "Install Git for Windows (the per-user installer needs no admin rights)"
        } else {
            "Install git with your package manager"
        };
        format!("git was not found on PATH. {hint}.")
    })?;
    if dir_state == DirState::Dirty {
        return Err(format!(
            "{} has uncommitted changes; the setup will not touch it. Commit or stash them, or pass another --dir.",
            dir.display()
        ));
    }
    if dir_state == DirState::Missing && repo.is_empty() {
        return Err(NO_REPO.to_owned());
    }

    let (pnpm, install, tools_dir, extra) = pnpm_route(env)?;

    let git_step = |label: &str, args: &[&str], cwd: Option<&Path>| Step {
        label: label.to_owned(),
        program: git.clone(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd: cwd.map(Path::to_path_buf),
        path_extra: extra.clone(),
    };
    let pnpm_step = |label: &str, args: &[&str]| Step {
        label: label.to_owned(),
        program: pnpm.clone(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        cwd: Some(dir.clone()),
        path_extra: extra.clone(),
    };
    let mut steps = Vec::new();
    if dir_state == DirState::Missing {
        steps.push(git_step(
            "clone the fork",
            &["clone", &repo, &dir.to_string_lossy()],
            None,
        ));
    } else {
        steps.push(git_step("fetch the fork", &["fetch", "origin"], Some(&dir)));
    }
    steps.push(git_step(
        "check out the pinned commit",
        &["checkout", "--detach", FORK_COMMIT],
        Some(&dir),
    ));
    steps.extend(install);
    steps.push(pnpm_step("install the dependencies", &["install", "--frozen-lockfile"]));
    steps.push(pnpm_step("build the extension and the daemon", &["build"]));
    Ok(Plan {
        dir,
        repo,
        tools_dir,
        steps,
    })
}

/// The step that tells whether the checkout has local changes.
fn status_step(env: &Env<'_>, dir: &Path) -> Option<Step> {
    find(env, &names(env.windows, "git", false)).map(|git| Step {
        label: "check the checkout".to_owned(),
        program: git,
        args: ["status", "--porcelain"].map(str::to_owned).to_vec(),
        cwd: Some(dir.to_path_buf()),
        path_extra: Vec::new(),
    })
}

/// Runs the whole setup. `Ok` is the closing message; `Err` the failure, with the manual commands appended.
pub(crate) fn setup(env: &Env<'_>, options: &Options, runner: &mut dyn Runner) -> Result<String, String> {
    let dir = options.dir.clone().unwrap_or_else(|| fork_dir(env.windows, env.home));
    let repo = repo_url(env.var, options.repo.as_deref());
    let with_manual = |problem: String| {
        format!(
            "{problem}\nTo do it by hand:\n{}",
            manual_commands(env.windows, &repo, &dir)
        )
    };
    let state = if (env.exists)(&dir) {
        let step = status_step(env, &dir).ok_or_else(|| with_manual(plan_error(env, options)))?;
        let out = runner.capture(&step).map_err(&with_manual)?;
        if out.trim().is_empty() {
            DirState::Clean
        } else {
            DirState::Dirty
        }
    } else {
        DirState::Missing
    };
    let plan = plan(env, options, state).map_err(&with_manual)?;
    if let Some(tools) = &plan.tools_dir {
        runner.ensure_dir(tools).map_err(&with_manual)?;
    }
    for step in &plan.steps {
        runner.run(step).map_err(&with_manual)?;
    }
    let (extension, daemon) = built_paths(env.windows, &plan.dir);
    for path in [&extension, &daemon] {
        if !(env.exists)(path) {
            return Err(with_manual(format!(
                "The build finished but {} is missing.",
                path.display()
            )));
        }
    }
    Ok(format!("Built at {}. {NEXT}", plan.dir.display()))
}

/// The error [`plan`] gives for the same input with a missing directory (used when `git` is not on PATH).
fn plan_error(env: &Env<'_>, options: &Options) -> String {
    plan(env, options, DirState::Missing).err().unwrap_or_default()
}

/// Runs the steps for real: output streams to the terminal.
pub(crate) struct RealRunner;

impl RealRunner {
    fn command(step: &Step) -> Command {
        let mut command = Command::new(&step.program);
        command.args(&step.args).stdin(Stdio::null());
        if let Some(cwd) = &step.cwd {
            command.current_dir(cwd);
        }
        if !step.path_extra.is_empty() {
            let current = std::env::var_os("PATH").unwrap_or_default();
            let dirs = step.path_extra.iter().cloned().chain(std::env::split_paths(&current));
            if let Ok(path) = std::env::join_paths(dirs) {
                command.env("PATH", path);
            }
        }
        command
    }
}

impl Runner for RealRunner {
    fn run(&mut self, step: &Step) -> Result<(), String> {
        println!("==> {}: {} {}", step.label, step.program.display(), step.args.join(" "));
        let status = Self::command(step)
            .status()
            .map_err(|e| format!("{}: cannot start {}: {e}", step.label, step.program.display()))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("{} failed ({status}).", step.label))
        }
    }

    fn capture(&mut self, step: &Step) -> Result<String, String> {
        let output = Self::command(step)
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| format!("{}: cannot start {}: {e}", step.label, step.program.display()))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(format!(
                "{} failed ({}): is it a git checkout?",
                step.label, output.status
            ))
        }
    }

    fn ensure_dir(&mut self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))
    }
}

/// `spidair browser setup`: the real environment, the real runner. Exit code 0 on success.
pub(crate) fn run(options: &Options) -> ExitCode {
    let home = std::env::home_dir().unwrap_or_default();
    let env_get = |key: &str| std::env::var_os(key);
    let exists = |path: &Path| path.exists();
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let env = Env {
        windows: cfg!(windows),
        var: &env_get,
        home: &home,
        path_dirs: &path_dirs,
        exists: &exists,
    };
    match setup(&env, options, &mut RealRunner) {
        Ok(message) => {
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("spidair: browser setup failed: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    //! The plan and the flow run on both layouts on any OS: a fake PATH and a fake runner, no git, no pnpm.

    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;

    /// The clone URL the fixtures set in the environment.
    const FORK_REPO: &str = "https://example.test/browsermcp-fork.git";

    struct Fixture {
        windows: bool,
        env: HashMap<String, String>,
        home: &'static str,
        path_dirs: Vec<PathBuf>,
        existing: RefCell<Vec<PathBuf>>,
    }

    impl Fixture {
        fn new(windows: bool, path_dirs: &[&str], files: &[&str]) -> Self {
            Self {
                windows,
                env: HashMap::from([(REPO_ENV.to_owned(), FORK_REPO.to_owned())]),
                home: if windows { "C:\\Users\\yo" } else { "/home/yo" },
                path_dirs: path_dirs.iter().map(PathBuf::from).collect(),
                existing: RefCell::new(files.iter().map(PathBuf::from).collect()),
            }
        }

        fn with<R>(&self, f: impl FnOnce(&Env<'_>) -> R) -> R {
            let get = |key: &str| self.env.get(key).map(OsString::from);
            let exists = |path: &Path| self.existing.borrow().iter().any(|known| known == path);
            f(&Env {
                windows: self.windows,
                var: &get,
                home: Path::new(self.home),
                path_dirs: &self.path_dirs,
                exists: &exists,
            })
        }

        fn plan(&self, dir_state: DirState) -> Result<Plan, String> {
            self.with(|env| plan(env, &Options::default(), dir_state))
        }
    }

    fn commands(plan: &Plan) -> Vec<String> {
        plan.steps
            .iter()
            .map(|s| {
                let program = s.program.to_string_lossy().replace('\\', "/");
                format!(
                    "{} {}",
                    program.rsplit('/').next().unwrap_or_default(),
                    s.args.join(" ")
                )
            })
            .collect()
    }

    const LIN: &[&str] = &["/usr/bin"];

    /// A path the plan builds for the Linux layout on this host: [`join`] keeps `/` on unix and uses `\` on Windows,
    /// so the expectations are built with it too (`/home/yo/src/...` is `/home/yo\src\...` there).
    fn linux_path(parts: &[&str]) -> PathBuf {
        join(false, Path::new("/home/yo"), parts)
    }

    #[test]
    fn pnpm_on_path_clones_installs_and_builds() {
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/pnpm"]);
        let plan = f.plan(DirState::Missing).unwrap();
        let dir = linux_path(&["src", "dev", "browsermcp-view"]);
        assert_eq!(plan.dir, dir);
        assert_eq!(
            commands(&plan),
            [
                format!("git clone {FORK_REPO} {}", dir.display()),
                format!("git checkout --detach {FORK_COMMIT}"),
                "pnpm install --frozen-lockfile".to_owned(),
                "pnpm build".to_owned(),
            ]
        );
        assert_eq!(plan.tools_dir, None);
        assert!(plan.steps.iter().all(|s| s.path_extra.is_empty()));
        assert_eq!(plan.steps[0].cwd, None);
        assert_eq!(plan.steps[2].cwd, Some(dir));
    }

    #[test]
    fn corepack_installs_the_shim_into_the_tools_dir_and_every_child_gets_it_on_path() {
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/corepack", "/usr/bin/npm"]);
        let plan = f.plan(DirState::Clean).unwrap();
        let tools = linux_path(&[".config", "spidair", "tools"]);
        assert_eq!(
            commands(&plan),
            [
                "git fetch origin".to_owned(),
                format!("git checkout --detach {FORK_COMMIT}"),
                format!("corepack enable --install-directory {} pnpm", tools.display()),
                "pnpm install --frozen-lockfile".to_owned(),
                "pnpm build".to_owned(),
            ]
        );
        assert_eq!(plan.tools_dir, Some(tools.clone()));
        assert_eq!(plan.steps[3].program, tools.join("pnpm"));
        assert!(plan.steps.iter().all(|s| s.path_extra == [tools.clone()]));
    }

    #[test]
    fn npm_is_the_third_choice_and_uses_the_local_bin() {
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/npm"]);
        let plan = f.plan(DirState::Missing).unwrap();
        let tools = linux_path(&[".config", "spidair", "tools"]);
        assert_eq!(
            commands(&plan)[2],
            format!("npm install --prefix {} pnpm@12.9.1", tools.display())
        );
        let bin = tools.join("node_modules").join(".bin");
        assert_eq!(plan.steps[3].program, bin.join("pnpm"));
        assert!(plan.steps.iter().all(|s| s.path_extra == [bin.clone()]));

        // With pnpm installed too, pnpm is used and npm installs nothing.
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/pnpm", "/usr/bin/npm"]);
        let plan = f.plan(DirState::Missing).unwrap();
        assert_eq!(commands(&plan)[2], "pnpm install --frozen-lockfile");
        assert_eq!(plan.steps[2].program, PathBuf::from("/usr/bin/pnpm"));
        assert_eq!(plan.tools_dir, None);
    }

    #[test]
    fn no_node_tool_says_to_install_node_24_without_admin() {
        let f = Fixture::new(false, LIN, &["/usr/bin/git"]);
        let error = f.plan(DirState::Missing).unwrap_err();
        assert!(
            error.contains("Install Node.js 24 (the per-user installer needs no admin rights)"),
            "{error}"
        );
    }

    #[test]
    fn no_git_is_an_error_and_a_dirty_checkout_is_refused() {
        let f = Fixture::new(false, LIN, &["/usr/bin/pnpm"]);
        assert!(f.plan(DirState::Missing).unwrap_err().contains("git was not found"));
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/pnpm"]);
        let error = f.plan(DirState::Dirty).unwrap_err();
        assert!(
            error.contains("uncommitted changes") && error.contains("browsermcp-view"),
            "{error}"
        );
    }

    #[test]
    fn windows_runs_the_explicit_cmd_shims_found_on_path() {
        let f = Fixture::new(
            true,
            &["C:\\Git\\cmd", "C:\\node"],
            &[
                "C:\\Git\\cmd\\git.exe",
                "C:\\node\\corepack.cmd",
                "C:\\node\\pnpm.cmd.bak",
            ],
        );
        let plan = f.plan(DirState::Missing).unwrap();
        assert_eq!(plan.dir, PathBuf::from("C:\\Users\\yo\\src\\dev\\browsermcp-view"));
        assert_eq!(plan.steps[0].program, PathBuf::from("C:\\Git\\cmd\\git.exe"));
        let corepack = &plan.steps[2];
        assert_eq!(corepack.program, PathBuf::from("C:\\node\\corepack.cmd"));
        let tools = "C:\\Users\\yo\\.config\\spidair\\tools";
        assert_eq!(corepack.args, ["enable", "--install-directory", tools, "pnpm"]);
        assert_eq!(plan.steps[3].program, PathBuf::from(format!("{tools}\\pnpm.cmd")));
    }

    #[test]
    fn windows_npm_and_none() {
        let f = Fixture::new(true, &["C:\\node"], &["C:\\node\\git.exe", "C:\\node\\npm.cmd"]);
        let plan = f.plan(DirState::Missing).unwrap();
        assert_eq!(plan.steps[2].program, PathBuf::from("C:\\node\\npm.cmd"));
        assert_eq!(
            plan.steps[3].program,
            PathBuf::from("C:\\Users\\yo\\.config\\spidair\\tools\\node_modules\\.bin\\pnpm.cmd")
        );
        let f = Fixture::new(true, &["C:\\node"], &["C:\\node\\git.exe"]);
        assert!(f.plan(DirState::Missing).unwrap_err().contains("Node.js 24"));
        let f = Fixture::new(true, &["C:\\node"], &[]);
        assert!(f.plan(DirState::Missing).unwrap_err().contains("Git for Windows"));
    }

    #[test]
    fn the_repo_comes_from_the_option_then_the_environment_and_a_missing_one_is_an_error() {
        let mut f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/pnpm"]);
        f.env.remove(REPO_ENV);
        assert_eq!(f.plan(DirState::Missing).unwrap_err(), NO_REPO);
        assert!(
            f.plan(DirState::Clean).is_ok(),
            "an existing checkout needs no clone URL"
        );
        f.env.insert(REPO_ENV.to_owned(), "http://env/repo".to_owned());
        assert_eq!(f.plan(DirState::Missing).unwrap().repo, "http://env/repo");
        let options = Options {
            dir: Some(PathBuf::from("/x/fork")),
            repo: Some("http://opt/repo".to_owned()),
        };
        let plan = f.with(|env| plan(env, &options, DirState::Missing)).unwrap();
        assert_eq!(
            (plan.repo.as_str(), plan.dir.as_path()),
            ("http://opt/repo", Path::new("/x/fork"))
        );
    }

    #[test]
    fn manual_commands_name_the_exact_commands_per_platform() {
        let windows = manual_commands(
            true,
            "http://r/x",
            Path::new("C:\\Users\\yo\\src\\dev\\browsermcp-view"),
        );
        for line in [
            "git clone http://r/x \"$env:USERPROFILE\\src\\dev\\browsermcp-view\"",
            "cd \"$env:USERPROFILE\\src\\dev\\browsermcp-view\"",
            &format!("git checkout {FORK_COMMIT}"),
            "npm install -g pnpm@12.9.1",
            "pnpm install --frozen-lockfile",
            "pnpm build",
        ] {
            assert!(windows.contains(line), "{line} in {windows}");
        }
        let linux = manual_commands(false, "http://r/x", Path::new("/home/yo/src/dev/browsermcp-view"));
        assert!(
            linux.contains("git clone http://r/x '/home/yo/src/dev/browsermcp-view'"),
            "{linux}"
        );
        assert!(linux.contains("pnpm@12.9.1") && linux.contains("pnpm build"), "{linux}");
    }

    /// Records the steps; `status` is what `git status --porcelain` prints; `fail_at` makes that step fail.
    struct Fake {
        status: String,
        fail_at: Option<usize>,
        ran: Vec<String>,
        dirs: Vec<PathBuf>,
        built: Option<RefCell<Vec<PathBuf>>>,
    }

    impl Runner for Fake {
        fn run(&mut self, step: &Step) -> Result<(), String> {
            if self.fail_at == Some(self.ran.len()) {
                return Err(format!("{} failed", step.label));
            }
            self.ran.push(step.label.clone());
            Ok(())
        }
        fn capture(&mut self, _step: &Step) -> Result<String, String> {
            Ok(self.status.clone())
        }
        fn ensure_dir(&mut self, dir: &Path) -> Result<(), String> {
            self.dirs.push(dir.to_path_buf());
            Ok(())
        }
    }

    fn fake(status: &str, fail_at: Option<usize>) -> Fake {
        Fake {
            status: status.to_owned(),
            fail_at,
            ran: Vec::new(),
            dirs: Vec::new(),
            built: None,
        }
    }

    #[test]
    fn setup_runs_every_step_then_verifies_the_build_and_prints_the_next_step() {
        let dir = linux_path(&["src", "dev", "browsermcp-view"]);
        let (extension, daemon) = built_paths(false, &dir);
        let (extension, daemon) = (extension.display().to_string(), daemon.display().to_string());
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/npm", &extension, &daemon]);
        let mut runner = fake("", None);
        let message = f.with(|env| setup(env, &Options::default(), &mut runner)).unwrap();
        assert_eq!(runner.ran.len(), 5, "{:?}", runner.ran);
        assert_eq!(runner.dirs, [linux_path(&[".config", "spidair", "tools"])]);
        assert_eq!(message, format!("Built at {}. {NEXT}", dir.display()));
        let _ = &runner.built;
    }

    #[test]
    fn setup_fails_with_the_manual_commands_when_a_step_fails_or_the_build_is_missing() {
        let dir = linux_path(&["src", "dev", "browsermcp-view"]);
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/pnpm"]);
        let error = f
            .with(|env| setup(env, &Options::default(), &mut fake("", Some(1))))
            .unwrap_err();
        assert!(error.contains("check out the pinned commit failed"), "{error}");
        assert!(
            error.contains(&format!("git checkout {FORK_COMMIT}")) && error.contains("pnpm build"),
            "{error}"
        );
        let error = f
            .with(|env| setup(env, &Options::default(), &mut fake("", None)))
            .unwrap_err();
        assert!(error.contains("daemon.js") || error.contains("chrome-mv3"), "{error}");
        assert!(
            error.contains(&format!("git clone {FORK_REPO} '{}'", dir.display())),
            "{error}"
        );
        // The extension alone is not a finished build: the daemon is checked too.
        let extension = built_paths(false, &dir).0.display().to_string();
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/pnpm", &extension]);
        let error = f
            .with(|env| setup(env, &Options::default(), &mut fake("", None)))
            .unwrap_err();
        assert!(error.contains("daemon.js is missing"), "{error}");
    }

    #[test]
    fn setup_refuses_a_dirty_existing_checkout_and_runs_nothing() {
        let dir = "/home/yo/src/dev/browsermcp-view";
        let f = Fixture::new(false, LIN, &["/usr/bin/git", "/usr/bin/pnpm", dir]);
        let mut runner = fake(" M package.json\n", None);
        let error = f.with(|env| setup(env, &Options::default(), &mut runner)).unwrap_err();
        assert!(error.contains("uncommitted changes"), "{error}");
        assert_eq!(runner.ran.len(), 0);
        // A clean one is fetched, not cloned.
        let mut runner = fake("", None);
        let _ = f.with(|env| setup(env, &Options::default(), &mut runner));
        assert_eq!(runner.ran[0], "fetch the fork");
    }

    #[test]
    fn setup_without_git_names_the_manual_commands() {
        let f = Fixture::new(true, &[], &[]);
        let error = f
            .with(|env| setup(env, &Options::default(), &mut fake("", None)))
            .unwrap_err();
        assert!(
            error.contains("git was not found") && error.contains("git clone"),
            "{error}"
        );
        assert!(error.contains("$env:USERPROFILE"), "{error}");
    }
}
