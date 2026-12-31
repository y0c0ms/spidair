//! Skill injection for the print and interactive runs, as Node's skill-inject extension does it. When a prompt matches
//! a skill (BM25, in `spidair-skills`), that skill's text is added after the prompt as a hidden custom message
//! (`display: false`, the Node entry `skill-inject`). Off unless `skillInject.enabled` is true: the config defaults,
//! then the user settings, which win (Node's `loadConfig`). With injection off the system prompt lists the skills
//! instead, as Pi does for the launcher ([`prompt_listing`]).
//!
//! Skill folders are chosen at run time, never from the build tree, and are the launcher's (`findSkillDirs` in
//! `bin/spidair.mjs`): the package root's `skills/` and its `skills-cluster/` in cluster mode, so a checkout or an
//! install holds them. `skillInject.dirs` replaces them when set.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use spidair_agent::{CompactOutcome, Compaction};
use spidair_skills::{Control, Skill, available_skills, injection, load_skills};
use spidair_types::{BoxFuture, CancelToken, CustomMessage, Extra, Message, Model, Result, UserContent, ids};

use spidair::config::Env;

/// The custom message type of an injected skill (Node's `skill-inject` entry).
const ENTRY: &str = "skill-inject";

/// The skills of one run: the folders, and the switches that decide which of them are on. The folders are read at each
/// injection, so a skill installed during the session is found.
pub(crate) struct Skills {
    dirs: Vec<PathBuf>,
    control: Arc<Control>,
}

impl Skills {
    /// The run's skills when injection is on; None when it is off. `cwd` is the run's working directory, `root` the
    /// package root that holds `skills/` and `skills-cluster/` ([`package_root`]).
    pub(crate) fn for_run(env: &Env, cwd: &Path, root: Option<&Path>, control: &Arc<Control>) -> Option<Self> {
        if !enabled(env) {
            return None;
        }
        Some(Self {
            dirs: skill_dirs(env, cwd, root),
            control: Arc::clone(control),
        })
    }

    /// [`Skills::for_run`], or none in the headless profile: Node does not load skill-inject there (`lazy-tools` and
    /// `skill-inject` are not loaded), whatever `skillInject` says.
    pub(crate) fn for_profile(
        env: &Env,
        cwd: &Path,
        root: Option<&Path>,
        headless: bool,
        control: &Arc<Control>,
    ) -> Option<Self> {
        if headless {
            return None;
        }
        Self::for_run(env, cwd, root, control)
    }

    /// The hidden message for `prompt`: the best match's text among the skills that are on, unless the history already
    /// holds that skill (Node skips a skill injected earlier in the context).
    pub(crate) fn message_for(&self, prompt: &str, history: &[Message]) -> Option<Message> {
        let on: Vec<Skill> = load_skills(&self.dirs)
            .into_iter()
            .filter(|s| self.control.effective(&s.name))
            .collect();
        let found = injection(prompt, &on)?;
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
/// launcher's `ROOT` is to Node, which takes `<ROOT>/skills` and `<ROOT>/skills-cluster`.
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
/// `systemPromptOptions.skills`, which drops Pi's listing, and the injected skill takes its place. A `headless` run
/// injects nothing (see [`Skills::for_profile`]), so it keeps the listing whatever the setting says.
///
/// The listing holds the skills that are on (`control`), and records which names it lists ([`Control::listed`]).
pub(crate) fn prompt_listing(
    env: &Env,
    cwd: &Path,
    root: Option<&Path>,
    control: &Control,
    headless: bool,
) -> Option<String> {
    if enabled(env) && !headless {
        control.set_listed(std::iter::empty());
        return None;
    }
    let on: Vec<Skill> = load_skills(&skill_dirs(env, cwd, root))
        .into_iter()
        .filter(|s| control.effective(&s.name))
        .collect();
    control.set_listed(on.iter().filter(|s| !s.user_only()).map(|s| s.name.clone()));
    available_skills(&on)
}

/// The skill folders in load order: the user's folder (`~/.config/spidair/skills`, installed skills) first, so it wins a
/// name; then `skillInject.dirs` (relative ones under the cwd) when set, replacing the shipped folders; else the package
/// root's `skills/`, then its `skills-cluster/` in cluster mode. No other folder: Node starts Pi with `--no-skills`, so
/// neither the agent dir's `skills/` nor the project's `.spidair/skills/` is loaded.
pub(crate) fn skill_dirs(env: &Env, cwd: &Path, root: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![user_dir(env)];
    let configured = inject_setting(env, "dirs").and_then(|v| {
        v.as_array().map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(|d| cwd.join(d))
                .collect::<Vec<_>>()
        })
    });
    if let Some(shipped) = configured {
        dirs.extend(shipped);
        return dirs;
    }
    let Some(root) = root else {
        return dirs;
    };
    dirs.push(root.join("skills"));
    if cluster(env, cwd) {
        dirs.push(root.join("skills-cluster"));
    }
    dirs
}

/// The folder skills are installed into and read from: `~/.config/spidair/skills` (`USERPROFILE` on Windows).
#[must_use]
pub(crate) fn user_dir(env: &Env) -> PathBuf {
    home_config(env).join("skills")
}

/// `compaction` as the agent calls it, asking for the skills listing to be rebuilt at the next prompt once a compaction
/// has run (see [`Control::request_refresh`]): the listing is part of the prefix, and a compaction rewrites the history
/// after it anyway.
pub(crate) fn after_compaction(inner: Arc<dyn Compaction>, control: Arc<Control>) -> Arc<dyn Compaction> {
    Arc::new(RefreshListing { inner, control })
}

struct RefreshListing {
    inner: Arc<dyn Compaction>,
    control: Arc<Control>,
}

impl Compaction for RefreshListing {
    fn threshold(&self, model: &Model) -> Option<u64> {
        self.inner.threshold(model)
    }

    fn overflow_retry(&self, model: &Model) -> bool {
        self.inner.overflow_retry(model)
    }

    fn recovers_overflow(&self) -> bool {
        self.inner.recovers_overflow()
    }

    fn checks_each_response(&self) -> bool {
        self.inner.checks_each_response()
    }

    fn tokens(&self, messages: &[Message]) -> u64 {
        self.inner.tokens(messages)
    }

    fn compact<'a>(&'a self, messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            let outcome = self.inner.compact(messages, cancel).await?;
            self.control.request_refresh();
            Ok(outcome)
        })
    }
}

/// `skillInject.enabled` is true in the config defaults, unless the user settings set it otherwise.
pub(crate) fn enabled(env: &Env) -> bool {
    inject_setting(env, "enabled") == Some(Value::Bool(true))
}

/// One `skillInject` field: the user settings win over the config defaults (Node's `loadConfig`).
fn inject_setting(env: &Env, field: &str) -> Option<Value> {
    let user = namespace(&user_settings_path(env), "skillInject").and_then(|mut m| m.remove(field));
    user.or_else(|| namespace(&config_path(env), "skillInject")?.remove(field))
}

/// Cluster mode: `SPIDAIR_SKILLS=cluster`, `skills.cluster` true, or the working directory inside a cluster path.
fn cluster(env: &Env, cwd: &Path) -> bool {
    if env.get("SPIDAIR_SKILLS").as_deref() == Some("cluster") {
        return true;
    }
    let skills = namespace(&config_path(env), "skills").unwrap_or_default();
    if skills.get("cluster") == Some(&Value::Bool(true)) {
        return true;
    }
    let paths: Vec<PathBuf> = match skills.get("clusterPaths").and_then(Value::as_array) {
        Some(list) => list.iter().filter_map(Value::as_str).map(PathBuf::from).collect(),
        None => Vec::new(),
    };
    paths.iter().any(|base| cwd.starts_with(base))
}

/// The config file for the defaults and the cluster settings: `SPIDAIR_CONFIG`, else `~/.config/spidair/config.json`.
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

pub(crate) fn home_config(env: &Env) -> PathBuf {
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
    /// by, `skills/` (always loaded, installed skills land here) and `skills-cluster/`. The working directory is
    /// outside it, at a path that is no cluster path.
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
            skill(&root.join("skills-cluster"), "lab-skill", "lab-skill", LAB);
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

        /// The switches of this fixture's agent dir (its own home, no state file).
        fn control(&self) -> Arc<Control> {
            Arc::new(Control::open(self.dir.path()))
        }
    }

    #[test]
    fn skill_injection_is_off_in_the_headless_profile_whatever_the_settings_say() {
        let fx = Fixture::new();
        let env = fx.with_injection();
        assert!(Skills::for_profile(&env, &fx.cwd, Some(fx.root()), true, &fx.control()).is_none());
        let interactive = Skills::for_profile(&env, &fx.cwd, Some(fx.root()), false, &fx.control());
        assert_eq!(injected(interactive.as_ref(), USER).as_deref(), Some("user-skill"));
    }

    #[test]
    fn the_dirs_are_the_package_roots_skills_then_cluster_at_run_time() {
        let fx = Fixture::new();
        let env = fx.with_injection();
        let run = Skills::for_run(&env, &fx.cwd, Some(fx.root()), &fx.control());
        assert_eq!(injected(run.as_ref(), USER).as_deref(), Some("user-skill"));
        assert_eq!(
            injected(run.as_ref(), LAB),
            None,
            "cluster is off: its skills are not loaded"
        );

        let lab_env = fx.env(vec![
            ("SPIDAIR_SKILLS", "cluster".to_owned()),
            (
                "SPIDAIR_USER_SETTINGS",
                fx.dir.path().join("user.json").display().to_string(),
            ),
        ]);
        assert_eq!(
            injected(
                Skills::for_run(&lab_env, &fx.cwd, Some(fx.root()), &fx.control()).as_ref(),
                LAB
            )
            .as_deref(),
            Some("lab-skill")
        );
        // The load order decides which folder wins a skill name.
        assert_eq!(
            skill_dirs(&lab_env, &fx.cwd, Some(fx.root()))[1..],
            [fx.root().join("skills"), fx.root().join("skills-cluster")]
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
        let run = Skills::for_run(&env, &fx.cwd, Some(fx.root()), &fx.control());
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
        let run = Skills::for_run(&env, &fx.cwd, Some(fx.root()), &fx.control());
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
        let listing = prompt_listing(&env, &fx.cwd, Some(fx.root()), &fx.control(), false).expect("a listing");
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
        assert!(!listing.contains("lab-skill"), "cluster is off: {listing}");

        // Cluster mode adds the cluster folder to the listing.
        let lab_env = fx.env(vec![("SPIDAIR_SKILLS", "cluster".to_owned())]);
        let listing = prompt_listing(&lab_env, &fx.cwd, Some(fx.root()), &fx.control(), false).expect("a listing");
        assert!(listing.contains("<name>lab-skill</name>"), "{listing}");

        // Injection on: Node's extension empties the listing and injects the matching skill instead.
        let env = fx.with_injection();
        assert_eq!(
            prompt_listing(&env, &fx.cwd, Some(fx.root()), &fx.control(), false),
            None
        );
        // No package root, no skills: the shipped folders are the only ones.
        assert_eq!(prompt_listing(&env, &fx.cwd, None, &fx.control(), false), None);
        assert_eq!(
            prompt_listing(&fx.env(Vec::new()), &fx.cwd, None, &fx.control(), false),
            None
        );
    }

    #[test]
    fn a_headless_run_keeps_the_listing_with_injection_on() {
        let fx = Fixture::new();
        let env = fx.with_injection();
        // Headless injects nothing, so the listing is the only way its model learns of the skills.
        let listing = prompt_listing(&env, &fx.cwd, Some(fx.root()), &fx.control(), true).expect("a listing");
        assert!(listing.contains("<name>user-skill</name>"), "{listing}");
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
    fn cluster_follows_the_env_the_config_and_the_cwd() {
        let dir = tempfile::TempDir::new().expect("tmp");
        let root = dir.path();
        let plain = write_json(root, "plain.json", "{}");
        let on = write_json(root, "on.json", r#"{"skills":{"cluster":true}}"#);
        let lab = write_json(root, "lab.json", r#"{"skills":{"clusterPaths":["/srv/lab"]}}"#);
        let at = |cfg: &Path, vars: &[(&str, &str)]| {
            let mut all = vec![("SPIDAIR_CONFIG".to_owned(), cfg.display().to_string())];
            all.extend(vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
            Env::fixed(all)
        };
        assert!(!cluster(&at(&plain, &[]), Path::new("/tmp")));
        assert!(cluster(
            &at(&plain, &[("SPIDAIR_SKILLS", "cluster")]),
            Path::new("/tmp")
        ));
        assert!(cluster(&at(&on, &[]), Path::new("/tmp")));
        assert!(
            !cluster(&at(&plain, &[]), Path::new("/home/user/ops-folder12/deep")),
            "no folder is a cluster folder unless the config names it"
        );
        assert!(cluster(&at(&lab, &[]), Path::new("/srv/lab/x")));
        assert!(cluster(&at(&lab, &[]), Path::new("/srv/lab")));
        assert!(
            !cluster(&at(&lab, &[]), Path::new("/srv/labs")),
            "a sibling is not inside"
        );
    }

    /// Only the skill that is in the history already is skipped: another one injected earlier does not stop it.
    #[test]
    fn a_skill_is_injected_after_another_one_was() {
        let fx = Fixture::new();
        let runs = Skills::for_run(&fx.with_injection(), &fx.cwd, Some(fx.root()), &fx.control());
        let runs = runs.expect("on");
        let earlier = runs.message_for("Knitting wool scarves", &[]).expect("a match");
        let Some(Message::Custom(next)) = runs.message_for(USER, &[earlier]) else {
            panic!("the second skill is injected too");
        };
        assert_eq!(skill_of(next.details.as_ref()), Some("user-skill"));
    }

    /// A compaction that answers `yes` to both questions the agent asks about when to compact.
    struct Answers {
        yes: bool,
    }

    impl Compaction for Answers {
        fn threshold(&self, _model: &Model) -> Option<u64> {
            None
        }

        fn recovers_overflow(&self) -> bool {
            self.yes
        }

        fn checks_each_response(&self) -> bool {
            self.yes
        }

        fn compact<'a>(&'a self, _: &'a [Message], _: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
            Box::pin(async { Err(spidair_types::Error::Aborted) })
        }
    }

    /// Rebuilding the listing after a compaction does not change when the agent compacts.
    #[test]
    fn the_refresh_of_the_listing_keeps_the_compactions_own_rules() {
        let fx = Fixture::new();
        for yes in [true, false] {
            let wrapped = after_compaction(Arc::new(Answers { yes }), fx.control());
            assert_eq!(wrapped.recovers_overflow(), yes);
            assert_eq!(wrapped.checks_each_response(), yes);
        }
    }

    #[test]
    fn the_message_is_hidden_and_skipped_when_the_skill_is_already_in_the_history() {
        let fx = Fixture::new();
        let env = fx.with_injection();
        let runs = Skills::for_run(&env, &fx.cwd, Some(fx.root()), &fx.control()).expect("on");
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
