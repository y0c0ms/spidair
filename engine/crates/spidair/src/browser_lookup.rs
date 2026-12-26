//! Finds the pieces the browser view starts when the `SPIDAIR_*` variables do not name them: Chromium, Node, and the
//! `BrowserMCP` fork (its unpacked extension and its daemon entry).
//!
//! The lookup is pure. The environment, the home directory, the PATH directories and the existence check are passed in
//! ([`Lookup`]), and so is the platform (`windows`, not `cfg!`), so the tests run the Windows layout and the Linux layout
//! on any OS with a fake filesystem. [`crate::browser_host::HostConfig::from_env`] passes the real ones.
//!
//! Order, per piece:
//! - Node: `SPIDAIR_NODE`; else `~/.local/node24/bin/node` (`node.exe` on Windows) when it exists; else `node` found on PATH.
//! - Chromium: `SPIDAIR_CHROMIUM`; else on Windows the Chrome, Edge and Chromium installs under Program Files,
//!   Program Files (x86) and LOCALAPPDATA; else on Linux `/usr/bin/chromium-browser`, then `chromium`,
//!   `chromium-browser` and `google-chrome` on PATH.
//! - The fork: `SPIDAIR_BROWSER_EXTENSION` and `SPIDAIR_BROWSERMCP_ENTRY`; else inside `~/src/dev/browsermcp-view`.
//!
//! Anything still missing is a [`Found::problems`] entry, and the browser view refuses to open with that text.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::browser_setup;

/// The fork checkout, under the home directory.
const FORK_DIR: &[&str] = &["src", "dev", "browsermcp-view"];
/// The unpacked extension the fork builds, inside the checkout.
const EXTENSION_OUT: &[&str] = &["apps", "extension", ".output", "chrome-mv3"];
/// The daemon entry inside the checkout: `node dist/daemon.js` runs the daemon standalone.
const DAEMON_ENTRY: &[&str] = &["packages", "mcp", "dist", "daemon.js"];
/// The directory of the Node 24 install under the home directory (its binary is `node`, or `node.exe` on Windows).
const HOME_NODE_DIR: &[&str] = &[".local", "node24", "bin"];
/// The Linux Chromium tried first, as before.
const LINUX_CHROMIUM: &str = "/usr/bin/chromium-browser";
/// Linux Chromium names tried on PATH after [`LINUX_CHROMIUM`].
const LINUX_PATH_CHROMIUM: &[&str] = &["chromium", "chromium-browser", "google-chrome"];
/// Windows install paths, relative to each base directory of [`WINDOWS_BASES`].
const WINDOWS_CHROMIUM: &[&[&str]] = &[
    &["Google", "Chrome", "Application", "chrome.exe"],
    &["Microsoft", "Edge", "Application", "msedge.exe"],
    &["Chromium", "Application", "chrome.exe"],
];
/// The environment variables that hold the Windows base directories of [`WINDOWS_CHROMIUM`].
const WINDOWS_BASES: &[&str] = &["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"];
/// The executable extensions spidair can spawn without a shell (no `.cmd` or `.bat`), in preference order.
const SPAWNABLE_EXTENSIONS: &[&str] = &[".EXE", ".COM"];

/// The fork checkout directory under `home`.
pub(crate) fn fork_dir(windows: bool, home: &Path) -> PathBuf {
    join(windows, home, FORK_DIR)
}

/// The built extension directory and daemon entry inside the checkout `fork`.
pub(crate) fn built_paths(windows: bool, fork: &Path) -> (PathBuf, PathBuf) {
    (join(windows, fork, EXTENSION_OUT), join(windows, fork, DAEMON_ENTRY))
}

/// Where the lookup looks. The real call passes `std::env`, the home directory, the PATH split, and `Path::exists`.
pub(crate) struct Lookup<'a> {
    /// Windows layout (`node.exe`, install paths, backslashes) when true.
    pub(crate) windows: bool,
    /// The environment variable with this name, if set.
    pub(crate) env: &'a dyn Fn(&str) -> Option<OsString>,
    pub(crate) home: &'a Path,
    /// The PATH directories, in order.
    pub(crate) path_dirs: &'a [PathBuf],
    /// Whether the path exists (file or directory).
    pub(crate) exists: &'a dyn Fn(&Path) -> bool,
}

/// What the lookup found. Each path is the best value; `problems` says what is missing (empty when all is found).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) chromium: PathBuf,
    pub(crate) node: PathBuf,
    pub(crate) extension: PathBuf,
    pub(crate) daemon_entry: PathBuf,
    /// One sentence per missing piece, each naming what to set or do.
    pub(crate) problems: Vec<String>,
}

/// Runs the lookup described in the module docs.
pub(crate) fn lookup(lookup: &Lookup<'_>) -> Found {
    let (chromium, chromium_missing) = chromium(lookup);
    let (node, node_missing) = node(lookup);
    let fork = fork_dir(lookup.windows, lookup.home);
    let extension =
        env_path(lookup, "SPIDAIR_BROWSER_EXTENSION").unwrap_or_else(|| join(lookup.windows, &fork, EXTENSION_OUT));
    let daemon_entry =
        env_path(lookup, "SPIDAIR_BROWSERMCP_ENTRY").unwrap_or_else(|| join(lookup.windows, &fork, DAEMON_ENTRY));

    let mut problems: Vec<String> = Vec::new();
    if let Some(message) = chromium_missing {
        problems.push(message);
    }
    if let Some(message) = node_missing {
        problems.push(message);
    }
    if !(lookup.exists)(&extension) || !(lookup.exists)(&daemon_entry) {
        let repo = browser_setup::repo_url(lookup.env, None);
        problems.push(format!(
            "The BrowserMCP fork is not built (expected at {}). Run: spidair browser setup\nOr by hand:\n{}\n\
             Or set SPIDAIR_BROWSER_EXTENSION and SPIDAIR_BROWSERMCP_ENTRY to a built extension ({}) and daemon ({}).",
            fork.display(),
            browser_setup::manual_commands(lookup.windows, &repo, &fork),
            extension.display(),
            daemon_entry.display()
        ));
    }
    Found {
        chromium,
        node,
        extension,
        daemon_entry,
        problems,
    }
}

/// The Chromium binary, and the problem text when none is found and `SPIDAIR_CHROMIUM` is not set.
fn chromium(lookup: &Lookup<'_>) -> (PathBuf, Option<String>) {
    if let Some(path) = env_path(lookup, "SPIDAIR_CHROMIUM") {
        return (path, None);
    }
    let found = if lookup.windows {
        windows_chromium(lookup)
    } else {
        std::iter::once(PathBuf::from(LINUX_CHROMIUM))
            .chain(
                LINUX_PATH_CHROMIUM
                    .iter()
                    .filter_map(|name| find_on_path(lookup, &[(*name).to_owned()])),
            )
            .find(|path| (lookup.exists)(path))
    };
    match found {
        Some(path) => (path, None),
        None => (
            PathBuf::from(if lookup.windows { "chrome.exe" } else { LINUX_CHROMIUM }),
            Some(
                "Chromium was not found in the usual install places. Install Chrome, Edge or Chromium, or set \
                 SPIDAIR_CHROMIUM to its binary."
                    .to_owned(),
            ),
        ),
    }
}

/// The first Windows Chromium install that exists, in the order of [`WINDOWS_CHROMIUM`] within each base directory.
fn windows_chromium(lookup: &Lookup<'_>) -> Option<PathBuf> {
    let bases: Vec<PathBuf> = WINDOWS_BASES.iter().filter_map(|key| env_path(lookup, key)).collect();
    WINDOWS_CHROMIUM
        .iter()
        .flat_map(|rel| bases.iter().map(move |base| join(true, base, rel)))
        .find(|path| (lookup.exists)(path))
}

/// The Node binary, and the problem text when none is found and `SPIDAIR_NODE` is not set.
fn node(lookup: &Lookup<'_>) -> (PathBuf, Option<String>) {
    if let Some(path) = env_path(lookup, "SPIDAIR_NODE") {
        return (path, None);
    }
    let names = executable_names(lookup, "node");
    for name in &names {
        let mut parts = HOME_NODE_DIR.to_vec();
        parts.push(name.as_str());
        let path = join(lookup.windows, lookup.home, &parts);
        if (lookup.exists)(&path) {
            return (path, None);
        }
    }
    if let Some(path) = find_on_path(lookup, &names) {
        return (path, None);
    }
    let fallback = PathBuf::from(&names[0]);
    (
        fallback,
        Some(format!(
            "Node.js was not found: no {} under {} and no node on PATH. Install Node 24, or set SPIDAIR_NODE to the \
             node binary.",
            names[0],
            lookup.home.display()
        )),
    )
}

/// `name` as the executables spidair can spawn carry it: the bare name off Windows; on Windows `name` plus each
/// `PATHEXT` extension that is spawnable (`.EXE`, `.COM`), `.EXE` when `PATHEXT` names none.
fn executable_names(lookup: &Lookup<'_>, name: &str) -> Vec<String> {
    if !lookup.windows {
        return vec![name.to_owned()];
    }
    let listed: Vec<String> = (lookup.env)("PATHEXT")
        .map(|value| value.to_string_lossy().to_ascii_uppercase())
        .unwrap_or_default()
        .split(';')
        .map(|ext| ext.trim().to_owned())
        .collect();
    // `.EXE` before `.COM` whatever the PATHEXT order: `.EXE` is what Node ships.
    let mut extensions: Vec<&str> = SPAWNABLE_EXTENSIONS
        .iter()
        .copied()
        .filter(|ext| listed.iter().any(|listed| listed == ext))
        .collect();
    if extensions.is_empty() {
        extensions.push(".EXE");
    }
    extensions
        .into_iter()
        .map(|ext| format!("{name}{}", ext.to_ascii_lowercase()))
        .collect()
}

/// The first existing `names` file in the PATH directories, in order (names are tried in order within a directory).
fn find_on_path(lookup: &Lookup<'_>, names: &[String]) -> Option<PathBuf> {
    lookup
        .path_dirs
        .iter()
        .flat_map(|dir| {
            names
                .iter()
                .map(move |name| join(lookup.windows, dir, &[name.as_str()]))
        })
        .find(|path| (lookup.exists)(path))
}

/// The value of an environment variable, when it is set and not empty.
fn env_path(lookup: &Lookup<'_>, key: &str) -> Option<PathBuf> {
    (lookup.env)(key).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// `base` with `parts` appended, with `\` separators on Windows (so the layout is right on any host).
pub(crate) fn join(windows: bool, base: &Path, parts: &[&str]) -> PathBuf {
    if windows {
        let mut text = base.to_string_lossy().into_owned();
        for part in parts {
            text.push('\\');
            text.push_str(part);
        }
        PathBuf::from(text)
    } else {
        parts.iter().fold(base.to_path_buf(), |path, part| path.join(part))
    }
}

#[cfg(test)]
mod tests {
    //! Both layouts run on every OS: the platform is a parameter, and the filesystem is a set of path strings.

    use std::collections::HashMap;

    use super::*;

    /// Runs the lookup over a fake environment and a fake filesystem (`existing`: the paths that exist, as text).
    fn run(windows: bool, env: &[(&str, &str)], home: &str, path_dirs: &[&str], existing: &[String]) -> Found {
        let env: HashMap<String, String> = env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        let env_get = move |key: &str| env.get(key).map(OsString::from);
        // Path equality compares components, so `/` and `\` agree on Windows whatever the join produced.
        let existing: Vec<PathBuf> = existing.iter().map(PathBuf::from).collect();
        let exists = move |path: &Path| existing.iter().any(|known| known == path);
        let path_dirs: Vec<PathBuf> = path_dirs.iter().map(PathBuf::from).collect();
        lookup(&Lookup {
            windows,
            env: &env_get,
            home: Path::new(home),
            path_dirs: &path_dirs,
            exists: &exists,
        })
    }

    fn strings(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| (*p).to_owned()).collect()
    }

    const WIN_HOME: &str = "C:\\Users\\y0c0ms";
    const WIN_EXT: &str = "C:\\Users\\y0c0ms\\src\\dev\\browsermcp-view\\apps\\extension\\.output\\chrome-mv3";
    const WIN_ENTRY: &str = "C:\\Users\\y0c0ms\\src\\dev\\browsermcp-view\\packages\\mcp\\dist\\daemon.js";
    const WIN_HOME_NODE: &str = "C:\\Users\\y0c0ms\\.local\\node24\\bin\\node.exe";
    const WIN_EDGE: &str = "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe";
    const WIN_CHROME: &str = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";

    const LIN_HOME: &str = "/home/user";
    const LIN_EXT: &str = "/home/user/src/dev/browsermcp-view/apps/extension/.output/chrome-mv3";
    const LIN_ENTRY: &str = "/home/user/src/dev/browsermcp-view/packages/mcp/dist/daemon.js";
    const LIN_HOME_NODE: &str = "/home/user/.local/node24/bin/node";

    /// The fork built under the home directory (the same layout on both OSes, as the caller spells it).
    fn built_fork(windows: bool) -> Vec<String> {
        if windows {
            strings(&[WIN_EXT, WIN_ENTRY])
        } else {
            strings(&[LIN_EXT, LIN_ENTRY])
        }
    }

    #[test]
    fn windows_layout_finds_the_home_node_the_edge_install_and_the_fork() {
        let mut existing = built_fork(true);
        existing.extend(strings(&[WIN_HOME_NODE, WIN_EDGE]));
        let env = [
            ("ProgramFiles", "C:\\Program Files"),
            ("PATHEXT", ".COM;.EXE;.BAT;.CMD"),
        ];
        let found = run(true, &env, WIN_HOME, &[], &existing);
        assert_eq!(found.chromium, PathBuf::from(WIN_EDGE));
        assert_eq!(found.node, PathBuf::from(WIN_HOME_NODE));
        assert_eq!(found.extension, PathBuf::from(WIN_EXT));
        assert_eq!(found.daemon_entry, PathBuf::from(WIN_ENTRY));
        assert_eq!(found.problems, Vec::<String>::new());
    }

    #[test]
    fn windows_chromium_prefers_chrome_and_checks_every_base_directory() {
        let mut existing = built_fork(true);
        existing.extend(strings(&[WIN_HOME_NODE, WIN_EDGE, WIN_CHROME]));
        let env = [("ProgramFiles", "C:\\Program Files")];
        assert_eq!(
            run(true, &env, WIN_HOME, &[], &existing).chromium,
            PathBuf::from(WIN_CHROME)
        );

        // Program Files (x86) and LOCALAPPDATA are searched too.
        let local = "C:\\Users\\y0c0ms\\AppData\\Local\\Chromium\\Application\\chrome.exe";
        let mut existing = built_fork(true);
        existing.extend(strings(&[WIN_HOME_NODE, local]));
        let env = [
            ("ProgramFiles", "C:\\Program Files"),
            ("ProgramFiles(x86)", "C:\\Program Files (x86)"),
            ("LOCALAPPDATA", "C:\\Users\\y0c0ms\\AppData\\Local"),
        ];
        assert_eq!(run(true, &env, WIN_HOME, &[], &existing).chromium, PathBuf::from(local));

        // With Edge only under Program Files (x86), that base is the one that finds it.
        let x86 = "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe";
        let mut existing = built_fork(true);
        existing.extend(strings(&[WIN_HOME_NODE, x86]));
        assert_eq!(run(true, &env, WIN_HOME, &[], &existing).chromium, PathBuf::from(x86));
    }

    #[test]
    fn windows_node_on_path_is_found_with_pathext_and_never_a_cmd_shim() {
        let mut existing = built_fork(true);
        existing.extend(strings(&[WIN_CHROME, "C:\\nodejs\\node.cmd", "C:\\tools\\node.exe"]));
        let env = [
            ("ProgramFiles", "C:\\Program Files"),
            ("PATHEXT", ".COM;.EXE;.BAT;.CMD"),
        ];
        let found = run(true, &env, WIN_HOME, &["C:\\nodejs", "C:\\tools"], &existing);
        assert_eq!(found.node, PathBuf::from("C:\\tools\\node.exe"));
        assert_eq!(found.problems, Vec::<String>::new());
    }

    /// Windows runs `node` as the extensions of PATHEXT say: a file with one that is not listed is not the program.
    #[test]
    fn windows_node_has_an_extension_that_pathext_lists() {
        let dirs = ["C:\\first", "C:\\second"];
        let existing = strings(&["C:\\first\\node.com", "C:\\second\\node.exe"]);
        let node = |pathext| run(true, &[("PATHEXT", pathext)], WIN_HOME, &dirs, &existing).node;
        assert_eq!(node(".EXE;.CMD"), PathBuf::from("C:\\second\\node.exe"));
        assert_eq!(node(".COM;.CMD"), PathBuf::from("C:\\first\\node.com"));
        assert_eq!(
            node(".COM;.EXE"),
            PathBuf::from("C:\\first\\node.com"),
            "both are listed"
        );
    }

    #[test]
    fn linux_layout_keeps_the_old_paths_exactly_when_they_exist() {
        let mut existing = built_fork(false);
        existing.extend(strings(&["/usr/bin/chromium-browser", LIN_HOME_NODE]));
        let found = run(false, &[], LIN_HOME, &[], &existing);
        // The values the code used before this lookup existed.
        assert_eq!(found.chromium, PathBuf::from("/usr/bin/chromium-browser"));
        assert_eq!(found.node, PathBuf::from(LIN_HOME_NODE));
        assert_eq!(found.extension, PathBuf::from(LIN_EXT));
        assert_eq!(found.daemon_entry, PathBuf::from(LIN_ENTRY));
        assert_eq!(found.problems, Vec::<String>::new());
    }

    #[test]
    fn linux_chromium_on_path_comes_after_the_usual_binary() {
        let mut existing = built_fork(false);
        existing.extend(strings(&[
            LIN_HOME_NODE,
            "/opt/bin/google-chrome",
            "/snap/bin/chromium",
        ]));
        let found = run(false, &[], LIN_HOME, &["/opt/bin", "/snap/bin"], &existing);
        assert_eq!(
            found.chromium,
            PathBuf::from("/snap/bin/chromium"),
            "chromium is tried before google-chrome"
        );
        existing.push("/usr/bin/chromium-browser".to_owned());
        let found = run(false, &[], LIN_HOME, &["/opt/bin", "/snap/bin"], &existing);
        assert_eq!(found.chromium, PathBuf::from("/usr/bin/chromium-browser"));
    }

    #[test]
    fn node_falls_back_to_the_path_when_the_home_copy_is_missing() {
        let mut existing = built_fork(false);
        existing.extend(strings(&["/usr/local/bin/node", "/usr/bin/chromium-browser"]));
        let found = run(false, &[], LIN_HOME, &["/bin", "/usr/local/bin"], &existing);
        assert_eq!(found.node, PathBuf::from("/usr/local/bin/node"));
        assert_eq!(found.problems, Vec::<String>::new());
    }

    #[test]
    fn env_overrides_win_over_every_default() {
        // Nothing exists on the fake disk except what the overrides name.
        let existing = strings(&["/opt/chrome", "/opt/node", "/opt/ext", "/opt/daemon.js"]);
        let env = [
            ("SPIDAIR_CHROMIUM", "/opt/chrome"),
            ("SPIDAIR_NODE", "/opt/node"),
            ("SPIDAIR_BROWSER_EXTENSION", "/opt/ext"),
            ("SPIDAIR_BROWSERMCP_ENTRY", "/opt/daemon.js"),
        ];
        let found = run(false, &env, LIN_HOME, &[], &existing);
        assert_eq!(found.chromium, PathBuf::from("/opt/chrome"));
        assert_eq!(found.node, PathBuf::from("/opt/node"));
        assert_eq!(found.extension, PathBuf::from("/opt/ext"));
        assert_eq!(found.daemon_entry, PathBuf::from("/opt/daemon.js"));
        assert_eq!(found.problems, Vec::<String>::new());

        // A set override is used even when it does not exist: the host then says which path is missing.
        let env = [("SPIDAIR_CHROMIUM", "/nowhere/chrome")];
        let found = run(true, &env, WIN_HOME, &[], &[]);
        assert_eq!(found.chromium, PathBuf::from("/nowhere/chrome"));
        assert!(found.problems.iter().all(|p| !p.contains("Chromium was not found")));
    }

    #[test]
    fn an_empty_override_counts_as_unset() {
        let existing = built_fork(false);
        let env = [("SPIDAIR_CHROMIUM", ""), ("SPIDAIR_BROWSER_EXTENSION", "")];
        let found = run(false, &env, LIN_HOME, &[], &existing);
        assert_eq!(found.extension, PathBuf::from(LIN_EXT));
    }

    #[test]
    fn missing_everything_names_the_variables_the_build_and_the_repo() {
        for windows in [false, true] {
            let (home, path) = if windows {
                (WIN_HOME, &[][..])
            } else {
                (LIN_HOME, &[][..])
            };
            let found = run(windows, &[], home, path, &[]);
            assert_eq!(
                found.problems.len(),
                3,
                "chromium, node and the fork: {:?}",
                found.problems
            );
            let text = found.problems.join(" ");
            for name in [
                "SPIDAIR_CHROMIUM",
                "SPIDAIR_NODE",
                "SPIDAIR_BROWSER_EXTENSION",
                "SPIDAIR_BROWSERMCP_ENTRY",
            ] {
                assert!(text.contains(name), "{name} in: {text}");
            }
            assert!(text.contains("Run: spidair browser setup"), "{text}");
            assert!(text.contains("Or by hand:"), "{text}");
            assert!(
                text.contains("pnpm install --frozen-lockfile") && text.contains("pnpm build"),
                "{text}"
            );
            assert!(
                text.contains(&format!("git checkout {}", browser_setup::FORK_COMMIT)),
                "{text}"
            );
            assert!(text.contains("git clone <clone URL>"), "{text}");
            assert!(
                text.contains(if windows { "$env:USERPROFILE" } else { "git clone" }),
                "{text}"
            );
        }
    }

    #[test]
    fn the_repo_env_override_shows_in_the_fork_message() {
        let found = run(
            false,
            &[("SPIDAIR_BROWSERMCP_REPO", "http://mirror/fork")],
            LIN_HOME,
            &[],
            &[],
        );
        assert!(
            found.problems.join(" ").contains("git clone http://mirror/fork"),
            "{:?}",
            found.problems
        );
    }

    #[test]
    fn a_fork_without_its_built_daemon_is_a_problem_even_with_chromium_and_node() {
        let existing = strings(&[LIN_HOME_NODE, "/usr/bin/chromium-browser", LIN_EXT]);
        let found = run(false, &[], LIN_HOME, &[], &existing);
        assert_eq!(found.problems.len(), 1);
        assert!(
            found.problems[0].contains("spidair browser setup"),
            "{:?}",
            found.problems
        );
    }
}
