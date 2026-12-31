//! The host side of `/skills`: the rows the popup shows, the switches it sets, the shop refresh and the install. The
//! panel asks for each through an [`AppCommand`] and gets a [`SkillsData`] back (`UiRequest::SetSkills`).
//!
//! The switches live in one [`Control`] shared with the system prompt and the injection (see `skills.rs`), so a change
//! here is what the next prompt, injection or compaction reads. The shop reads the index under the agent dir and never
//! fetches on its own: only `refresh` (the panel's `ctrl+r`) does, on a thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use spidair::config::Env;
use spidair_skills::store::{self, SOURCES, ShopSkill, install::install, source_named};
use spidair_skills::{Control, load_skills};
use spidair_tui::app::{AppCommand, UiRequest};
use spidair_tui::overlay::skills::{ShopRow, SkillRow, SkillScope, SkillsData};
use spidair_types::ids::now_iso;
use tokio::sync::mpsc::UnboundedSender;

use crate::skills;

/// What the `/skills` host needs: the switches, and where the skills, the state and the store are.
#[derive(Clone)]
pub(crate) struct SkillsHost {
    control: Arc<Control>,
    env: Env,
    agent_dir: PathBuf,
    root: Option<PathBuf>,
    /// Set while a refresh runs: a second one is refused (two would fetch the same clones at once).
    refreshing: Arc<AtomicBool>,
}

impl SkillsHost {
    /// The host for a run: `control` is the run's switches, `root` the package root ([`skills::current_root`]).
    pub(crate) fn new(env: &Env, agent_dir: &Path, root: Option<PathBuf>, control: Arc<Control>) -> Self {
        Self {
            control,
            env: env.clone(),
            agent_dir: agent_dir.to_path_buf(),
            root,
            refreshing: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The popup's data for a run in `cwd`, with `notice` shown on it.
    pub(crate) fn data(&self, cwd: &Path, notice: Option<String>) -> SkillsData {
        let user = skills::user_dir(&self.env);
        let found = load_skills(&skills::skill_dirs(&self.env, cwd, self.root.as_deref()));
        let rows = found
            .iter()
            .map(|skill| SkillRow {
                name: skill.name.clone(),
                description: skill.description.clone(),
                source: if skill.path.starts_with(&user) {
                    "user"
                } else {
                    "shipped"
                }
                .to_owned(),
                user_only: skill.user_only(),
                session: self.control.session_switch(&skill.name),
                default: self.control.default_switch(&skill.name),
                on: self.control.effective(&skill.name),
                listed: self.control.listed(&skill.name),
            })
            .collect();
        let (index, index_notice) = match store::read_index(&store::store_dir(&self.agent_dir)) {
            Ok(index) => (index, None),
            Err(why) => (
                store::Index::default(),
                Some(format!("the shop index is unreadable: {why}")),
            ),
        };
        let shop = index
            .skills
            .iter()
            .map(|s| ShopRow {
                id: s.id(),
                name: s.name.clone(),
                description: s.description.clone(),
                source: s.source.clone(),
                license: s.license.clone(),
                files: s.files.clone(),
                installed: user.join(&s.name).exists(),
            })
            .collect();
        SkillsData {
            rows,
            shop,
            fetched: index.fetched,
            notice: notice
                .or(index_notice)
                .or_else(|| self.control.state_notice().map(str::to_owned)),
            refreshing: false,
            injection: skills::enabled(&self.env),
        }
    }

    /// Sets one switch and returns the popup's data with what was set.
    pub(crate) fn set(&self, cwd: &Path, name: &str, scope: SkillScope, on: bool) -> SkillsData {
        let state = if on { "on" } else { "off" };
        let notice = match scope {
            SkillScope::Session => {
                self.control.set_session(name, on);
                format!("{name} is {state} for this session.")
            }
            SkillScope::Default => match self.control.set_default(name, on) {
                Ok(()) => format!("{name} is {state} by default."),
                Err(why) => format!("{name} is {state} for this session; the default was not saved: {why}"),
            },
        };
        self.data(cwd, Some(notice))
    }

    /// Copies one shop entry into the user skills folder and returns the popup's data with the result.
    pub(crate) fn install(&self, cwd: &Path, id: &str) -> SkillsData {
        let notice = match self.install_entry(id) {
            Ok(name) => format!("Installed {name}. It joins the system prompt's listing at the next compaction."),
            Err(why) => why,
        };
        self.data(cwd, Some(notice))
    }

    fn install_entry(&self, id: &str) -> Result<String, String> {
        let store = store::store_dir(&self.agent_dir);
        let index = store::read_index(&store).map_err(|why| format!("the shop index is unreadable: {why}"))?;
        let skill: &ShopSkill = index
            .skills
            .iter()
            .find(|s| s.id() == id)
            .ok_or_else(|| format!("{id} is not in the index: refresh it (ctrl+r)"))?;
        if source_named(&skill.source).is_none() {
            return Err(format!("{} is not a source the shop reads", skill.source));
        }
        let clone = store::clone_dir(&store, &skill.source);
        let head = store::head_commit(&clone)?;
        install(skill, &clone, &head, &skills::user_dir(&self.env), &now_iso())?;
        Ok(skill.name.clone())
    }

    /// Fetches the shop index on a thread. The panel gets a `refreshing` answer first and the result when it is done. A
    /// refresh that is already running is not started again: the answer says so.
    pub(crate) fn refresh(&self, cwd: PathBuf, ui: UnboundedSender<UiRequest>) {
        if self.refreshing.swap(true, Ordering::SeqCst) {
            let data = self.data(&cwd, Some("a refresh of the shop index is already running".to_owned()));
            ui.send(UiRequest::SetSkills(Box::new(data))).ok();
            return;
        }
        let mut busy = self.data(&cwd, None);
        busy.refreshing = true;
        ui.send(UiRequest::SetSkills(Box::new(busy))).ok();
        let host = self.clone();
        std::thread::spawn(move || {
            let _running = RefreshRunning(Arc::clone(&host.refreshing));
            let notice = match store::refresh(&store::store_dir(&host.agent_dir), SOURCES, &now_iso()) {
                Ok(report) if report.failed.is_empty() => "The shop index is refreshed.".to_owned(),
                Ok(report) => {
                    let failed: Vec<String> = report
                        .failed
                        .iter()
                        .map(|(repo, why)| format!("{repo}: {why}"))
                        .collect();
                    format!("Some sources did not refresh: {}", failed.join("; "))
                }
                Err(why) => format!("The shop index was not written: {why}"),
            };
            ui.send(UiRequest::SetSkills(Box::new(host.data(&cwd, Some(notice)))))
                .ok();
        });
    }
}

/// Clears the refresh flag when the refresh ends, also when it panics.
struct RefreshRunning(Arc<AtomicBool>);

impl Drop for RefreshRunning {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// The host's answer to a `/skills` command. The refresh is the only one that leaves the thread it runs on.
pub(crate) fn command(host: &SkillsHost, cwd: &Path, ui: &UnboundedSender<UiRequest>, command: &AppCommand) {
    let data = match command {
        AppCommand::SkillsData => host.data(cwd, None),
        AppCommand::SkillsSet { name, scope, on } => host.set(cwd, name, *scope, *on),
        AppCommand::SkillsInstall { id } => host.install(cwd, id),
        AppCommand::SkillsRefresh => return host.refresh(cwd.to_path_buf(), ui.clone()),
        _ => return,
    };
    ui.send(UiRequest::SetSkills(Box::new(data))).ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PDF: &str = "---\nname: pdf\ndescription: Read and write PDF files.\ntriggers: [\"Read and write PDF files.\"]\n---\nBody.\n";
    const PROMPT: &str = "Read and write PDF files.";

    /// A home with one user skill, an agent dir and a shipped package root with one skill. Injection is off (no
    /// settings name it) unless [`Fixture::injecting`] is used.
    struct Fixture {
        dir: tempfile::TempDir,
        host: SkillsHost,
        cwd: PathBuf,
        home: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::TempDir::new().expect("tmp");
            let home = dir.path().join("home");
            let agent = dir.path().join("agent");
            let root = dir.path().join("pkg");
            let cwd = dir.path().join("work");
            fs::create_dir_all(&cwd).expect("cwd");
            fs::create_dir_all(&agent).expect("agent");
            fs::create_dir_all(root.join("skills/tdd")).expect("shipped");
            fs::write(
                root.join("skills/tdd/SKILL.md"),
                "---\nname: tdd\ndescription: Test first.\n---\nBody.\n",
            )
            .expect("write");
            // Unrelated skills, so one matching skill clears the BM25 threshold (as in `skills.rs`'s fixture).
            for topic in [
                "gardening tomatoes basil",
                "baking sourdough bread",
                "knitting wool scarves",
                "chess openings tactics",
            ] {
                let name = topic.split(' ').next().unwrap_or("x");
                let folder = root.join("skills").join(format!("filler-{name}"));
                fs::create_dir_all(&folder).expect("filler");
                fs::write(
                    folder.join("SKILL.md"),
                    format!("---\nname: filler-{name}\ndescription: Notes on {topic}.\n---\nBody.\n"),
                )
                .expect("write");
            }
            fs::create_dir_all(home.join(".config/spidair/skills/pdf")).expect("user");
            fs::write(home.join(".config/spidair/skills/pdf/SKILL.md"), PDF).expect("write");
            let env = Env::fixed(vec![("HOME", home.display().to_string())]);
            let control = Arc::new(Control::open(&agent));
            let host = SkillsHost::new(&env, &agent, Some(root), control);
            Self { dir, host, cwd, home }
        }

        /// The same host with `skillInject.enabled` on (the injection replaces the listing).
        fn injecting(&self) -> Env {
            let settings = self.dir.path().join("user.json");
            fs::write(&settings, r#"{"skillInject":{"enabled":true}}"#).expect("settings");
            Env::fixed(vec![
                ("HOME", self.home.display().to_string()),
                ("SPIDAIR_USER_SETTINGS", settings.display().to_string()),
            ])
        }

        fn env(&self) -> &Env {
            &self.host.env
        }

        fn root(&self) -> Option<&Path> {
            self.host.root.as_deref()
        }

        /// Whether the injection for [`PROMPT`] carries a skill, with the switches `control`.
        fn injects(&self, env: &Env, control: &Arc<Control>) -> bool {
            skills::Skills::for_run(env, &self.cwd, self.root(), control)
                .and_then(|s| s.message_for(PROMPT, &[]))
                .is_some()
        }

        fn row<'a>(data: &'a SkillsData, name: &str) -> &'a SkillRow {
            data.rows.iter().find(|r| r.name == name).expect("a row")
        }
    }

    #[test]
    fn the_popup_lists_the_user_and_shipped_skills_with_their_switches() {
        let fx = Fixture::new();
        let data = fx.host.data(&fx.cwd, None);
        assert_eq!(Fixture::row(&data, "pdf").source, "user");
        assert_eq!(Fixture::row(&data, "tdd").source, "shipped");
        assert!(Fixture::row(&data, "pdf").on && Fixture::row(&data, "pdf").session.is_none());
        assert!(
            data.shop.is_empty() && data.fetched.is_empty(),
            "no index is fetched yet"
        );
    }

    #[test]
    fn toggling_a_skill_changes_what_is_loaded_and_the_setting() {
        let fx = Fixture::new();
        let env = fx.injecting();
        let control = fx.host.control.clone();
        assert!(fx.injects(&env, &control), "on: the matching skill is injected");

        // The session switch: off for this session, the default untouched, the injection changes at once.
        let data = fx.host.set(&fx.cwd, "pdf", SkillScope::Session, false);
        assert!(!Fixture::row(&data, "pdf").on);
        assert_eq!(Fixture::row(&data, "pdf").session, Some(false));
        assert_eq!(Fixture::row(&data, "pdf").default, None);
        assert_eq!(data.notice.as_deref(), Some("pdf is off for this session."));
        assert!(!fx.injects(&env, &control), "off: the next injection does not carry it");

        // The default switch: written to the state file, read by the next session.
        let data = fx.host.set(&fx.cwd, "pdf", SkillScope::Default, false);
        assert_eq!(Fixture::row(&data, "pdf").default, Some(false));
        assert!(fx.dir.path().join("agent/skills-state.json").is_file());
        let next = Arc::new(Control::open(&fx.host.agent_dir));
        assert!(!next.effective("pdf"), "a new session reads the default");
        assert!(!fx.injects(&env, &next));
    }

    #[test]
    fn a_listing_switch_reaches_the_prompt_only_when_it_is_rebuilt() {
        let fx = Fixture::new();
        let env = fx.env().clone();
        let control = fx.host.control.clone();
        let listed =
            |control: &Control| skills::prompt_listing(&env, &fx.cwd, fx.root(), control, false).unwrap_or_default();
        let before = listed(&control);
        assert!(before.contains("<name>pdf</name>"), "the listing starts with pdf");

        // Turned off now: the prompt built before still lists it, and the panel says so.
        fx.host.set(&fx.cwd, "pdf", SkillScope::Session, false);
        assert!(!control.take_refresh(), "a switch asks for no rebuild by itself");
        let data = fx.host.data(&fx.cwd, None);
        assert!(control.listed("pdf") && !Fixture::row(&data, "pdf").on);
        assert!(
            before.contains("<name>pdf</name>"),
            "the prompt built before still lists it"
        );

        // A compaction asks for the rebuild; the next prompt start rebuilds the listing without pdf.
        control.request_refresh();
        assert!(control.take_refresh(), "the prompt start sees the request");
        let rebuilt = listed(&control);
        assert!(!rebuilt.contains("<name>pdf</name>"), "{rebuilt}");
        assert!(rebuilt.contains("<name>tdd</name>"), "the others stay: {rebuilt}");
        assert!(!control.listed("pdf") && control.listed("tdd"));
        let data = fx.host.data(&fx.cwd, None);
        assert!(
            !Fixture::row(&data, "pdf").listed,
            "the panel now shows it as not listed"
        );
    }

    #[test]
    fn an_install_copies_the_indexed_skill_and_refuses_a_stale_clone() {
        let fx = Fixture::new();
        let store = store::store_dir(&fx.host.agent_dir);
        let clone = store::clone_dir(&store, "anthropics/skills");
        fs::create_dir_all(clone.join("skills/docx")).expect("clone");
        fs::write(
            clone.join("skills/docx/SKILL.md"),
            "---\nname: docx\ndescription: Word files.\n---\nBody.\n",
        )
        .expect("write");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args([
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "user.name=spidair test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .current_dir(&clone)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "skills"]);
        let head = git(&["rev-parse", "HEAD"]);
        let install_indexed_at = |commit: &str| {
            let index = store::Index {
                fetched: "2026-12-21T10:00:00Z".into(),
                skills: vec![ShopSkill {
                    source: "anthropics/skills".into(),
                    commit: commit.into(),
                    path: "skills/docx".into(),
                    name: "docx".into(),
                    description: "Word files.".into(),
                    license: "Apache-2.0".into(),
                    files: vec!["SKILL.md".into()],
                }],
            };
            store::write_index(&store, &index).expect("index");
            fx.host
                .install(&fx.cwd, "anthropics/skills#skills/docx")
                .notice
                .expect("a note")
        };
        let installed = skills::user_dir(fx.env()).join("docx/SKILL.md");

        assert_eq!(
            install_indexed_at("not-the-head"),
            "the index is older than the clone: refresh the index (ctrl+r) first"
        );
        assert!(!installed.exists(), "nothing is installed");

        assert_eq!(
            install_indexed_at(&head),
            "Installed docx. It joins the system prompt's listing at the next compaction."
        );
        assert_eq!(
            fs::read_to_string(&installed).expect("the installed skill"),
            "---\nname: docx\ndescription: Word files.\n---\nBody.\n"
        );
    }

    #[test]
    fn a_refresh_is_refused_while_another_runs() {
        let fx = Fixture::new();
        fx.host.refreshing.store(true, Ordering::SeqCst);
        let (ui, mut answers) = tokio::sync::mpsc::unbounded_channel();
        fx.host.refresh(fx.cwd.clone(), ui);
        let Ok(UiRequest::SetSkills(data)) = answers.try_recv() else {
            panic!("one answer, with the data");
        };
        assert!(
            data.notice.as_deref().is_some_and(|n| n.contains("already running")),
            "{data:?}"
        );
        assert!(answers.try_recv().is_err(), "no refresh thread was started");
    }

    #[test]
    fn the_popup_says_whether_injection_is_on() {
        let fx = Fixture::new();
        assert!(!fx.host.data(&fx.cwd, None).injection);
        let host = SkillsHost::new(
            &fx.injecting(),
            &fx.host.agent_dir,
            fx.root().map(Path::to_path_buf),
            fx.host.control.clone(),
        );
        assert!(host.data(&fx.cwd, None).injection);
    }
}
