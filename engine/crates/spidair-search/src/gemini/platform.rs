//! Finding a Chrome or Chromium binary (the only platform-specific part of the Gemini pool).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Browser names looked up on `PATH`, in order.
const PATH_NAMES: [&str; 4] = ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"];

/// Puppeteer installs: (dir under `~/.cache/puppeteer`, binary inside a version dir).
const HEADLESS_SHELL: (&str, &str) = (
    "chrome-headless-shell",
    "chrome-headless-shell-linux64/chrome-headless-shell",
);
const CHROME: (&str, &str) = ("chrome", "chrome-linux64/chrome");

/// The browser to drive: `configured` if set, else the newest puppeteer chrome-headless-shell (measured: same answer
/// times as full Chrome with ~40% less RAM), else one on `PATH`, else the newest puppeteer Chrome.
pub(crate) fn find_browser(configured: Option<&Path>) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    find_in(configured, std::env::var_os("PATH").as_deref(), home.as_deref())
}

fn find_in(configured: Option<&Path>, path_var: Option<&OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = configured {
        return Some(p.to_path_buf());
    }
    let dirs: Vec<PathBuf> = path_var.map(|p| std::env::split_paths(p).collect()).unwrap_or_default();
    let puppeteer = |install| home.and_then(|h| newest_puppeteer(h, install));
    puppeteer(HEADLESS_SHELL)
        .or_else(|| {
            PATH_NAMES
                .iter()
                .find_map(|name| dirs.iter().map(|d| d.join(name)).find(|p| p.is_file()))
        })
        .or_else(|| puppeteer(CHROME))
}

/// `~/.cache/puppeteer/<product>/<platform>-<version>/<exe>` with the highest version.
fn newest_puppeteer(home: &Path, (product, exe): (&str, &str)) -> Option<PathBuf> {
    let root = home.join(".cache/puppeteer").join(product);
    std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter_map(|dir| {
            let exe = dir.join(exe);
            let version = version_key(dir.file_name()?.to_str()?);
            exe.is_file().then_some((version, exe))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, exe)| exe)
}

/// `linux-156.0.8078.47` -> `[156, 0, 8078, 47]`.
fn version_key(dir_name: &str) -> Vec<u64> {
    let version = dir_name.rsplit('-').next().unwrap_or_default();
    version.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn configured_wins() {
        let got = find_in(Some(Path::new("/opt/x/chrome")), None, None);
        assert_eq!(got, Some(PathBuf::from("/opt/x/chrome")));
    }

    #[test]
    fn path_names_in_order_then_puppeteer_chrome_headless_shell_first() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, home) = (tmp.path().join("a"), tmp.path().join("b"), tmp.path().join("home"));
        touch(&b.join("google-chrome"));
        touch(&a.join("chromium-browser"));
        let path = std::env::join_paths([&a, &b]).unwrap();
        assert_eq!(find_in(None, Some(&path), None), Some(a.join("chromium-browser")));
        touch(&b.join("chromium"));
        assert_eq!(
            find_in(None, Some(&path), None),
            Some(b.join("chromium")),
            "name order beats dir order"
        );

        let pup = home.join(".cache/puppeteer/chrome");
        touch(&pup.join("linux-99.0.1.2/chrome-linux64/chrome"));
        touch(&pup.join("linux-156.0.8078.47/chrome-linux64/chrome"));
        touch(&pup.join("linux-156.0.999.1/chrome-linux64/chrome"));
        std::fs::create_dir_all(pup.join("linux-200.0.0.0")).unwrap(); // no binary inside
        let empty = std::env::join_paths([tmp.path().join("none")]).unwrap();
        assert_eq!(
            find_in(None, Some(&empty), Some(&home)),
            Some(pup.join("linux-156.0.8078.47/chrome-linux64/chrome"))
        );
        assert_eq!(find_in(None, None, Some(tmp.path())), None);
        let shell = home.join(".cache/puppeteer/chrome-headless-shell/linux-1.0.0.0");
        touch(&shell.join("chrome-headless-shell-linux64/chrome-headless-shell"));
        assert_eq!(
            find_in(None, Some(&path), Some(&home)),
            Some(shell.join("chrome-headless-shell-linux64/chrome-headless-shell")),
            "headless shell beats PATH"
        );
    }

    #[test]
    fn version_key_orders_numerically() {
        assert!(version_key("linux-156.0.8078.47") > version_key("linux-99.9.9.9"));
        assert_eq!(version_key("weird"), vec![0]);
    }
}
