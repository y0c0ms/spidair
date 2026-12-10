//! Skill injection for the print and interactive runs, as Node's skill-inject extension does it. When a prompt matches
//! a skill (BM25, in `spidair-skills`), that skill's text is added after the prompt as a hidden custom message
//! (`display: false`, the Node entry `skill-inject`). Off unless `skillInject.enabled` is true: the config defaults,
//! then the user settings, which win (Node's `loadConfig`). With injection off the system prompt lists the skills
//! instead, as Pi does for the launcher ([`prompt_listing`]).
//!
//! Skill folders are chosen at run time, never from the build tree, and are the launcher's (`findSkillDirs` in
//! `bin/spidair.mjs`): the package root's `skills/` and its `skills-homelab/` in homelab mode, so a checkout or an
//! install holds them. `skillInject.dirs` replaces them when set.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use spidair_skills::{Skill, injection, load_skills};
use spidair_types::{CustomMessage, Extra, Message, UserContent, ids};

use spidair::config::Env;

/// The custom message type of an injected skill (Node's `skill-inject` entry).
const ENTRY: &str = "skill-inject";

/// The skills of one run, loaded at start.
pub(crate) struct Skills {
    skills: Vec<Skill>,
}

impl Skills {
    /// The run's skills when injection is on; None when it is off. `cwd` is the run's working directory, `root` the
    /// package root that holds `skills/` and `skills-homelab/` ([`package_root`]).
    pub(crate) fn for_run(env: &Env, cwd: &Path, root: Option<&Path>) -> Option<Self> {
        if !enabled(env) {
            return None;
        }
        Some(Self {
            skills: load_skills(&skill_dirs(env, cwd, root)),
        })
    }

    /// [`Skills::for_run`], or none in the headless profile: Node does not load skill-inject there (`lazy-tools` and
    /// `skill-inject` are not loaded), whatever `skillInject` says.
    pub(crate) fn for_profile(env: &Env, cwd: &Path, root: Option<&Path>, headless: bool) -> Option<Self> {
        if headless {
            return None;
        }
        Self::for_run(env, cwd, root)
    }

    /// The hidden message for `prompt`: the best match's text, unless the history already holds that skill (Node
    /// skips a skill injected earlier in the context).
    pub(crate) fn message_for(&self, prompt: &str, history: &[Message]) -> Option<Message> {
        let found = injection(prompt, &self.skills)?;
        let injected = history.iter().any(|m| match m {
            Message::Custom(c) => c.custom_type == ENTRY && skill_of(c.details.as_ref()) == Some(found.skill.as_str()),
            _ => false,
        });
        if injected {
            return None;
        }
        Some(Message::Custom(CustomMessage {
            custom_type: ENTRY.to_owned(),
            content: UserContent::Text(found.text),
            display: false,
            details: Some(json!({ "skill": found.skill })),
            timestamp: ids::now_ms(),
            extra: Extra::new(),
        }))
    }
}

fn skill_of(details: Option<&Value>) -> Option<&str> {
    details?.get("skill")?.as_str()
}

/// The package root: the directory that holds `config/`, found through the config file the engine reads
/// (`discovery::locate`: `SPIDAIR_CONFIG`, else `config/spidair.config.json` above the binary). It is what the
/// launcher's `ROOT` is to Node, which takes `<ROOT>/skills` and `<ROOT>/skills-homelab`.
///
/// None when no such file is found, or when the one found is not a `config/` file (the user config in
/// `~/.config/spidair`): a bare install with no checkout has no shipped skills, and `skillInject.dirs` is the way to
/// name some.
pub(crate) fn package_root(env: &Env, exe: Option<&Path>) -> Option<PathBuf> {
    let file = spidair_subagents::discovery::locate(env.get("SPIDAIR_CONFIG").as_deref(), exe)?;
    let config = file.parent()?;
    if config.file_name()? != "config" {
        return None;
    }
    config.parent().map(Path::to_path_buf)
}

/// [`package_root`] for the running binary.
pub(crate) fn current_root(env: &Env) -> Option<PathBuf> {
    package_root(env, std::env::current_exe().ok().as_deref())
}

/// The `<available_skills>` block of the system prompt (`spidair_skills::available_skills`), from the same folders the
/// injection reads. None when there are no skills, and none when `skillInject.enabled` is on: Node's extension empties
/// `systemPromptOptions.skills`, which drops Pi's listing, and the injected skill takes its place.
pub(crate) fn prompt_listing(env: &Env, cwd: &Path, root: Option<&Path>) -> Option<String> {
    if enabled(env) {
        return None;
    }
    spidair_skills::available_skills(&load_skills(&skill_dirs(env, cwd, root)))
}

/// The skill folders in load order, as the launcher picks them: `skillInject.dirs` (relative ones under the cwd) when
/// set, replacing the defaults; else the package root's `skills/`, then its `skills-homelab/` in homelab mode. No
/// other folder: Node starts Pi with `--no-skills`, so neither the agent dir's `skills/` nor the project's
/// `.spidair/skills/` is loaded.
fn skill_dirs(env: &Env, cwd: &Path, root: Option<&Path>) -> Vec<PathBuf> {
    let configured = inject_setting(env, "dirs").and_then(|v| {
        v.as_array().map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(|d| cwd.join(d))
                .collect::<Vec<_>>()
        })
    });
    if let Some(dirs) = configured {
        return dirs;
    }
    let Some(root) = root else {
        return Vec::new();
    };
    let mut dirs = vec![root.join("skills")];
    if homelab(env, cwd) {
        dirs.push(root.join("skills-homelab"));
    }
    dirs
}

/// `skillInject.enabled` is true in the config defaults, unless the user settings set it otherwise.
fn enabled(env: &Env) -> bool {
    inject_setting(env, "enabled") == Some(Value::Bool(true))
}

/// One `skillInject` field: the user settings win over the config defaults (Node's `loadConfig`).
fn inject_setting(env: &Env, field: &str) -> Option<Value> {
    let user = namespace(&user_settings_path(env), "skillInject").and_then(|mut m| m.remove(field));
    user.or_else(|| namespace(&config_path(env), "skillInject")?.remove(field))
}

/// Homelab mode: `SPIDAIR_SKILLS=homelab`, `skills.homelab` true, or the working directory inside a homelab path.
fn homelab(env: &Env, cwd: &Path) -> bool {
    if env.get("SPIDAIR_SKILLS").as_deref() == Some("homelab") {
        return true;
    }
    let skills = namespace(&config_path(env), "skills").unwrap_or_default();
    if skills.get("homelab") == Some(&Value::Bool(true)) {
        return true;
    }
    let paths: Vec<PathBuf> = match skills.get("homelabPaths").and_then(Value::as_array) {
        Some(list) => list.iter().filter_map(Value::as_str).map(PathBuf::from).collect(),
        None => Vec::new(),
    };
    paths.iter().any(|base| cwd.starts_with(base))
}

/// The config file for the defaults and the homelab settings: `SPIDAIR_CONFIG`, else `~/.config/spidair/config.json`.
/// A missing file is no config.
pub(crate) fn config_path(env: &Env) -> PathBuf {
    env.get("SPIDAIR_CONFIG")
        .map_or_else(|| home_config(env).join("config.json"), PathBuf::from)
}

/// `SPIDAIR_USER_SETTINGS`, else `~/.config/spidair/user-settings.json` (outside the checkout).
fn user_settings_path(env: &Env) -> PathBuf {
    env.get("SPIDAIR_USER_SETTINGS")
        .map_or_else(|| home_config(env).join("user-settings.json"), PathBuf::from)
}

fn home_config(env: &Env) -> PathBuf {
    let home = env.get("HOME").or_else(|| env.get("USERPROFILE")).unwrap_or_default();
    PathBuf::from(home).join(".config").join("spidair")
}

/// The object under `key` in a JSON file. A missing, unreadable, invalid or non-object file gives None.
fn namespace(path: &Path, key: &str) -> Option<Map<String, Value>> {
    let text = fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    value.get(key)?.as_object().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    fn write_json(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        write_file(&path, text);
        path
    }

    /// A SKILL.md with the given name and description, triggered by the description (the body is the injected text).
    fn skill(root: &Path, rel: &str, name: &str, description: &str) {
        let text = format!(
            "---\nname: {name}\ndescription: {description}\ntriggers: [\"{description}\"]\n---\nBody of {name}.\n"
        );
        write_file(&root.join(rel).join("SKILL.md"), &text);
    }

    /// Unrelated skills, so one matching skill clears the BM25 threshold (as in the Node tests).
    fn fillers(root: &Path) {
        let topics = [
            "gardening tomatoes basil",
            "baking sourdough bread",
            "knitting wool scarves",
            "watercolor landscapes",
            "birdwatching at dawn",
            "chess openings tactics",
            "bicycle repair tires",
            "cheese making dairy",
        ];
        for (i, topic) in topics.iter().enumerate() {
            skill(
                root,
                &format!("filler-{i}"),
                &format!("filler-{i}"),
                &format!("Notes on {topic}."),
            );
        }
    }

    /// The name of the skill injected for `prompt`, if any.
    fn injected(skills: Option<&Skills>, prompt: &str) -> Option<String> {
        let message = skills?.message_for(prompt, &[])?;
        let Message::Custom(m) = message else {
            return None;
        };
        skill_of(m.details.as_ref()).map(str::to_owned)
    }

    const USER: &str = "Zebra zucchini quilting stitches.";
    const LAB: &str = "Reach cluster nodes with kubectl, SSH, sudo and k3s API tokens.";

    /// A package root as the launcher has one: `config/spidair.config.json`, the `bin/spidair` the engine finds it
    /// by, `skills/` (always loaded, installed skills land here) and `skills-homelab/`. The working directory is
    /// outside it, at a path that is no homelab path.
    struct Fixture {
        dir: tempfile::TempDir,
        root: PathBuf,
        config: PathBuf,
        exe: PathBuf,
        cwd: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().expect("tmp");
            let root = dir.path().join("pkg");
            let config = root.join("config").join("spidair.config.json");
            write_file(&config, "{}");
            let cwd = dir.path().join("elsewhere/project");
            fs::create_dir_all(&cwd).expect("cwd");
            fillers(&root.join("skills"));
            skill(&root.join("skills"), "user-skill", "user-skill", USER);
            skill(&root.join("skills-homelab"), "lab-skill", "lab-skill", LAB);
            Self {
                exe: root.join("bin").join("spidair"),
                config,
                root,
                cwd,
                dir,
            }
        }

        /// The environment: a home of this fixture's own, the shipped config, then `vars` (which win).
        fn env(&self, vars: Vec<(&str, String)>) -> Env {
            let mut all = vec![
                ("HOME".to_owned(), self.dir.path().display().to_string()),
                ("SPIDAIR_CONFIG".to_owned(), self.config.display().to_string()),
            ];
            all.extend(vars.into_iter().map(|(k, v)| (k.to_owned(), v)));
            Env::fixed(all)
        }

        /// A user settings file with `skillInject.enabled` true, and the environment naming it.
        fn with_injection(&self) -> Env {
            let settings = write_json(self.dir.path(), "user.json", r#"{"skillInject":{"enabled":true}}"#);
            self.env(vec![("SPIDAIR_USER_SETTINGS", settings.display().to_string())])
        }

        fn root(&self) -> &Path {
            &self.root
        }
    }

    #[test]
    fn skill_injection_is_off_in_the_headless_profile_whatever_the_settings_say() {
        let fx = Fixture::new();
        let env = fx.with_injection();
        assert!(Skills::for_profile(&env, &fx.cwd, Some(fx.root()), true).is_none());
        let interactive = Skills::for_profile(&env, &fx.cwd, Some(fx.root()), false);
        assert_eq!(injected(interactive.as_ref(), USER).as_deref(), Some("user-skill"));
    }

    #[test]
    fn the_dirs_are_the_package_roots_skills_then_homelab_at_run_time() {
        let fx = Fixture::new();
        let env = fx.with_injection();
        let run = Skills::for_run(&env, &fx.cwd, Some(fx.root()));
        assert_eq!(injected(run.as_ref(), USER).as_deref(), Some("user-skill"));
        assert_eq!(
            injected(run.as_ref(), LAB),
            None,
            "homelab is off: its skills are not loaded"
        );

        let lab_env = fx.env(vec![
            ("SPIDAIR_SKILLS", "homelab".to_owned()),
            (
                "SPIDAIR_USER_SETTINGS",
                fx.dir.path().join("user.json").display().to_string(),
            ),
        ]);
        assert_eq!(
            injected(Skills::for_run(&lab_env, &fx.cwd, Some(fx.root())).as_ref(), LAB).as_deref(),
            Some("lab-skill")
        );
    }

    #[test]
    fn the_settings_dirs_replace_the_defaults() {
        let fx = Fixture::new();
        let custom = fx.dir.path().join("custom");
        skill(&custom, "custom-skill", "custom-skill", "Quince rhubarb jam recipes.");
        fillers(&custom);
        let user_settings = write_json(
            fx.dir.path(),
            "user.json",
            r#"{"skillInject":{"enabled":true,"dirs":["/does/not/exist"]}}"#,
        );
        write_file(
            &fx.config,
            &format!(r#"{{"skillInject":{{"dirs":["{}"]}}}}"#, custom.display()),
        );
        let env = fx.env(vec![("SPIDAIR_USER_SETTINGS", user_settings.display().to_string())]);
        let run = Skills::for_run(&env, &fx.cwd, Some(fx.root()));
        assert_eq!(injected(run.as_ref(), USER), None, "the defaults are not loaded");
        assert_eq!(
            injected(run.as_ref(), "Quince rhubarb jam recipes."),
            None,
            "no skill: the dir is missing"
        );

        // The config's dirs apply when the user settings name none; a relative dir is under the cwd.
        let user_plain = write_json(fx.dir.path(), "plain.json", r#"{"skillInject":{"enabled":true}}"#);
        write_file(&fx.config, r#"{"skillInject":{"dirs":["../../custom"]}}"#);
        let env = fx.env(vec![("SPIDAIR_USER_SETTINGS", user_plain.display().to_string())]);
        let run = Skills::for_run(&env, &fx.cwd, Some(fx.root()));
        assert_eq!(
            injected(run.as_ref(), "Quince rhubarb jam recipes.").as_deref(),
            Some("custom-skill")
        );
        assert_eq!(injected(run.as_ref(), USER), None);
    }

    #[test]
    fn the_prompt_lists_the_skills_unless_the_injection_replaces_them() {
        let fx = Fixture::new();
        let env = fx.env(Vec::new());
        let listing = prompt_listing(&env, &fx.cwd, Some(fx.root())).expect("a listing");
        assert!(listing.starts_with("The following skills provide specialized instructions for specific tasks.\n"));
        assert!(listing.contains("Use the read tool to load a skill's file when the task matches its description."));
        let location = fx
            .root
            .join("skills")
            .join("user-skill")
            .join("SKILL.md")
            .display()
            .to_string();
        assert!(
            listing.contains(&format!(
                "  <skill>\n    <name>user-skill</name>\n    <description>{USER}</description>\n    \
                 <location>{location}</location>\n  </skill>"
            )),
            "{listing}"
        );
        assert_eq!(
            listing.matches("  <skill>").count(),
            9,
            "the fillers and one skill: {listing}"
        );
        assert!(!listing.contains("lab-skill"), "homelab is off: {listing}");

        // Homelab mode adds the homelab folder to the listing.
        let lab_env = fx.env(vec![("SPIDAIR_SKILLS", "homelab".to_owned())]);
        let listing = prompt_listing(&lab_env, &fx.cwd, Some(fx.root())).expect("a listing");
        assert!(listing.contains("<name>lab-skill</name>"), "{listing}");

        // Injection on: Node's extension empties the listing and injects the matching skill instead.
        let env = fx.with_injection();
        assert_eq!(prompt_listing(&env, &fx.cwd, Some(fx.root())), None);
        // No package root, no skills: the shipped folders are the only ones.
        assert_eq!(prompt_listing(&env, &fx.cwd, None), None);
        assert_eq!(prompt_listing(&fx.env(Vec::new()), &fx.cwd, None), None);
    }

    #[test]
    fn the_package_root_is_the_directory_that_holds_config() {
        let fx = Fixture::new();
        let found = |env: &Env, exe: Option<&Path>| package_root(env, exe);
        assert_eq!(
            found(&fx.env(Vec::new()), Some(Path::new("/nope/bin/spidair"))),
            Some(fx.root.clone()),
            "the shipped config names the root"
        );
        // Without the variable, the binary's ancestors are searched for `config/spidair.config.json`.
        let env = Env::fixed(vec![("HOME", fx.dir.path().display().to_string())]);
        assert_eq!(found(&env, Some(&fx.exe)), Some(fx.root.clone()));
        assert_eq!(found(&env, None), None);
        // A user config is not a package root: `~/.config/spidair/config.json` holds no shipped skills.
        let user = write_json(fx.dir.path(), "user-config.json", "{}");
        let env = fx.env(vec![("SPIDAIR_CONFIG", user.display().to_string())]);
        assert_eq!(found(&env, Some(&fx.exe)), None);
    }

    #[test]
    fn off_by_default_and_user_settings_win() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let config = write_json(dir.path(), "config.json", r#"{"skillInject":{"enabled":true}}"#);
        let user_file = write_json(dir.path(), "user.json", r#"{"skillInject":{"enabled":false}}"#);
        let env = |vars: Vec<(&str, String)>| Env::fixed(vars);
        let cfg = config.display().to_string();
        let usr = user_file.display().to_string();
        assert!(
            !enabled(&env(vec![("HOME", dir.path().display().to_string())])),
            "no file: off"
        );
        assert!(enabled(&env(vec![
            ("SPIDAIR_CONFIG", cfg.clone()),
            ("SPIDAIR_USER_SETTINGS", "/nope".into())
        ])));
        assert!(
            !enabled(&env(vec![("SPIDAIR_CONFIG", cfg), ("SPIDAIR_USER_SETTINGS", usr)])),
            "user settings win"
        );
    }

    #[test]
    fn homelab_follows_the_env_the_config_and_the_cwd() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let root = dir.path();
        let plain = write_json(root, "plain.json", "{}");
        let on = write_json(root, "on.json", r#"{"skills":{"homelab":true}}"#);
        let lab = write_json(root, "lab.json", r#"{"skills":{"homelabPaths":["/srv/lab"]}}"#);
        let at = |cfg: &Path, vars: &[(&str, &str)]| {
            let mut all = vec![("SPIDAIR_CONFIG".to_owned(), cfg.display().to_string())];
            all.extend(vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
            Env::fixed(all)
        };
        assert!(!homelab(&at(&plain, &[]), Path::new("/tmp")));
        assert!(homelab(
            &at(&plain, &[("SPIDAIR_SKILLS", "homelab")]),
            Path::new("/tmp")
        ));
        assert!(homelab(&at(&on, &[]), Path::new("/tmp")));
        assert!(
            !homelab(&at(&plain, &[]), Path::new("/home/user/ops-folder12/deep")),
            "no folder is a homelab folder unless the config names it"
        );
        assert!(homelab(&at(&lab, &[]), Path::new("/srv/lab/x")));
        assert!(homelab(&at(&lab, &[]), Path::new("/srv/lab")));
        assert!(
            !homelab(&at(&lab, &[]), Path::new("/srv/labs")),
            "a sibling is not inside"
        );
    }

    #[test]
    fn the_message_is_hidden_and_skipped_when_the_skill_is_already_in_the_history() {
        let fx = Fixture::new();
        let env = fx.with_injection();
        let runs = Skills::for_run(&env, &fx.cwd, Some(fx.root())).expect("on");
        let Some(Message::Custom(m)) = runs.message_for(USER, &[]) else {
            panic!("a custom message for a matching prompt");
        };
        assert_eq!(m.custom_type, ENTRY);
        assert!(!m.display);
        assert_eq!(skill_of(m.details.as_ref()), Some("user-skill"));
        assert!(
            m.content
                .text()
                .starts_with("Skill \"user-skill\" matches this request.")
        );
        assert!(runs.message_for("Refactor the parser function.", &[]).is_none());
        assert!(
            runs.message_for(USER, &[Message::Custom(m)]).is_none(),
            "not injected twice"
        );
    }
}
