//! Finding a Chrome or Chromium binary (the only platform-specific part of the Gemini pool).
//!
//! The lookup is pure: the platform, the environment and the file system are the only inputs ([`find_in`]), so the
//! tests run the Windows and macOS layouts on any OS against a temp directory tree. [`find_browser`] passes the real
//! ones.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Once;

/// The platform whose browser layout is searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Linux
        }
    }

    /// The places [`find_in`] looks, for the log line when none is found.
    fn searched(self) -> &'static str {
        match self {
            Self::Linux => {
                "~/.cache/puppeteer (chrome-headless-shell, chrome), PATH (chromium, chromium-browser, google-chrome, google-chrome-stable)"
            }
            Self::MacOs => {
                "/Applications and ~/Applications (Google Chrome, Chromium, Microsoft Edge), ~/.cache/puppeteer (chrome, chrome-headless-shell)"
            }
            Self::Windows => {
                "%LOCALAPPDATA%, %ProgramFiles%, %ProgramFiles(x86)% (Google\\Chrome\\Application\\chrome.exe, Microsoft\\Edge\\Application\\msedge.exe), PATH (chromium.exe, chrome.exe), %LOCALAPPDATA%\\ms-playwright\\chromium-*, ~/.cache/puppeteer (chrome, chrome-headless-shell)"
            }
        }
    }
}

/// Browser names looked up on `PATH` on Linux, in order.
const LINUX_PATH_NAMES: [&str; 4] = ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"];
/// Browser names looked up on `PATH` on Windows, in order (only `.exe` is spawned; `PATHEXT` is not consulted).
const WINDOWS_PATH_NAMES: [&str; 2] = ["chromium.exe", "chrome.exe"];

/// Puppeteer installs: (dir under `~/.cache/puppeteer`, binary inside a version dir).
const LINUX_HEADLESS_SHELL: (&str, &str) = (
    "chrome-headless-shell",
    "chrome-headless-shell-linux64/chrome-headless-shell",
);
const LINUX_CHROME: (&str, &str) = ("chrome", "chrome-linux64/chrome");
const WINDOWS_CHROME: (&str, &str) = ("chrome", "chrome-win64/chrome.exe");
const WINDOWS_HEADLESS_SHELL: (&str, &str) = (
    "chrome-headless-shell",
    "chrome-headless-shell-win64/chrome-headless-shell.exe",
);
const MAC_CHROME: [(&str, &str); 2] = [
    (
        "chrome",
        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    ),
    (
        "chrome",
        "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    ),
];
const MAC_HEADLESS_SHELL: [(&str, &str); 2] = [
    (
        "chrome-headless-shell",
        "chrome-headless-shell-mac-arm64/chrome-headless-shell",
    ),
    (
        "chrome-headless-shell",
        "chrome-headless-shell-mac-x64/chrome-headless-shell",
    ),
];

/// Windows base directories holding `Google\Chrome`, `Microsoft\Edge` and `ms-playwright`, in search order.
const WINDOWS_BASES: [&str; 3] = ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"];
const WINDOWS_CHROME_PATH: &[&str] = &["Google", "Chrome", "Application", "chrome.exe"];
const WINDOWS_EDGE_PATH: &[&str] = &["Microsoft", "Edge", "Application", "msedge.exe"];
/// Playwright Chromium: `ms-playwright/chromium-<build>/<dir>/chrome.exe`.
const PLAYWRIGHT_DIR: &str = "ms-playwright";
const PLAYWRIGHT_PREFIX: &str = "chromium-";
const PLAYWRIGHT_EXES: [&str; 2] = ["chrome-win/chrome.exe", "chrome-win64/chrome.exe"];

/// macOS app bundles, relative to `/Applications` and `~/Applications`, in search order.
const MAC_APPS: [&[&str]; 3] = [
    &["Google Chrome.app", "Contents", "MacOS", "Google Chrome"],
    &["Chromium.app", "Contents", "MacOS", "Chromium"],
    &["Microsoft Edge.app", "Contents", "MacOS", "Microsoft Edge"],
];

/// The browser to drive (see [`lookup`]). Logs one line when nothing is found.
pub(crate) fn find_browser(configured: Option<&Path>) -> Option<PathBuf> {
    let platform = Platform::current();
    let found = lookup(configured);
    if found.is_none() {
        static NOTED: Once = Once::new();
        NOTED.call_once(|| {
            spidair_types::log_line(&format!(
                "gemini_answer: no Chrome or Chromium found; looked in {}. Set SPIDAIR_BROWSER to the browser's executable.",
                platform.searched()
            ));
        });
    }
    found
}

/// The browser [`find_browser`] would drive, without the log line when there is none (for `ext doctor`).
pub(crate) fn lookup(configured: Option<&Path>) -> Option<PathBuf> {
    find_in(
        Platform::current(),
        configured,
        &|name| std::env::var_os(name),
        Path::new("/Applications"),
    )
}

/// A browser name the settings may hold (`edge`, `chrome` or `firefox`) instead of a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Preferred {
    Edge,
    Chrome,
    /// The pool needs a Chromium browser, so `firefox` means auto-detect.
    Firefox,
}

fn preferred(configured: &Path) -> Option<Preferred> {
    let name = configured.to_str()?.to_ascii_lowercase();
    if configured.components().count() != 1 {
        return None;
    }
    match name.as_str() {
        "edge" => Some(Preferred::Edge),
        "chrome" => Some(Preferred::Chrome),
        "firefox" => Some(Preferred::Firefox),
        _ => None,
    }
}

/// True when `configured` names a browser rather than a file path.
fn is_name(configured: &Path) -> bool {
    preferred(configured).is_some()
}

/// The message for the tool when no browser is found; a configured path that is not there is named.
pub(crate) fn missing_reason(configured: Option<&Path>) -> String {
    if let Some(p) = configured
        && !is_name(p)
    {
        return format!(
            "configured browser {} not found (set `browser` in spidair-local.json or SPIDAIR_BROWSER)",
            p.display()
        );
    }
    "no Chrome or Chromium found (set `browser` in spidair-local.json or SPIDAIR_BROWSER)".to_owned()
}

/// The lookup on `platform`: `configured`; then the platform's order. `env` gives the environment variables (`HOME` or
/// `USERPROFILE` for the home directory, `PATH`, and the Windows base directories); `system_apps` is macOS's
/// `/Applications`.
fn find_in(
    platform: Platform,
    configured: Option<&Path>,
    env: &dyn Fn(&str) -> Option<OsString>,
    system_apps: &Path,
) -> Option<PathBuf> {
    let path_dirs: Vec<PathBuf> = env("PATH").map(|p| spidair_types::path_dirs_of(&p)).unwrap_or_default();
    let preference = match configured {
        Some(p) => match preferred(p) {
            Some(preference) => Some(preference),
            None if p.is_file() => return Some(p.to_path_buf()),
            None => return program_on_path(platform, p, &path_dirs),
        },
        None => None,
    };
    let home = env("HOME").or_else(|| env("USERPROFILE")).map(PathBuf::from);
    let puppeteer = |installs: &[(&str, &str)]| {
        let cache = home.as_ref()?.join(".cache/puppeteer");
        installs
            .iter()
            .find_map(|(product, exe)| newest(&cache.join(product), "", &[exe]))
    };
    let find = |only: Option<&str>| match platform {
        Platform::Linux => puppeteer(&[LINUX_HEADLESS_SHELL])
            .or_else(|| on_path(&path_dirs, &LINUX_PATH_NAMES))
            .or_else(|| puppeteer(&[LINUX_CHROME])),
        Platform::Windows => {
            let bases: Vec<PathBuf> = WINDOWS_BASES.iter().filter_map(|v| env(v)).map(PathBuf::from).collect();
            let install = |relative: &[&str]| bases.iter().map(|b| join_all(b, relative)).find(|p| p.is_file());
            let chromium = || {
                on_path(&path_dirs, &WINDOWS_PATH_NAMES)
                    .or_else(|| {
                        let root = join_all(&PathBuf::from(env("LOCALAPPDATA")?), &[PLAYWRIGHT_DIR]);
                        newest(&root, PLAYWRIGHT_PREFIX, &PLAYWRIGHT_EXES)
                    })
                    .or_else(|| puppeteer(&[WINDOWS_CHROME, WINDOWS_HEADLESS_SHELL]))
            };
            match only {
                Some("edge") => install(WINDOWS_EDGE_PATH),
                Some("chrome") => install(WINDOWS_CHROME_PATH).or_else(chromium),
                _ => install(WINDOWS_CHROME_PATH)
                    .or_else(|| install(WINDOWS_EDGE_PATH))
                    .or_else(chromium),
            }
        }
        Platform::MacOs => {
            let roots = std::iter::once(system_apps.to_path_buf()).chain(home.as_ref().map(|h| h.join("Applications")));
            let apps: Vec<&[&str]> = match only {
                Some("edge") => vec![MAC_APPS[2]],
                Some("chrome") => vec![MAC_APPS[0], MAC_APPS[1]],
                _ => MAC_APPS.to_vec(),
            };
            roots
                .flat_map(|root| apps.iter().map(move |app| join_all(&root, app)))
                .find(|p| p.is_file())
                .or_else(|| puppeteer(&MAC_CHROME))
                .or_else(|| puppeteer(&MAC_HEADLESS_SHELL))
        }
    };
    match preference {
        Some(Preferred::Edge) => find(Some("edge")).or_else(|| find(None)),
        Some(Preferred::Chrome) => find(Some("chrome")).or_else(|| find(None)),
        Some(Preferred::Firefox) | None => find(None),
    }
}

/// The first of `names` (in order) found in the first of `dirs` that holds it.
fn on_path(dirs: &[PathBuf], names: &[&str]) -> Option<PathBuf> {
    names
        .iter()
        .find_map(|name| dirs.iter().map(|d| d.join(name)).find(|p| p.is_file()))
}

/// A configured bare program name (`chromium`, `google-chrome-stable`) as found on `PATH`.
fn program_on_path(platform: Platform, name: &Path, dirs: &[PathBuf]) -> Option<PathBuf> {
    if name.components().count() != 1 {
        return None;
    }
    let name = name.to_str()?;
    let exe = format!("{name}.exe");
    match platform {
        Platform::Windows => on_path(dirs, &[name, &exe]),
        Platform::Linux | Platform::MacOs => on_path(dirs, &[name]),
    }
}

/// `base` joined with each of `parts`.
fn join_all(base: &Path, parts: &[&str]) -> PathBuf {
    parts.iter().fold(base.to_path_buf(), |path, part| path.join(part))
}

/// The executable with the highest version among the subdirectories of `root` whose names start with `prefix`, each
/// tried as `<dir>/<exe>` for every `exe` in `exes`.
fn newest(root: &Path, prefix: &str, exes: &[&str]) -> Option<PathBuf> {
    std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let dir = entry.path();
            let name = entry.file_name().to_str()?.to_owned();
            name.starts_with(prefix).then_some((name, dir))
        })
        .flat_map(|(name, dir)| {
            let version = version_key(&name);
            exes.iter()
                .map(move |exe| (version.clone(), dir.join(exe)))
                .collect::<Vec<_>>()
        })
        .filter(|(_, exe)| exe.is_file())
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, exe)| exe)
}

/// `linux-156.0.8078.47` -> `[156, 0, 8078, 47]`; `chromium-1187` -> `[1187]`.
fn version_key(dir_name: &str) -> Vec<u64> {
    let version = dir_name.rsplit('-').next().unwrap_or_default();
    version.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    /// An environment lookup, as [`find_in`] takes it.
    type Env = Box<dyn Fn(&str) -> Option<OsString>>;

    /// An environment with the given variables set; every other variable is unset.
    fn env_of(pairs: &[(&str, OsString)]) -> Env {
        let map: HashMap<String, OsString> = pairs.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
        Box::new(move |name| map.get(name).cloned())
    }

    fn os(path: &Path) -> OsString {
        path.as_os_str().to_owned()
    }

    /// The lookup with no system `/Applications` (a directory that does not exist in the test).
    fn find(platform: Platform, env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
        find_in(platform, None, env, Path::new("/nonexistent-applications"))
    }

    #[test]
    fn configured_file_wins_on_every_platform_and_a_missing_one_is_not_used() {
        let none = env_of(&[]);
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("my-browser");
        touch(&exe);
        for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
            let got = find_in(platform, Some(&exe), &none, Path::new("/nonexistent"));
            assert_eq!(got, Some(exe.clone()), "{platform:?}");
            let missing = tmp.path().join("missing-browser");
            assert_eq!(
                find_in(platform, Some(&missing), &none, Path::new("/nonexistent")),
                None,
                "{platform:?}"
            );
        }
    }

    #[test]
    fn a_configured_program_name_is_found_on_path() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        touch(&bin.join("my-chromium"));
        let env = env_of(&[("PATH", std::env::join_paths([&bin]).unwrap())]);
        let got = |name: &str| find_in(Platform::Linux, Some(Path::new(name)), &env, Path::new("/nonexistent"));
        assert_eq!(got("my-chromium"), Some(bin.join("my-chromium")));
        assert_eq!(got("other-chromium"), None);
    }

    #[test]
    fn browser_names_choose_that_product_or_the_next_installed_one() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        touch(&bin.join("chromium"));
        let path = std::env::join_paths([&bin]).unwrap();
        let env = env_of(&[("PATH", path)]);
        let empty = env_of(&[]);
        assert_eq!(
            find_in(
                Platform::Linux,
                Some(Path::new("edge")),
                &env,
                Path::new("/nonexistent")
            ),
            Some(bin.join("chromium")),
            "edge on Linux falls back to the Chromium found"
        );
        assert_eq!(
            find_in(
                Platform::Linux,
                Some(Path::new("chrome")),
                &env,
                Path::new("/nonexistent")
            ),
            Some(bin.join("chromium"))
        );
        assert_eq!(
            find_in(
                Platform::Linux,
                Some(Path::new("firefox")),
                &env,
                Path::new("/nonexistent")
            ),
            Some(bin.join("chromium"))
        );
        assert_eq!(
            find_in(
                Platform::Linux,
                Some(Path::new("edge")),
                &empty,
                Path::new("/nonexistent")
            ),
            None
        );
    }

    #[test]
    fn a_browser_name_picks_that_product_over_the_usual_order() {
        let tmp = tempfile::tempdir().unwrap();
        let (local, bin) = (tmp.path().join("local"), tmp.path().join("bin"));
        let (system, home) = (tmp.path().join("system"), tmp.path().join("home"));
        let windows = env_of(&[
            ("LOCALAPPDATA", os(&local)),
            ("PATH", std::env::join_paths([&bin]).unwrap()),
        ]);
        let mac = env_of(&[("HOME", os(&home))]);
        let look = |platform, env: &dyn Fn(&str) -> Option<OsString>, name: &str| {
            find_in(platform, Some(Path::new(name)), env, &system)
        };

        let edge = local.join("Microsoft/Edge/Application/msedge.exe");
        let chromium = bin.join("chromium.exe");
        touch(&edge);
        touch(&chromium);
        assert_eq!(look(Platform::Windows, &windows, "chrome"), Some(chromium));
        let chrome = local.join("Google/Chrome/Application/chrome.exe");
        touch(&chrome);
        assert_eq!(look(Platform::Windows, &windows, "edge"), Some(edge));

        let system_edge = system.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge");
        let user_chromium = home.join("Applications/Chromium.app/Contents/MacOS/Chromium");
        touch(&system_edge);
        touch(&user_chromium);
        assert_eq!(look(Platform::MacOs, &mac, "chrome"), Some(user_chromium));
        touch(&system.join("Google Chrome.app/Contents/MacOS/Google Chrome"));
        assert_eq!(look(Platform::MacOs, &mac, "edge"), Some(system_edge));
    }

    #[test]
    fn a_missing_browser_is_explained_and_only_a_configured_path_is_named() {
        const NONE_FOUND: &str = "no Chrome or Chromium found (set `browser` in spidair-local.json or SPIDAIR_BROWSER)";
        for (configured, want) in [
            (None, NONE_FOUND),
            (Some("edge"), NONE_FOUND),
            (
                Some("/x/chrome"),
                "configured browser /x/chrome not found (set `browser` in spidair-local.json or SPIDAIR_BROWSER)",
            ),
        ] {
            assert_eq!(missing_reason(configured.map(Path::new)), want, "{configured:?}");
        }
    }

    #[test]
    fn linux_path_names_in_order_then_puppeteer_chrome_headless_shell_first() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, home) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("home"));
        touch(&b.join("google-chrome"));
        touch(&a.join("chromium-browser"));
        let path = std::env::join_paths([&a, &b]).unwrap();
        let env = env_of(&[("PATH", path.clone())]);
        assert_eq!(find(Platform::Linux, &env), Some(a.join("chromium-browser")));
        touch(&b.join("chromium"));
        assert_eq!(
            find(Platform::Linux, &env),
            Some(b.join("chromium")),
            "name order beats dir order"
        );

        let pup = home.join(".cache/puppeteer/chrome");
        touch(&pup.join("linux-99.0.1.2/chrome-linux64/chrome"));
        touch(&pup.join("linux-156.0.8078.47/chrome-linux64/chrome"));
        touch(&pup.join("linux-156.0.999.1/chrome-linux64/chrome"));
        std::fs::create_dir_all(pup.join("linux-200.0.0.0")).unwrap(); // no binary inside
        let no_path = env_of(&[("HOME", os(&home)), ("PATH", os(&tmp.path().join("none")))]);
        assert_eq!(
            find(Platform::Linux, &no_path),
            Some(pup.join("linux-156.0.8078.47/chrome-linux64/chrome"))
        );
        assert_eq!(find(Platform::Linux, &env_of(&[("HOME", os(tmp.path()))])), None);
        let shell = home.join(".cache/puppeteer/chrome-headless-shell/linux-1.0.0.0");
        touch(&shell.join("chrome-headless-shell-linux64/chrome-headless-shell"));
        let with_path = env_of(&[("HOME", os(&home)), ("PATH", path)]);
        assert_eq!(
            find(Platform::Linux, &with_path),
            Some(shell.join("chrome-headless-shell-linux64/chrome-headless-shell")),
            "headless shell beats PATH"
        );
    }

    #[test]
    fn linux_ignores_windows_and_mac_locations() {
        let tmp = tempfile::tempdir().unwrap();
        let (local, home) = (tmp.path().join("local"), tmp.path().join("home"));
        touch(&local.join("Google/Chrome/Application/chrome.exe"));
        touch(&home.join("Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
        let env = env_of(&[("LOCALAPPDATA", os(&local)), ("HOME", os(&home))]);
        assert_eq!(find(Platform::Linux, &env), None);
    }

    #[test]
    fn windows_order_chrome_edge_path_playwright_puppeteer() {
        let tmp = tempfile::tempdir().unwrap();
        let (local, pf, pf86, home) = (
            tmp.path().join("local"),
            tmp.path().join("pf"),
            tmp.path().join("pf86"),
            tmp.path().join("home"),
        );
        let path_dir = tmp.path().join("bin");
        let path = std::env::join_paths([&path_dir]).unwrap();
        let env = |with_path: bool| {
            let mut vars = vec![
                ("LOCALAPPDATA", os(&local)),
                ("ProgramFiles", os(&pf)),
                ("ProgramFiles(x86)", os(&pf86)),
                ("USERPROFILE", os(&home)),
            ];
            if with_path {
                vars.push(("PATH", path.clone()));
            }
            env_of(&vars)
        };

        // Lowest priority first, each higher one added on top: the answer must move up each time.
        let puppeteer_shell = home.join(
            ".cache/puppeteer/chrome-headless-shell/win64-150.0.1.0/chrome-headless-shell-win64/chrome-headless-shell.exe",
        );
        touch(&puppeteer_shell);
        let puppeteer_chrome = home.join(".cache/puppeteer/chrome/win64-150.0.1.0/chrome-win64/chrome.exe");
        touch(&puppeteer_chrome);
        assert_eq!(
            find(Platform::Windows, &env(true)),
            Some(puppeteer_chrome),
            "chrome-win64 before headless shell"
        );

        let playwright = local.join("ms-playwright/chromium-1187/chrome-win/chrome.exe");
        touch(&playwright);
        assert_eq!(
            find(Platform::Windows, &env(true)),
            Some(playwright.clone()),
            "playwright beats puppeteer"
        );

        let on_path = path_dir.join("chrome.exe");
        touch(&on_path);
        assert_eq!(
            find(Platform::Windows, &env(true)),
            Some(on_path),
            "PATH beats playwright"
        );
        assert_eq!(
            find(Platform::Windows, &env(false)),
            Some(playwright),
            "no PATH: playwright"
        );

        let edge = pf86.join("Microsoft/Edge/Application/msedge.exe");
        touch(&edge);
        assert_eq!(find(Platform::Windows, &env(true)), Some(edge), "Edge beats PATH");

        let chrome_pf86 = pf86.join("Google/Chrome/Application/chrome.exe");
        touch(&chrome_pf86);
        assert_eq!(
            find(Platform::Windows, &env(true)),
            Some(chrome_pf86),
            "Chrome beats Edge"
        );
    }

    #[test]
    fn windows_chrome_roots_in_order_local_then_program_files_then_x86() {
        let tmp = tempfile::tempdir().unwrap();
        let (local, pf, pf86) = (tmp.path().join("local"), tmp.path().join("pf"), tmp.path().join("pf86"));
        let env = env_of(&[
            ("LOCALAPPDATA", os(&local)),
            ("ProgramFiles", os(&pf)),
            ("ProgramFiles(x86)", os(&pf86)),
        ]);
        let x86 = pf86.join("Google/Chrome/Application/chrome.exe");
        touch(&x86);
        assert_eq!(find(Platform::Windows, &env), Some(x86));
        let program_files = pf.join("Google/Chrome/Application/chrome.exe");
        touch(&program_files);
        assert_eq!(find(Platform::Windows, &env), Some(program_files));
        let user = local.join("Google/Chrome/Application/chrome.exe");
        touch(&user);
        assert_eq!(find(Platform::Windows, &env), Some(user));
    }

    #[test]
    fn windows_path_chromium_before_chrome_and_dir_order_within_a_name() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        touch(&a.join("chrome.exe"));
        touch(&b.join("chromium.exe"));
        let path = std::env::join_paths([&a, &b]).unwrap();
        let env = env_of(&[("PATH", path)]);
        assert_eq!(find(Platform::Windows, &env), Some(b.join("chromium.exe")));
        touch(&a.join("chromium.exe"));
        assert_eq!(find(Platform::Windows, &env), Some(a.join("chromium.exe")));
    }

    #[test]
    fn windows_playwright_newest_build_with_either_folder_name() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("local");
        let root = local.join("ms-playwright");
        let env = env_of(&[("LOCALAPPDATA", os(&local))]);
        touch(&root.join("chromium-900/chrome-win/chrome.exe"));
        touch(&root.join("chromium-1187/chrome-win64/chrome.exe"));
        touch(&root.join("chromium-999/chrome-win/chrome.exe"));
        touch(&root.join("chromium_headless_shell-2000/chrome-win/chrome.exe")); // another product
        std::fs::create_dir_all(root.join("chromium-3000")).unwrap(); // no binary inside
        assert_eq!(
            find(Platform::Windows, &env),
            Some(root.join("chromium-1187/chrome-win64/chrome.exe"))
        );
    }

    #[test]
    fn windows_puppeteer_newest_version_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let env = env_of(&[("USERPROFILE", os(&home))]);
        let pup = home.join(".cache/puppeteer/chrome");
        touch(&pup.join("win64-99.0.1.2/chrome-win64/chrome.exe"));
        touch(&pup.join("win64-150.0.8078.47/chrome-win64/chrome.exe"));
        touch(&pup.join("win64-150.0.999.1/chrome-win64/chrome.exe"));
        assert_eq!(
            find(Platform::Windows, &env),
            Some(pup.join("win64-150.0.8078.47/chrome-win64/chrome.exe"))
        );
    }

    #[test]
    fn macos_order_system_apps_then_user_apps_then_puppeteer() {
        let tmp = tempfile::tempdir().unwrap();
        let (system, home) = (tmp.path().join("system"), tmp.path().join("home"));
        let env = env_of(&[("HOME", os(&home))]);
        let macos = |root: &Path, app: &str, bin: &str| root.join(app).join("Contents/MacOS").join(bin);
        let look = || find_in(Platform::MacOs, None, &env, &system);

        let arm = home.join(".cache/puppeteer/chrome/mac_arm-150.0.1.0/chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing");
        touch(&arm);
        assert_eq!(look(), Some(arm), "puppeteer when no app");

        let edge = macos(&home.join("Applications"), "Microsoft Edge.app", "Microsoft Edge");
        touch(&edge);
        assert_eq!(look(), Some(edge), "user Edge beats puppeteer");

        let chromium = macos(&home.join("Applications"), "Chromium.app", "Chromium");
        touch(&chromium);
        assert_eq!(look(), Some(chromium), "Chromium beats Edge");

        let chrome = macos(&home.join("Applications"), "Google Chrome.app", "Google Chrome");
        touch(&chrome);
        assert_eq!(look(), Some(chrome), "Chrome beats Chromium");

        let system_edge = macos(&system, "Microsoft Edge.app", "Microsoft Edge");
        touch(&system_edge);
        assert_eq!(look(), Some(system_edge), "system apps before user apps");
    }

    #[test]
    fn macos_puppeteer_headless_shell_after_chrome() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let env = env_of(&[("HOME", os(&home))]);
        let look = || find_in(Platform::MacOs, None, &env, &tmp.path().join("system"));
        let pup = home.join(".cache/puppeteer");
        let shell =
            pup.join("chrome-headless-shell/mac-x64-150.0.1.0/chrome-headless-shell-mac-x64/chrome-headless-shell");
        touch(&shell);
        assert_eq!(look(), Some(shell));
        let chrome = pup.join("chrome/mac-x64-150.0.1.0/chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing");
        touch(&chrome);
        assert_eq!(look(), Some(chrome));
    }

    #[test]
    fn version_key_orders_numerically() {
        assert!(version_key("linux-156.0.8078.47") > version_key("linux-99.9.9.9"));
        assert_eq!(version_key("chromium-1187"), vec![1187]);
        assert_eq!(version_key("weird"), vec![0]);
    }
}
