//! The skill, brief and checkpoint preparation of the user's prompts in the interactive run, as the line mode does it:
//! the plan wiring's system prompt first, a checkpoint turn, matching skill text as steering, and the workspace brief
//! on the first prompt of a conversation that has none.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use spidair::config::{Config, Env};
use spidair::rewind::Rewind;
use spidair_agent::Agent;
use spidair_brief::{add_brief, brief_enabled};
use spidair_skills::Control;
use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_types::Message;
use tokio::sync::mpsc::UnboundedSender;

use crate::prompt;
use crate::setup::BasePrompt;
use crate::skills::{self, Skills};
use crate::skills_host::SkillsHost;
use crate::wiring::Wiring;

/// The skill, brief and checkpoint preparation of the user's prompts, as the line mode does it.
#[derive(Default)]
pub(super) struct Prompts {
    /// The skills injected after matching prompts; None when skill injection is off.
    pub(super) skills: Option<Skills>,
    /// The workspace to brief the first prompt of a session on; `None` when the brief is off.
    pub(super) brief_root: Option<PathBuf>,
    /// Whether the conversation in place has its brief (given, or found in its history). Cleared when the
    /// conversation is replaced (`/new`, resume, tree, branches), which lets the history decide again.
    pub(super) briefed: bool,
    /// The session's checkpoints: each prompt starts a turn in them (the relay ends it).
    pub(super) rewind: Option<Arc<Rewind>>,
    /// Where a checkpoint error is shown; None in tests.
    pub(super) ui: Option<UnboundedSender<UiRequest>>,
    /// The hooks, plan mode and budget of the agent (None in tests): each prompt starts with the system prompt the
    /// plan mode asks for.
    pub(super) wiring: Option<Wiring>,
    /// What the welcome screen reads, to read it again after a session switch.
    pub(super) welcome: Option<crate::welcome_recent::Reads>,
    pub(super) base_prompt: String,
    /// The inputs the system prompt and the skills are rebuilt from when the run moves to another folder (None in tests).
    pub(super) base: Option<BasePrompt>,
    /// The folder the base prompt is built for: a compaction's rebuild uses it.
    pub(super) folder: PathBuf,
    /// The `/skills` host of the run (None in tests).
    pub(super) skills_host: Option<SkillsHost>,
}

impl Prompts {
    /// Gives the prompts the `/skills` host of the run.
    pub(super) fn with_skills_host(mut self, host: SkillsHost) -> Self {
        self.skills_host = Some(host);
        self
    }

    /// Gives the prompts the agent's plan wiring: each prompt starts with the system prompt plan mode asks for.
    pub(super) fn with_plan(mut self, wiring: Wiring, base_prompt: String, base: BasePrompt) -> Self {
        self.wiring = Some(wiring);
        self.base_prompt = base_prompt;
        self.base = Some(base);
        self
    }

    /// The run moved to `cwd` (see `Controls::enter_folder`): the brief names it, and the skills and the system prompt are
    /// the folder's.
    pub(super) fn follow_folder(&mut self, cwd: &Path) {
        self.folder = cwd.to_path_buf();
        if self.brief_root.is_some() {
            self.brief_root = Some(cwd.to_path_buf());
        }
        if let Some(base) = &self.base {
            self.skills = base.skills(cwd);
            self.base_prompt = base.text(cwd);
        }
    }

    /// The text the agent gets for `text`. Matching skill text is queued as steering first, so the run starts with the
    /// prompt and then the skill text (Node's after-prompt message).
    pub(super) fn prepare(&mut self, agent: &Agent, text: &str) -> String {
        // A compaction ran since the last prompt: the listing of the system prompt follows the skill switches now.
        if let Some(base) = &self.base
            && base.control().take_refresh()
        {
            self.base_prompt = base.text(&self.folder);
        }
        if let Some(wiring) = &self.wiring {
            wiring.prompt_starts(agent, &self.base_prompt);
        }
        if let Some(rewind) = &self.rewind
            && let Err(e) = rewind.begin_turn(text)
        {
            notify(self.ui.as_ref(), format!("checkpoints: {e}"));
        }
        if let Some(message) = self
            .skills
            .as_ref()
            .and_then(|s| s.message_for(text, &agent.messages()))
        {
            agent.steer(message);
        }
        let Some(root) = self.brief_root.as_deref().filter(|_| !self.briefed) else {
            return text.to_owned();
        };
        self.briefed = true;
        if agent.messages().iter().any(has_brief) {
            return text.to_owned();
        }
        add_brief(text, root, &self.base_prompt)
    }

    /// The conversation was replaced: the next prompt is briefed unless the new history already holds a brief.
    pub(super) fn conversation_replaced(&mut self) {
        self.briefed = false;
    }
}

/// Whether a user message carries a workspace block (appended after a blank line, see `add_brief`).
pub(crate) fn has_brief(message: &Message) -> bool {
    match message {
        Message::User(u) => u.content.text().contains("\n\n<workspace>"),
        _ => false,
    }
}

/// Shows an error on the screen (as a notice); without a screen the error is dropped.
fn notify(ui: Option<&UnboundedSender<UiRequest>>, text: String) {
    if let Some(ui) = ui {
        ui.send(UiRequest::Notify {
            text,
            level: Level::Error,
        })
        .ok();
    }
}

/// The skill, brief and checkpoint preparation of this run's prompts (the same as the line mode's).
pub(super) fn prompts_for(
    config: &Config,
    env: &Env,
    cwd: &Path,
    rewind: Option<Arc<Rewind>>,
    ui: UnboundedSender<UiRequest>,
    control: &Arc<Control>,
) -> Prompts {
    let brief = brief_enabled(config.profile().as_deref(), config.settings().workspace_brief.enabled);
    Prompts {
        skills: Skills::for_profile(
            env,
            cwd,
            skills::current_root(env).as_deref(),
            prompt::is_headless(config.profile().as_deref()),
            control,
        ),
        folder: cwd.to_path_buf(),
        brief_root: brief.then(|| cwd.to_path_buf()),
        briefed: false,
        rewind,
        ui: Some(ui),
        wiring: None,
        welcome: None,
        base_prompt: String::new(),
        base: None,
        skills_host: None,
    }
}
