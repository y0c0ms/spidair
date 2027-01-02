//! Slash commands (Pi's built-in `/name` commands): the table, parsing and dispatch.
//!
//! A command is one file in this module (its name, one-line description, argument hint and handler, see
//! `quit.rs`) plus two lines: a `mod` line and a row in [`TABLE`]. The handler gets the text after the name and the
//! host's [`CommandData`], and answers with a [`CommandOutcome`]. The completion list under the editor is in
//! [`complete`].

mod afk;
mod auto_compact;
mod bug;
mod changelog;
pub mod choices;
mod clone;
mod compact;
pub mod complete;
mod copy;
mod edit;
mod export;
mod fork;
mod hotkeys;
mod import;
mod import_providers;
mod inline;
mod login;
mod logout;
mod loop_mode;
mod mcp;
mod model;
mod new;
mod plan;
mod quit;
mod reload;
mod rename;
mod restart;
mod resume;
mod revert;
mod rewind;
mod session;
mod settings;
mod share;
mod shell;
mod skills;
mod swarm;
mod thinking;
mod todo;
mod tree;
mod trust;
mod update;
mod usage;

pub use inline::{runnable_range, unescape};
pub use resume::{preview, session_label};
pub use shell::{ShellLine, shell_line};
pub use swarm::SwarmMode;

use crate::app::AppCommand;
use crate::settings::SettingRow;
use spidair_types::ThinkingLevel;

/// The commands, in the order Pi's completion list shows them when the name is empty (Pi's own commands first, in
/// Pi's order; the rest after). `/leads` is `/swarm` under a second name: the table has no aliases, so it is a row of
/// its own with the same handler.
pub const TABLE: &[Command] = &[
    settings::COMMAND,
    model::COMMAND,
    thinking::COMMAND,
    export::COMMAND,
    import::COMMAND,
    import_providers::COMMAND,
    mcp::COMMAND,
    share::COMMAND,
    bug::COMMAND,
    copy::COMMAND,
    rename::COMMAND,
    session::COMMAND,
    changelog::COMMAND,
    hotkeys::COMMAND,
    fork::COMMAND,
    clone::COMMAND,
    trust::COMMAND,
    login::COMMAND,
    logout::COMMAND,
    reload::COMMAND,
    restart::COMMAND,
    quit::COMMAND,
    swarm::COMMAND,
    swarm::LEADS,
    usage::COMMAND,
    update::COMMAND,
    new::COMMAND,
    resume::COMMAND,
    skills::COMMAND,
    tree::COMMAND,
    revert::COMMAND,
    compact::COMMAND,
    rewind::COMMAND,
    todo::COMMAND,
    afk::COMMAND,
    auto_compact::COMMAND,
    plan::COMMAND,
    loop_mode::COMMAND,
    edit::COMMAND,
];

/// The commands that take nothing after their name. As in Pi, such a line that goes on is a sentence for the model:
/// `/share the plan with Ana` uploads nothing. `/usage` and `/rewind` ignore what follows on purpose.
pub(crate) const NAME_ONLY: &[&str] = &[
    "changelog",
    "clone",
    "copy",
    "fork",
    "hotkeys",
    "import",
    "import-providers",
    "mcp",
    "new",
    "quit",
    "reload",
    "revert",
    "session",
    "settings",
    "share",
    "skills",
    "tree",
    "trust",
];

/// A slash command: `/rename` plus its arguments.
#[derive(Debug, Clone, Copy)]
pub struct Command {
    /// The name after the slash (`quit` for `/quit`).
    pub name: &'static str,
    /// One line shown in the completion list.
    pub description: &'static str,
    /// Shown before the description in the list, e.g. `<level>`.
    pub argument_hint: Option<&'static str>,
    /// Runs inline too: a `/rename` token in the middle of a prompt runs it with the rest of the prompt as its
    /// argument (see [`inline`]). False for the commands that replace the session or quit, and for those that take a
    /// value rather than a prompt; they run only as the whole line.
    pub inline: bool,
    /// Runs the command: the trimmed text after the name, and the host's data.
    pub run: fn(args: &str, data: &CommandData) -> CommandOutcome,
}

impl Command {
    /// The description as the completion list shows it: `<hint> — description` when there is a hint.
    pub fn summary(&self) -> String {
        match self.argument_hint {
            Some(hint) => format!("{hint} — {}", self.description),
            None => self.description.to_owned(),
        }
    }
}

/// What a command does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandOutcome {
    /// Sent to the host (the app's [`AppCommand`] channel).
    Send(AppCommand),
    /// Shown as an info notification.
    Notice(String),
    /// Toggles plan mode in the app (`/plan`).
    TogglePlan,
    /// Opens an overlay panel over the chat (see [`crate::overlay`]); its keys go to it until it closes.
    Overlay(Box<crate::overlay::Overlay>),
    /// Opens a select dialog; the chosen item's command is sent to the host.
    Pick {
        /// Title line of the dialog.
        title: String,
        /// The choices, in order.
        items: Vec<PickItem>,
    },
}

/// One choice of a [`CommandOutcome::Pick`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickItem {
    /// What is listed and filtered on.
    pub label: String,
    /// Shown dimmed after the label.
    pub detail: Option<String>,
    /// Sent to the host when this item is chosen.
    pub command: AppCommand,
}

/// What the host knows and the commands show. The host fills it with `UiRequest::SetCommandData`; it starts empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandData {
    /// Models to choose from (`/model`): every signed-in model, the session's scope first.
    pub models: Vec<ModelInfo>,
    /// The models Ctrl+P walks: the session's scope only, in scope order. Empty means "no scope": every model.
    pub cycle_models: Vec<ModelInfo>,
    /// The model in use.
    pub current_model: Option<ModelInfo>,
    /// The thinking level in use (`/thinking`), e.g. `medium`.
    pub thinking: Option<String>,
    /// The favourite models, `provider/id` (Alt+S in `/model`); shown with a ★ in the panel.
    pub favorites: Vec<String>,
    /// The levels the current model supports, lowest first (`/thinking`).
    pub thinking_levels: Vec<ThinkingLevel>,
    /// The session's swarm mode is Leads (`/swarm`); false is Simple.
    pub leads_mode: bool,
    /// The labels of the `/login` entries that are signed in (the panel's marker; see
    /// [`crate::overlay::login_list`]).
    pub login_signed_in: Vec<String>,
    /// The names of the configured external provider processes (`/login` lists them after the base entries).
    pub login_external: Vec<String>,
    /// The settings `/settings` shows, in the panel's order, with the values the host read from settings.json.
    pub settings: Vec<SettingRow>,
    /// The sources that failed in the last `/model` refresh, as `source: reason` (`openai: 401`); shown under the
    /// panel's list until the next refresh answers.
    pub provider_errors: Vec<String>,
    /// Which sources the catalogue came from, one line (`models.dev: fetched now (opencode-go 45, opencode 146)`):
    /// shown under the panel's list, so "nothing is new" reads differently from "the fetch failed".
    pub model_sources: Vec<String>,
}

/// The answer to a `/model` panel refresh (ctrl+r): the models the catalogue has now, and one error per source that
/// failed. The app replaces the panel's list with it and keeps the highlighted model when it survives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelRefresh {
    /// Which refresh produced this (`spidair_rpc::Refresh::generation`): two of them may answer in either order, and
    /// the app keeps the newer one's list.
    pub generation: u64,
    /// The models to show.
    pub models: Vec<ModelInfo>,
    /// `source: reason` per source that failed; empty when every source answered.
    pub errors: Vec<String>,
    /// Which sources answered (`models.dev: fetched now (opencode-go 45, opencode 146)`), one line each.
    pub sources: Vec<String>,
}

/// A model: its provider, its id, its name and what the `/model` panel shows about it. The zero values mean unknown,
/// as the catalog has them (a zero window reads `? ctx`, zero prices read `price unknown`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per fact the panel shows about a model (thinking, images, external, subagent, stale)"
)]
pub struct ModelInfo {
    /// Provider name, e.g. `anthropic`.
    pub provider: String,
    /// Model id, e.g. `claude-sonnet-4`.
    pub id: String,
    /// Display name.
    pub label: String,
    /// Context window in tokens; 0 when unknown.
    pub context_window: u64,
    /// Output token limit; 0 when unknown.
    pub max_output: u64,
    /// The model can reason (thinking).
    pub reasoning: bool,
    /// The model accepts images.
    pub vision: bool,
    /// Input price in millionths of a dollar per million tokens (`$3` is `3_000_000`); 0 when unknown.
    pub input_price: u64,
    /// Output price, as `input_price`.
    pub output_price: u64,
    /// The model comes from an external provider process (the `/model` panel marks it).
    pub external: bool,
    /// The model's `subagent` mark: only `Some(true)` (`[sub]` in the panel) lets it run a subagent; `None` and
    /// `Some(false)` do not, and the panel shows them the same way, with no mark (see
    /// [`ModelInfo::subagent_capable`](Self::subagent_capable)).
    pub subagent: Option<bool>,
    /// The remote catalog (models.dev) no longer lists the model: the catalogue keeps it and the panel marks it
    /// `[stale]`. A model the user's `models.json` names or overrides is never marked.
    pub stale: bool,
}

impl ModelInfo {
    /// True when the model may run a subagent: only a model marked `subagent: true` may (the one rule of
    /// [`spidair_types::subagent_may_run`], which the `subagent` tool reads too).
    pub fn subagent_capable(&self) -> bool {
        spidair_types::subagent_may_run(self, None)
    }
}

/// The panel's [`ModelInfo`] as the subagent rule sees it: the same flag and the same `provider/id` the host's model
/// carries, so the picker's offer and the tool's accepted set come from one function.
impl spidair_types::SubagentModel for ModelInfo {
    fn subagent_flag(&self) -> Option<bool> {
        self.subagent
    }

    fn subagent_key(&self) -> (&str, &str) {
        (&self.provider, &self.id)
    }
}

/// The command a line runs from its start, with its arguments: `/rename args` where `name` is in [`TABLE`]. Anything
/// else (no slash, or an unknown name) is `None`; [`dispatch`] then looks for an inline command.
pub fn parse(line: &str) -> Option<(&'static Command, &str)> {
    let rest = line.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let command = TABLE.iter().find(|c| c.name == name)?;
    let args = args.trim();
    // Like any unknown command, it is then a prompt.
    if !args.is_empty() && NAME_ONLY.contains(&command.name) {
        return None;
    }
    Some((command, args))
}

/// Parses and runs a submitted line: its leading command, else its first inline command (with the rest of the line
/// as the argument). `None` when the line runs no command; it is then a prompt for the agent.
pub fn dispatch(line: &str, data: &CommandData) -> Option<CommandOutcome> {
    dispatch_line(line, data, true)
}

/// [`dispatch`] for a line the operator submitted. An inline `/afk` runs only when the line was typed on one line
/// (`typed_single_line`): pasted text and multi-line submissions are prompts, so a log or a note that holds `/afk`
/// cannot turn away mode on. A leading `/afk` runs either way.
pub fn dispatch_submitted(line: &str, data: &CommandData, typed_single_line: bool) -> Option<CommandOutcome> {
    dispatch_line(line, data, typed_single_line)
}

fn dispatch_line(line: &str, data: &CommandData, inline_afk: bool) -> Option<CommandOutcome> {
    if let Some((command, args)) = parse(line) {
        return Some((command.run)(args, data));
    }
    let moved = inline::inline_line(line)?;
    let (command, args) = parse(&moved)?;
    if command.name == afk::COMMAND.name {
        return inline_afk.then(|| CommandOutcome::Send(AppCommand::AfkInline(args.to_owned())));
    }
    Some((command.run)(args, data))
}

/// The prompt a `/plan` line carries: the rest of the line, sent after plan mode is turned on. The `/plan` leads the line
/// or sits inside it. `None` for any other line, and for a bare `/plan` (it only toggles).
pub fn plan_prompt(line: &str) -> Option<String> {
    let moved;
    let (command, args) = if let Some(leading) = parse(line) {
        leading
    } else {
        moved = inline::inline_line(line)?;
        parse(&moved)?
    };
    (command.name == plan::COMMAND.name && !args.is_empty()).then(|| args.to_owned())
}

/// True when the inline command `line` would run came in with one of `pastes`: pasted text is prompt text, so a log or a
/// note that holds `/loop` or `/plan` starts neither. A leading command runs either way.
pub fn inline_from_paste(line: &str, pastes: &[String]) -> bool {
    parse(line).is_none()
        && inline::inline_token(line)
            .is_some_and(|token| pastes.iter().any(|paste| inline::holds(paste, token.command.name)))
}

/// True when `word` is the name of a slash command (`rename` for `/rename`).
pub fn is_command_name(word: &str) -> bool {
    TABLE.iter().any(|c| c.name == word)
}

/// True when some command name starts with `word` (`re` for `/rename`): a line that begins `/word` may still name one.
pub fn is_command_name_prefix(word: &str) -> bool {
    TABLE.iter().any(|c| c.name.starts_with(word))
}

/// True when a line is a command or holds an inline one: the text [`dispatch`] would run, not a prompt.
pub fn is_command_line(line: &str) -> bool {
    line.trim_start().starts_with('/') || inline::inline_token(line).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_names_with_arguments() {
        let (cmd, args) = parse("/quit").unwrap();
        assert_eq!((cmd.name, args), ("quit", ""));
        let (cmd, args) = parse("/thinking   high  ").unwrap();
        assert_eq!((cmd.name, args), ("thinking", "high"));
    }

    #[test]
    fn quit_with_arguments_is_a_prompt_and_bare_quit_quits() {
        assert!(parse("/quit now").is_none());
        assert_eq!(parse("/quit ").map(|(c, a)| (c.name, a)), Some(("quit", "")));
        let data = CommandData::default();
        assert_eq!(dispatch("/quit now", &data), None);
    }

    #[test]
    fn new_names_parse_and_sit_in_pi_order() {
        // Pi's order (`BUILTIN_SLASH_COMMANDS`), restricted to the names this table has.
        let pi_order = [
            "settings", "export", "share", "copy", "rename", "session", "hotkeys", "fork", "clone", "login", "logout",
            "reload", "quit",
        ];
        let mut last = None;
        for name in pi_order {
            let line = format!("/{name}");
            let (cmd, args) = parse(&line).unwrap_or_else(|| panic!("{line} does not parse"));
            assert_eq!((cmd.name, args), (name, ""));
            let at = TABLE.iter().position(|c| c.name == name).expect("in TABLE");
            assert!(last.is_none_or(|l| l < at), "/{name} is out of Pi's order");
            last = Some(at);
        }
    }

    #[test]
    fn leaves_everything_else_to_the_agent() {
        assert!(parse("quit").is_none());
        assert!(parse("/").is_none());
        assert!(parse("/nope").is_none());
        assert!(parse("/quitter").is_none());
        assert!(parse(" /quit").is_none());
    }

    #[test]
    fn an_inline_plan_carries_the_rest_as_its_prompt() {
        let data = CommandData::default();
        assert_eq!(
            plan_prompt("use /plan fix the parser").as_deref(),
            Some("use fix the parser")
        );
        assert_eq!(
            plan_prompt("/plan fix it").as_deref(),
            Some("fix it"),
            "a leading /plan sends its text"
        );
        assert_eq!(plan_prompt(" /plan"), None, "a bare inline /plan has no prompt");
        assert_eq!(
            plan_prompt("use /loop x /plan y"),
            None,
            "the first inline command is /loop"
        );
        assert_eq!(dispatch("use /plan fix it", &data), Some(CommandOutcome::TogglePlan));
    }

    #[test]
    fn dispatch_runs_the_handler() {
        let data = CommandData::default();
        assert_eq!(dispatch("/quit", &data), Some(CommandOutcome::Send(AppCommand::Quit)));
        assert_eq!(dispatch("hello", &data), None);
    }

    #[test]
    fn summary_puts_the_hint_first() {
        let plain = Command {
            name: "x",
            description: "Does x",
            argument_hint: None,
            inline: false,
            run: |_, _| CommandOutcome::Notice(String::new()),
        };
        assert_eq!(plain.summary(), "Does x");
        let hinted = Command {
            argument_hint: Some("<level>"),
            ..plain
        };
        assert_eq!(hinted.summary(), "<level> — Does x");
    }

    #[test]
    fn table_names_are_unique_and_lowercase() {
        for (i, c) in TABLE.iter().enumerate() {
            assert!(
                !c.name.is_empty() && !c.name.contains(char::is_whitespace),
                "{}",
                c.name
            );
            assert!(TABLE[i + 1..].iter().all(|o| o.name != c.name), "duplicate {}", c.name);
        }
    }

    #[test]
    fn pick_offers_each_item_and_sends_the_chosen_command() {
        use crate::app::App;
        use crate::theme::Theme;
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        use std::time::Instant;

        let mut app = App::new(Theme::default());
        let now = Instant::now();
        let pick = CommandOutcome::Pick {
            title: "Choose".into(),
            items: vec![
                PickItem {
                    label: "first".into(),
                    detail: Some("one".into()),
                    command: AppCommand::Prompt("1".into()),
                },
                PickItem {
                    label: "second".into(),
                    detail: None,
                    command: AppCommand::Quit,
                },
            ],
        };
        assert_eq!(app.run_outcome(pick, now), None);
        assert_eq!(app.dialogs(), 1);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        assert_eq!(app.handle_terminal(key(KeyCode::Down), now), None);
        assert_eq!(app.handle_terminal(key(KeyCode::Enter), now), Some(AppCommand::Quit));
        assert!(app.should_quit(), "a chosen /quit ends the app");
        assert_eq!(app.dialogs(), 0);
    }

    #[test]
    fn pick_cancelled_sends_nothing() {
        use crate::app::App;
        use crate::theme::Theme;
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        use std::time::Instant;

        let mut app = App::new(Theme::default());
        let now = Instant::now();
        let pick = CommandOutcome::Pick {
            title: "Choose".into(),
            items: vec![PickItem {
                label: "only".into(),
                detail: None,
                command: AppCommand::Prompt("x".into()),
            }],
        };
        app.run_outcome(pick, now);
        let esc = Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(app.handle_terminal(esc, now), None);
        assert_eq!(app.dialogs(), 0);
    }

    #[test]
    fn notice_is_shown_and_sends_nothing() {
        use crate::app::App;
        use crate::theme::Theme;
        use std::time::Instant;

        let mut app = App::new(Theme::default());
        assert_eq!(
            app.run_outcome(CommandOutcome::Notice("hello there".into()), Instant::now()),
            None
        );
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 6)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buf = term.backend().buffer();
        let text: String = (0..6)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_owned())
            .collect();
        assert!(text.contains("hello there"), "{text}");
    }
}
