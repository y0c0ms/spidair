//! Where each harness keeps its files, on Linux and on Windows. The `windows` flag selects the rules, so both are
//! testable on one machine.

use std::path::{Path, PathBuf};

/// The environment a harness lookup needs, read once.
#[derive(Debug, Clone, Default)]
pub struct Paths {
    /// The home directory, by sesync's rule (`spidair_types::home`): `HOME` when usable, else `USERPROFILE` on Windows.
    pub home: Option<PathBuf>,
    /// `APPDATA`.
    pub appdata: Option<PathBuf>,
    /// `LOCALAPPDATA`.
    pub localappdata: Option<PathBuf>,
    /// `XDG_DATA_HOME`.
    pub xdg_data: Option<PathBuf>,
    /// `XDG_CONFIG_HOME`.
    pub xdg_config: Option<PathBuf>,
    /// The PATH directories.
    pub path_dirs: Vec<PathBuf>,
    /// Use the Windows rules (separator, `%`APPDATA`%` places, executable extensions).
    pub windows: bool,
    /// `PI_CODING_AGENT_DIR`.
    pub pi_agent_dir: Option<PathBuf>,
    /// `CLOUDSDK_CONFIG`.
    pub cloudsdk_config: Option<PathBuf>,
    /// `GEMINI_DIRECT_DIR`.
    pub gemini_direct: Option<PathBuf>,
}

impl Paths {
    /// Reads the environment through `lookup` (empty values count as unset).
    pub fn from_env(lookup: &dyn Fn(&str) -> Option<String>, windows: bool) -> Self {
        let get = |k: &str| lookup(k).filter(|v| !v.is_empty());
        let dir = |k: &str| get(k).map(PathBuf::from);
        let sep = if windows { ';' } else { ':' };
        Self {
            home: spidair_types::home::home_from(lookup, windows),
            appdata: dir("APPDATA"),
            localappdata: dir("LOCALAPPDATA"),
            xdg_data: dir("XDG_DATA_HOME"),
            xdg_config: dir("XDG_CONFIG_HOME"),
            path_dirs: get("PATH")
                .map(|p| p.split(sep).filter(|d| !d.is_empty()).map(PathBuf::from).collect())
                .unwrap_or_default(),
            windows,
            pi_agent_dir: dir("PI_CODING_AGENT_DIR"),
            cloudsdk_config: dir("CLOUDSDK_CONFIG"),
            gemini_direct: dir("GEMINI_DIRECT_DIR"),
        }
    }

    /// The process environment on this platform.
    pub fn current() -> Self {
        Self::from_env(&|k| std::env::var(k).ok(), cfg!(windows))
    }

    /// `base` with `parts` appended, using this platform's separator rules.
    pub fn join(&self, base: &Path, parts: &[&str]) -> PathBuf {
        if self.windows == cfg!(windows) {
            return parts.iter().fold(base.to_path_buf(), |p, part| p.join(part));
        }
        let sep = if self.windows { '\\' } else { '/' };
        let mut s = base.to_string_lossy().into_owned();
        for part in parts {
            if !s.is_empty() && !s.ends_with(['/', '\\']) {
                s.push(sep);
            }
            s.push_str(part);
        }
        PathBuf::from(s)
    }

    fn in_home(&self, parts: &[&str]) -> Vec<PathBuf> {
        self.home.iter().map(|h| self.join(h, parts)).collect()
    }

    /// `XDG_DATA_HOME`, else `~/.local/share`.
    pub fn data_dir(&self) -> Option<PathBuf> {
        self.xdg_data
            .clone()
            .or_else(|| self.home.as_ref().map(|h| self.join(h, &[".local", "share"])))
    }

    /// `XDG_CONFIG_HOME`, else `~/.config`.
    pub fn config_dir(&self) -> Option<PathBuf> {
        self.xdg_config
            .clone()
            .or_else(|| self.home.as_ref().map(|h| self.join(h, &[".config"])))
    }

    /// The first PATH entry holding `name` (on Windows also with `.exe`, `.cmd`, `.bat`, `.ps1`).
    pub fn on_path(&self, name: &str) -> Option<PathBuf> {
        let exts: &[&str] = if self.windows {
            &["", ".exe", ".cmd", ".bat", ".ps1"]
        } else {
            &[""]
        };
        self.path_dirs.iter().find_map(|dir| {
            exts.iter()
                .map(|ext| self.join(dir, &[&format!("{name}{ext}")]))
                .find(|p| p.is_file())
        })
    }

    /// omp's agent directory.
    pub fn omp_dirs(&self) -> Vec<PathBuf> {
        self.in_home(&[".omp", "agent"])
    }

    /// Pi's agent directory: `PI_CODING_AGENT_DIR` when set, else `~/.pi/agent`.
    pub fn pi_dirs(&self) -> Vec<PathBuf> {
        match &self.pi_agent_dir {
            Some(d) => vec![d.clone()],
            None => self.in_home(&[".pi", "agent"]),
        }
    }

    /// Claude Code's directory.
    pub fn claude_dirs(&self) -> Vec<PathBuf> {
        self.in_home(&[".claude"])
    }

    /// `OpenCode`'s data directories (`auth.json`), in priority order.
    pub fn opencode_data_dirs(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.data_dir().iter().map(|d| self.join(d, &["opencode"])).collect();
        if self.windows {
            v.extend(
                self.localappdata
                    .iter()
                    .chain(self.appdata.iter())
                    .map(|d| self.join(d, &["opencode"])),
            );
        }
        v
    }

    /// `OpenCode`'s config directories (`opencode.json[c]`), in priority order.
    pub fn opencode_config_dirs(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.config_dir().iter().map(|d| self.join(d, &["opencode"])).collect();
        if self.windows {
            v.extend(self.appdata.iter().map(|d| self.join(d, &["opencode"])));
        }
        v
    }

    /// gcloud's configuration directory.
    pub fn gcloud_config_dir(&self) -> Option<PathBuf> {
        if let Some(d) = &self.cloudsdk_config {
            return Some(d.clone());
        }
        if self.windows {
            self.appdata.as_ref().map(|a| self.join(a, &["gcloud"]))
        } else {
            self.home.as_ref().map(|h| self.join(h, &[".config", "gcloud"]))
        }
    }

    /// Antigravity's `~/.gemini`.
    pub fn gemini_dir(&self) -> Option<PathBuf> {
        self.in_home(&[".gemini"]).pop()
    }

    /// `GEMINI_DIRECT_DIR`, else `~/.gemini-direct`.
    pub fn gemini_direct_dir(&self) -> Option<PathBuf> {
        self.gemini_direct
            .clone()
            .or_else(|| self.in_home(&[".gemini-direct"]).pop())
    }
}
