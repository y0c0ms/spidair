//! The messages between the UI and its host: [`AppCommand`] (what the app asks of the agent or the host, read from
//! [`App::run`](crate::app::App::run)'s `out` channel), [`UiRequest`] (what the host asks of the UI) and [`Handover`] (the hand-over to
//! another build of the engine). The app re-exports them, so `crate::app::AppCommand` and its siblings stay.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use ratatui::text::Line;
use serde_json::{Value, json};
use spidair_ask::AskRequest;
use spidair_subagents::RunNode;
use spidair_todo::TodoState;
use spidair_types::{AgentEvent, ThinkingLevel};
use tokio::sync::oneshot;

use super::ApprovalId;
use super::user_shell::ShellUpdate;
use crate::boot::welcome_data::{Activity, Recent};
use crate::commands::{CommandData, SwarmMode};
use crate::footer::FooterData;
use crate::panel::browser_feed::BrowserRequest;
use crate::prompt_frame::icons::IconMode;
use crate::settings::SaveKey;
use crate::voice::VoiceCommand;
use crate::voice::strip::SpeechEvent;
use crate::widgets::{Level, Placement};

/// What the app asks of the agent (or the host): read from the `out` channel of [`App::run`](crate::app::App::run).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCommand {
    /// The voice panel asks the host for the helper's state change, mute or stop (see [`VoiceCommand`]).
    Voice(VoiceCommand),
    /// The quote of a page a spoken comment is to carry, `None` for none (see [`UiRequest::QuoteSpoken`]).
    SpokenQuote(Option<String>),
    /// Enter while idle: start a run with this prompt.
    Prompt(String),
    /// Enter while the agent runs: steer it (delivered after the current tool calls).
    Steer(String),
    /// Alt+Enter while the agent runs: queue for after the run.
    FollowUp(String),
    /// A message of a program (`spidair send`, or a line one typed into the pane): it reaches the agent as a prompt or a
    /// steer does, but it is not the operator's, so it does not end away mode.
    FromProgram(String),
    /// Alt+Up: the queued messages leave the queue and come back into the editor (the host answers with
    /// [`UiRequest::Dequeued`]).
    Dequeue,
    /// The run an agent-requested restart continues with: the engine's message, not the operator's (so it is not the
    /// operator's input for away mode or for a running command).
    Continuation(String),
    /// The messages a restart carried from the old engine's queues are in the agent's queues: start a run with the
    /// next queued batch when no run is active (the host adds this after a restart; the app never sends it).
    StartQueued,
    /// A `!command` line: the host runs the command in the run's folder as the user's own, and answers with
    /// [`UiRequest::UserShell`].
    Shell {
        /// The command, without the `!`.
        command: String,
        /// `!!command`: the model is not told of it.
        hidden: bool,
    },
    /// Esc while the user's own command runs: stops it.
    StopShell,
    /// Esc while the agent runs: interrupts the tool call it waits for (the run goes on).
    InterruptTools,
    /// Esc twice while the agent runs: stops the run.
    Abort,
    /// Esc while the run's request waits for a usage window or a refusal, or while a resume after a usage limit is planned:
    /// ends that wait only. When it has just ended by itself, nothing happens and the turn goes on.
    EndWait,
    /// Ctrl+C twice or Ctrl+D on an empty editor; [`App::run`](crate::app::App::run) returns right after sending it.
    Quit,
    /// `/model`: switch to this model of the host's catalogue, as the rpc `set_model` does.
    SetModel {
        /// Provider of the model.
        provider: String,
        /// Model id.
        model_id: String,
    },
    /// Enter in the `/model` panel's subagent list: the model subagents run on when neither the call nor the agent's
    /// `model:` names one (`subagents.defaultModel`). It takes effect at the next session, like `/swarm`; the chat's
    /// model is not touched.
    SetSubagentModel {
        /// Provider of the model.
        provider: String,
        /// Model id.
        model_id: String,
    },
    /// Ctrl+D or Alt+D in the `/model` panel: the highlighted model becomes (or stops being) a model a subagent may
    /// run on. The host saves the flag in `models.json` (`providers.<provider>.modelOverrides.<id>.subagent`), the
    /// file the registry already reads, and notices once; the panel stays open.
    SetSubagentCapability {
        /// Provider of the model.
        provider: String,
        /// Model id.
        model_id: String,
        /// The new capability: `true` lets a subagent run on the model, `false` refuses it.
        subagent: bool,
    },
    /// Ctrl+R in the `/model` panel: re-run the model sources (the discovery providers, `models.json` and
    /// models.dev) off the UI thread. The answer comes back as [`UiRequest::ModelsRefreshed`]; the panel shows
    /// `refreshing…` until then.
    RefreshModels,
    /// `/thinking`: set the thinking level (the host clamps it to the model).
    SetThinking(ThinkingLevel),
    /// `/swarm` and `/leads`: the subagent swarm mode.
    SetSwarm(SwarmMode),
    /// `/loop [count|duration] [--while|--until '<cmd>'] [prompt]`: loop mode in the host (also `/loop resume`,
    /// `/loop off`); the argument text is parsed there with `spidair_loop::parse`.
    Loop(String),
    /// `/fork`: fork the session from a previous user message.
    Fork,
    /// `/clone`: duplicate the session at the current position.
    Clone,
    /// `/rename <name>`: set the session's display name.
    Name(String),
    /// The Jobs tab's `x` on a background job, after its confirm: the job is cancelled.
    CancelJob(String),
    /// The Jobs tab's `x` on a subagent run, after its confirm: the run is stopped for good.
    StopRun(String),
    /// The Jobs tab's `r`: the text goes to the subagent run, as a reply when it waits for one, else as a steering
    /// message.
    ReplyRun {
        /// The run's id.
        id: String,
        /// The text the operator typed.
        text: String,
    },
    /// The Todo tab's answer to question `id` (its Needs you, see [`crate::panel::side::todo`]): the host records it and
    /// sends the answer to the agent as the operator's message.
    AnswerQuestion {
        /// The question's inbox id.
        id: String,
        /// The option picked, or the text written.
        answer: String,
    },
    /// The Todo tab's `d` on a question: the question `id` is dismissed.
    InboxDone(String),
    /// `/reload`: reload keybindings, extensions, skills, prompts, themes and context files.
    Reload,
    /// `/restart [path]`: hand the session over to a rebuilt engine binary (the argument is the candidate; empty is
    /// the binary this process was started from). The host preflights it, then the UI thread restores the terminal
    /// and runs it; the session resumes in the same terminal.
    Restart(String),
    /// A hand-over that could not start the new build (the `exec` failed): the error, and this engine is still running
    /// with the same session. The host shows it, records it for away's report, and wakes the agent while it is away.
    RestartFailed(String),
    /// `/session`: show the session's info and stats.
    SessionInfo,
    /// `/export [path]`: export the session; the argument is the output path, or empty for the default.
    Export(String),
    /// `/share`: share the session.
    Share,
    /// `/copy`: copy the last agent message to the clipboard.
    Copy,
    /// The Settings tab's save: the host writes `value` where `save` names (settings.json, web-search.json for a search
    /// provider, or the session for a Session row); the tab stays open and the change is at once in its rows.
    SaveSetting {
        /// Where the change is written.
        save: SaveKey,
        /// The new value.
        value: Value,
    },
    /// `/settings`: shows the Settings tab (the last side tab), expanded and with the keys. The UI does it itself; it
    /// never reaches the host.
    OpenSettingsTab,
    /// `/login <provider>`: configure provider authentication for one provider (bare `/login` opens the panel, which
    /// sends the provider it chose).
    Login(String),
    /// `/logout [provider]`: remove provider authentication; empty asks which provider.
    Logout(String),
    /// Open the editor's text in the external editor and take back what it saves.
    ExternalEditor,
    /// `/new`: a fresh session for this directory; the transcript and the conversation start over.
    NewSession,
    /// The welcome's Resume row: switch to the session of this folder with this id.
    Resume(String),
    /// `/resume`, Enter on a row: switch to the session file the row was read from. The path, not the id: a copied or
    /// imported file keeps its id, so two folders may hold the same one.
    ResumeFile(PathBuf),
    /// `/resume`: read the sessions (of this folder, of the machine) and sesync's, and send them back as
    /// [`UiRequest::SetResume`]. The panel asks as it opens.
    ResumeData,
    /// `/resume`, Ctrl+D on a row: delete the session with this id, whose transcript is `path` — that file, its
    /// checkpoints and its index. The path is the row's own file, so a copy of the session in another folder with the
    /// same id stays. The answer is [`UiRequest::ResumeDeleted`].
    DeleteSession {
        /// The session id.
        id: String,
        /// The transcript the row was read from.
        path: PathBuf,
    },
    /// `/resume`, Ctrl+R on a row: give the session at `path` (with this `id`) the name `name`, by appending a
    /// `session_info` entry to its file as `/name` does. The answer is [`UiRequest::ResumeRenamed`].
    RenameSession {
        /// The session id.
        id: String,
        /// The transcript the row was read from.
        path: PathBuf,
        /// The new name, trimmed and not empty.
        name: String,
    },
    /// `/resume`: the highlighted row's preview. The host reads the tail of `path` (for a sesync row, `tool` wrote it and
    /// the host reads its converted copy) and answers with [`UiRequest::SetResumePreview`].
    ResumePreview {
        /// The transcript the row was read from.
        path: PathBuf,
        /// The tool that wrote a sesync row's file; `None` for this store's own sessions.
        tool: Option<String>,
    },
    /// `/resume` sesync tab, Ctrl+D on a row: delete the other tool's session file at `path` (and the folder of the
    /// same name beside it, its subagent runs). The host deletes only a file sesync lists as an openable session. The
    /// answer is [`UiRequest::ResumeDeleted`].
    DeleteSesyncSession {
        /// The session file.
        path: PathBuf,
    },
    /// `/resume` on the sesync tab: copy the session file at `path` (written by `tool`) into spidair's store in
    /// spidair's format, then open it.
    ResumeImport {
        /// The session file sesync knows.
        path: PathBuf,
        /// The tool that wrote it (`spidair`, `pi`, `omp`, `claude`).
        tool: String,
    },
    /// `/edit [path]`: open this file in the edit view (the main area's pane) at `line`. The UI runs it and never sends
    /// it to the host. No path is the last file the pane showed, else the session's first changed file.
    OpenEditView {
        /// The file (`~` already expanded, relative to the session's cwd); `None` for the last file, else the first
        /// changed one.
        path: Option<PathBuf>,
        /// The line to put the cursor on (1-based), from `/edit src/main.rs:42`; `None` for the top of the file.
        line: Option<u32>,
    },
    /// `/tree`: ask the user which user message of this branch to return to (the host opens the choice).
    Tree,
    /// The choice of `/tree`: continue the conversation from just before this user message (by entry id).
    TreeTo(String),
    /// `/revert`: go back to before the newest user message of this branch and put its text back in the editor. The
    /// host aborts a running turn first; the files the agent changed are not restored (that is `/rewind`).
    Revert,
    /// `/compact`: compact the conversation now.
    Compact,
    /// `/rewind`: put the files back as they were before an earlier turn (the host shows the turns and the dialogs).
    Rewind,
    /// `/trust`: the project trust decision for this folder (the host shows the choice and saves it).
    Trust,
    /// Alt+S in the `/model` panel: the model becomes a favourite (`favorite`) or stops being one. The host saves the
    /// favourites and the Ctrl+P list; the panel stays open.
    SetFavorite {
        /// Provider of the model.
        provider: String,
        /// Model id.
        model_id: String,
        /// `true` to star the model, `false` to unstar it.
        favorite: bool,
    },
    /// `/changelog`: show the changelog entries.
    Changelog,
    /// `/bug [description]`: report a bug (the host asks what went wrong, and where the report goes). Empty when no
    /// description was given.
    Bug(String),
    /// `/todo [clear|collapse|expand]`: the argument after the name (trimmed); the host shows or clears the list.
    Todo(String),
    /// `/afk [note|off]`: the argument after the name (trimmed); the host's away extension turns away mode on or off
    /// (`away`'s `afk` command; Node's `/afk`).
    Afk(String),
    /// An inline `/afk` token in a typed single-line prompt: the same as [`AppCommand::Afk`], with the source the away
    /// record names (`inline-token`). The argument is the rest of the line.
    AfkInline(String),
    /// `/auto-compact [size|off|status]`: the argument after the name (trimmed); the host saves and shows the threshold.
    AutoCompact(String),
    /// `/usage`: the quotas and balances of the connected providers (the host fetches them and shows the report).
    Usage,
    /// `/update [check|rollback]`: the argument after the name (trimmed). The host checks for a newer signed release,
    /// shows it with its notes and, when confirmed, installs it under `~/.local/lib/spidair` (or rolls back).
    Update(String),
    /// A side panel divider drag ended: the panel's width in percent of the screen (see
    /// [`PanelSettings::width_pct`](crate::panel::settings::PanelSettings)). The host persists it as
    /// `panel.widthPct`; the app has already applied it for the rest of the session.
    SetPanelWidth(u16),
    /// The URL bar was used with no browser running: open the browser (the host's `browser_view open`) with this URL, the
    /// address the operator typed, already normalised. The view navigates to it on the stream's `hello`; a failed open is
    /// reported with `BrowserRequest::OpenFailed`.
    OpenBrowser(String),
    /// The operator closed the browser of the Browser tab: the host ends it (its tabs and sign-ins stay on disk).
    CloseBrowser,
    /// `/import-providers` panel: a step for the host (detect, read one harness, apply). The answer comes back as
    /// [`UiRequest::ImportProviders`].
    ImportProviders(crate::overlay::import::ImportRequest),
    /// `/skills`: read the session's skills and the shop index, and send them back as [`UiRequest::SetSkills`]. The
    /// panel asks as it opens.
    SkillsData,
    /// `/skills`: set one skill's switch, this session or the default. The answer is [`UiRequest::SetSkills`].
    SkillsSet {
        /// The skill's name.
        name: String,
        /// Which switch.
        scope: crate::overlay::skills::SkillScope,
        /// The new state.
        on: bool,
    },
    /// `/skills` shop: fetch the index again from its sources (on a thread). The answer is [`UiRequest::SetSkills`].
    SkillsRefresh,
    /// `/skills` shop: install the index entry with this id into the user skills folder. The answer is
    /// [`UiRequest::SetSkills`].
    SkillsInstall {
        /// The entry's id (`owner/repo#folder`).
        id: String,
    },
    /// `/mcp`: read the configured servers, their state, tools and last error, and send them back as
    /// [`UiRequest::SetMcp`]. The panel asks as it opens.
    McpData,
    /// `/mcp`, `e` on a server: turn it on or off for this session and in `mcp.json` (the host writes the flag). The
    /// answer is [`UiRequest::SetMcp`].
    McpSetEnabled {
        /// The server's name in `mcp.json`.
        server: String,
        /// `true` turns it on, `false` off.
        enabled: bool,
    },
    /// `/mcp`, `r` on a server: end its connection and list its tools again. The answer is [`UiRequest::SetMcp`].
    McpReconnect(String),
    /// `/mcp`, `l` on an HTTP server: confirm, then sign in in the browser and load its tools. The answer is
    /// [`UiRequest::SetMcp`].
    McpSignIn(String),
}

/// Extension UI calls (Pi's `ctx.ui`), sent to the app on the `ui` channel of [`App::run`](crate::app::App::run). Dialogs queue and show
/// one at a time in place of the editor; their answer goes back on `reply` (`None`/`false` when cancelled).
#[derive(Debug)]
pub enum UiRequest {
    /// A voice event from the helper (or the speech runtime): the panel shows it (see [`SpeechEvent`]).
    Voice(SpeechEvent),
    /// The host sent a spoken comment with this quote before it: the quote leaves the prompt.
    QuoteSpoken(String),
    /// What a hold-to-speak recording reports (see [`crate::voice::hold`]).
    Hold(crate::voice::hold::Report),
    /// Whether hold to speak can work here (a speech server is set): its button shows by the prompt.
    HoldReady(bool),
    /// Whether voice is configured (both endpoints set): the round button shows at the prompt's end even with voice off.
    VoiceConfigured(bool),
    /// A prompt-cache bust (the warning of cache-control): a warning notice that fades, and a warning line in the
    /// transcript that stays until it scrolls away, so the cost is not missed.
    CacheBust {
        /// The warning text.
        text: String,
    },
    /// A fact the operator must see once, such as a build behind main: a warning notice that fades, and a warning line in
    /// the transcript that stays until it scrolls away.
    Notice {
        /// The warning text.
        text: String,
    },
    /// `ui.notify(message, type)`.
    Notify {
        /// The message.
        text: String,
        /// Info, warning or error.
        level: Level,
    },
    /// The approval `id` nobody answered in time: take that dialog down and no other. The bridge has already denied
    /// the call, so the dialog's own buttons are dead and a late click must find nothing; an id whose question was
    /// already answered matches no dialog and shows nothing.
    ApproveExpired {
        /// The approval that timed out (see [`ApprovalId`]).
        id: ApprovalId,
    },
    /// The approval `id`'s future was dropped before its answer came in (a voice answer came first, or the tool call was
    /// cancelled): its dialog goes at once, and no notice says why. Sent by the bridge's drop guard, so an answer already
    /// given matches no dialog and shows nothing.
    ApproveWithdrawn {
        /// The approval that was withdrawn (see [`ApprovalId`]).
        id: ApprovalId,
    },
    /// The `open_view` tool (VM-67): shows the side view `name` names. The reply is the text the model reads.
    OpenView {
        /// The view name the model gave.
        name: String,
        /// The operator asked, by voice: the column is his to have, in a narrow window too (as after `alt+<n>`).
        by_operator: bool,
        /// The answer: what was opened, or the names of the views when the name is unknown.
        reply: oneshot::Sender<String>,
    },
    /// The `document` tool (pdf-agent): a call for the view that shows documents. The app opens and shows the tab without
    /// taking the keys; the view answers the call.
    Document(crate::panel::side::document::DocCall),
    /// `ui.select(title, items)`: the index of the chosen item.
    Select {
        /// Title line.
        title: String,
        /// The choices.
        items: Vec<String>,
        /// Index into `items`, `None` when cancelled.
        reply: oneshot::Sender<Option<usize>>,
    },
    /// The answer to `/usage`: a popup over the chat with a section per provider. Nothing is answered.
    Usage(Vec<crate::overlay::usage::UsageProvider>),
    /// A text to read, not to pick from: its lines are shown as they are (no filter, no highlight), and Esc closes it.
    /// Nothing is answered.
    Report {
        /// Title line.
        title: String,
        /// The lines, in order.
        lines: Vec<String>,
    },
    /// `ui.input(title, placeholder)`: a line of text.
    Input {
        /// Title line.
        title: String,
        /// Shown dimmed while empty.
        placeholder: Option<String>,
        /// Shows every character as a bullet (a secret such as an API key). The value is only sent on `reply`: it is
        /// never shown, echoed or logged.
        masked: bool,
        /// The text, `None` when cancelled.
        reply: oneshot::Sender<Option<String>>,
    },
    /// An input with a description below the title (e.g. a sign-in URL and what to paste). The dialog closes by
    /// itself when the requester stops waiting (drops the receiver), e.g. a login the browser completed.
    InputDescribed {
        /// Title line.
        title: String,
        /// Text below the title (wrapped).
        description: String,
        /// Shown dimmed while empty.
        placeholder: Option<String>,
        /// The text, `None` when cancelled.
        reply: oneshot::Sender<Option<String>>,
    },
    /// `ui.confirm(title, message)`: yes or no.
    Confirm {
        /// Title line.
        title: String,
        /// Explanation below the title (may be empty).
        message: String,
        /// `true` for yes; cancelling answers `false`.
        reply: oneshot::Sender<bool>,
    },
    /// As [`UiRequest::Confirm`], with "No" highlighted first: Enter answers no (`/rewind`'s overwrite prompt).
    ConfirmDefaultNo {
        /// Title line.
        title: String,
        /// Explanation below the title (may be empty).
        message: String,
        /// `true` for yes; cancelling answers `false`.
        reply: oneshot::Sender<bool>,
    },
    /// The `ask_user_question` tool's questionnaire: shown as a dialog; its answers (`None` when abandoned) go back
    /// to the tool.
    Ask(AskRequest),
    /// A tool call that needs approval (the modes ask, cached and write): the approval dialog shows `request` (its
    /// detail is the command or the diff); the answer goes back on `reply`, where the approval gate waits for it.
    Approve {
        /// The question's id: its expiry names it, so a timeout takes down its own dialog only.
        id: ApprovalId,
        /// The question: the tool, what the call does and the detail.
        request: spidair_approve::AskRequest,
        /// When the bridge stops waiting and refuses: the dialog counts down to it.
        until: Instant,
        /// The user's answer. A dropped reply is a Deny.
        reply: oneshot::Sender<spidair_approve::Answer>,
        /// Sends true while this question's dialog is the one in front on screen, false when it no longer is (see
        /// [`spidair_approve::AskBridge::ask_shown`]).
        front: tokio::sync::watch::Sender<bool>,
    },
    /// `ui.setWidget(key, lines, {placement})`; `None` removes the widget.
    SetWidget {
        /// Widget key.
        key: String,
        /// Its lines.
        lines: Option<Vec<Line<'static>>>,
        /// Above or below the editor.
        placement: Placement,
    },
    /// The agent's runs (the subagent registry's snapshot) for the Agents view of the side panel. An empty list is an
    /// empty Agents view: the column is drawn only while some view has something to show.
    SetRuns(Vec<RunNode>),
    /// The session's inbox items (see `spidair_session::InboxItem`) for the Todo tab's Needs you: a snapshot, sent after
    /// the session changed.
    SetInbox(Vec<spidair_session::InboxItem>),
    /// `ui.setStatus(key, text)`: an item of the footer's second line; `None` removes it.
    SetStatus {
        /// Status key (items show in key order).
        key: String,
        /// Its text.
        text: Option<String>,
    },
    /// The restart's check of the candidate, while the engine runs it: `Some` shows the footer's status line (the text
    /// is redrawn with its seconds) and stops reading the terminal keys, so they wait in the terminal for the engine
    /// that starts next; `None` removes the line and reads keys again.
    RestartCheck {
        /// The status text, `None` when the check ended.
        text: Option<String>,
    },
    /// `ui.setFooter`: lines replacing the footer; `None` restores it.
    SetFooter(Option<Vec<Line<'static>>>),
    /// The glyph set changed (the Settings tab's Glyphs row): the screen draws with `mode` from now on.
    SetIconMode(IconMode),
    /// `ui.setHeader`: lines at the top of the screen; `None` removes them.
    SetHeader(Option<Vec<Line<'static>>>),
    /// `ui.setWorkingMessage`: the message while the agent runs; `None` restores `Working...`.
    SetWorking(Option<String>),
    /// New footer values (model, tokens, cost, ...). Job count and statuses stay the app's own.
    SetFooterData(Box<FooterData>),
    /// The current model's runtime state (a local llama-swap model that is starting or stopping); `None` clears it.
    SetModelState(Option<crate::prompt_frame::ModelState>),
    /// The earlier sessions of this folder for the welcome's Resume list, read by the caller in the background.
    SetRecent(Box<Recent>),
    /// The use of each day, counted anew after the start, for the welcome's activity graph.
    SetActivity(Box<Activity>),
    /// The `/resume` panel's data: this folder's sessions, the machine's, and sesync's (`None` when it is absent).
    SetResume(Box<crate::overlay::resume::ResumeData>),
    /// The `/skills` panel's data: the session's skills, the shop index, and a note from the last change.
    SetSkills(Box<crate::overlay::skills::SkillsData>),
    /// The `/mcp` panel's rows: every configured server with its state, tools and last error, and the notice of the
    /// host's last action.
    SetMcp(Box<crate::overlay::mcp::McpData>),
    /// The answer to the `/resume` panel's delete: `Ok` removed the session, `Err` says why it is still there.
    ResumeDeleted {
        /// The transcript the delete was asked about (the row it removes).
        path: PathBuf,
        /// What the delete did.
        result: Result<(), String>,
    },
    /// The session in place changed (`/new`, `/resume`, `/fork`, `/clone`, `/tree`): the Jobs tab's shell, which ran in
    /// the session's folder, ends.
    SessionSwitched,
    /// The answer to the `/resume` panel's rename: `Ok` names the session, `Err` says why it kept its name.
    ResumeRenamed {
        /// The transcript the rename was asked about (the row it renames).
        path: PathBuf,
        /// The name that was asked for.
        name: String,
        /// What the rename did.
        result: Result<(), String>,
    },
    /// The answer to the `/resume` panel's preview request: the read's facts, or why there is no preview.
    SetResumePreview {
        /// The transcript the request was about.
        path: PathBuf,
        /// What the read found.
        result: Result<crate::overlay::resume_preview::PreviewBody, String>,
    },
    /// `ui.setHiddenThinkingLabel`: label of hidden thinking blocks; `None` restores the default.
    SetThinkingLabel(Option<String>),
    /// The budget segment of the footer's second line (for example `turns 3/10`); `None` hides it.
    SetBudget(Option<String>),
    /// The data slash commands show (models, current model, thinking level, sessions).
    SetCommandData(Box<CommandData>),
    /// The answer to [`AppCommand::RefreshModels`]: the catalogue as it is now and one error per source that failed.
    /// The open `/model` panel takes it (its list, `refreshing…` cleared) and keeps the highlighted model when it
    /// still exists; a panel that is not open leaves the data for the next `/model`.
    ModelsRefreshed(Box<crate::commands::ModelRefresh>),
    /// The todo list the Todo tab shows. The tool writes it into the session; the host reads the newest tool result
    /// and pushes it here, so the tab follows the agent without a second source of truth.
    SetTodo(Box<TodoState>),
    /// Replaces the transcript with these events (a new or resumed session, a tree navigation); the events are shown
    /// as a live run would have shown them.
    ReplaceTranscript(Vec<AgentEvent>),
    /// The program the Jobs tab's shell starts with, found after the start (the detection looks through PATH, which can name a
    /// network drive).
    SetJobsShell(String),
    /// The run moved to another folder (see `Controls::enter_folder`): the Files and Git tabs follow `cwd`, and
    /// the pasted blocks are saved to `attachments`, the new session directory's attachments folder.
    SetFolder {
        /// The folder the run moved to.
        cwd: PathBuf,
        /// The attachments folder of the session directory of `cwd`.
        attachments: Option<PathBuf>,
    },
    /// Appends the events of a session's history to the transcript (see [`App::load_history`](crate::app::App::load_history)): a resume reads its file
    /// in chunks, so the screen fills in and draws while the rest is still being read.
    AppendHistory(Vec<AgentEvent>),
    /// The history of the session before what [`UiRequest::AppendHistory`] gave: the transcript reads it when the view
    /// scrolls up to it or searches (see [`OlderHistory`](crate::transcript::OlderHistory)). Sent after that history.
    OlderHistory(Box<dyn crate::transcript::OlderHistory>),
    /// Puts `text` in the editor (Pi's editor text after a tree navigation), ahead of what was typed since.
    PrefillEditor(String),
    /// A prompt that was not sent (a question about it was cancelled): back into the editor, before what was typed since.
    ReturnPrompt(String),
    /// The texts taken back from the queue (see [`AppCommand::Dequeue`]): they go into the editor, ahead of its text.
    Dequeued(Vec<String>),
    /// Open the `/login` list: nothing is connected yet.
    OpenLogin,
    /// The process was asked to stop (SIGTERM or SIGHUP). The UI ends as Ctrl+C's quit does, so the terminal is restored
    /// before the host shuts the agent down.
    Stop,
    /// The user's own command (`!command`) started, printed something or ended.
    UserShell(ShellUpdate),
    /// The browser tool's request: open, close or report the browser view in the side panel (see [`BrowserRequest`]).
    /// The answer is the status line the tool shows the model.
    Browser {
        /// What to do.
        request: BrowserRequest,
        /// The answer, sent once the request is applied.
        reply: oneshot::Sender<String>,
    },
    /// The answer to an [`AppCommand::ImportProviders`] step, for the open `/import-providers` panel (dropped when
    /// that panel is closed).
    ImportProviders(crate::overlay::import::ImportUpdate),
    /// What the last update check found: the newer release the Settings tab offers to install, `None` when there is
    /// none to offer.
    SetUpdate(Option<String>),
    /// The engine hands over to another build of itself: the terminal is restored and the program runs in this
    /// process's place. A hand-over that cannot start takes the terminal back and shows why; the app keeps running.
    Handover(Handover),
}

/// The environment variable that carries the prompt's draft across a hand-over: the new build starts with its prompt holding
/// that text (see [`Handover::with_draft`]).
pub const RESTART_DRAFT_ENV: &str = "SPIDAIR_RESTART_DRAFT";

/// The environment variable the Windows launcher gives its engine: the hand-over file. An engine that hands over writes
/// its restart there and exits with [`HANDOVER_EXIT_CODE`]. The engine takes it out of its own environment at start (see
/// `spidair_proctree::take_env`), so its children never see it; an older build ignores it and runs as a plain engine.
pub const LAUNCHER_HANDOVER_ENV: &str = "SPIDAIR_LAUNCHER_HANDOVER";

/// The file an engine creates once it is up as a launcher's restart candidate (its session is open and its UI starts).
/// The launcher starts the previous build when the candidate exits non-zero before this file exists.
#[must_use]
pub fn ready_marker(handover: &Path) -> PathBuf {
    let mut name = handover.as_os_str().to_owned();
    name.push(".ready");
    PathBuf::from(name)
}

/// The exit code of an engine that hands over on Windows: the launcher that started it (see the spidair crate's launcher)
/// starts the candidate that the hand-over file names, and no other exit of the engine uses this code.
pub const HANDOVER_EXIT_CODE: u8 = 75;

/// The engine's hand-over to another build of itself: what to run, and the environment it starts with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handover {
    /// The binary to start in this process's place.
    pub program: PathBuf,
    /// Its arguments (the session to resume is one of them).
    pub args: Vec<OsString>,
    /// Variables set or removed (`None`) in its environment; everything else is inherited, the MALLOC_* tuning
    /// included.
    pub env: Vec<(OsString, Option<OsString>)>,
    /// Windows: the launcher's hand-over file (see [`Handover::save`]). The hand-over is written there and the engine
    /// exits, instead of starting the program; `None` when the engine has no launcher.
    pub launcher_file: Option<PathBuf>,
}

impl Handover {
    /// The hand-over with the prompt's `draft` in its environment. An empty draft removes the variable, so the new build
    /// does not start with an older draft. The variable is an environment entry, and the system starts no process with a
    /// too long one: the app sends a long draft, and one with pastes, through a file (see `app/restart_draft.rs`).
    #[must_use]
    pub fn with_draft(mut self, draft: &str) -> Self {
        let value = (!draft.is_empty()).then(|| OsString::from(draft));
        self.env.push((OsString::from(RESTART_DRAFT_ENV), value));
        self
    }
    /// Writes the hand-over to `path` as JSON, for the Windows launcher to start the candidate from. A value that is not
    /// Unicode cannot be written (the JSON holds text): the error names it, and nothing is written.
    ///
    /// # Errors
    /// A value is not Unicode, or the file cannot be written.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let program = text_of(self.program.as_os_str(), "the program")?;
        let args = self
            .args
            .iter()
            .map(|arg| text_of(arg, "an argument").map(str::to_owned))
            .collect::<io::Result<Vec<String>>>()?;
        let env = self
            .env
            .iter()
            .map(|(key, value)| {
                let value = value
                    .as_deref()
                    .map(|value| text_of(value, "a variable's value").map(str::to_owned))
                    .transpose()?;
                Ok(json!([text_of(key, "a variable's name")?, value]))
            })
            .collect::<io::Result<Vec<Value>>>()?;
        std::fs::write(path, json!({"program": program, "args": args, "env": env}).to_string())
    }

    /// Reads a hand-over that [`Handover::save`] wrote.
    ///
    /// # Errors
    /// The file cannot be read, or it is not a hand-over file.
    pub fn load(path: &Path) -> io::Result<Self> {
        let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("the hand-over file: {what}"));
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(path)?).map_err(|e| invalid(&e.to_string()))?;
        let program = value["program"].as_str().ok_or_else(|| invalid("no program"))?;
        let args = value["args"]
            .as_array()
            .ok_or_else(|| invalid("no args"))?
            .iter()
            .map(|arg| {
                arg.as_str()
                    .map(OsString::from)
                    .ok_or_else(|| invalid("an argument is not text"))
            })
            .collect::<io::Result<Vec<OsString>>>()?;
        let env = value["env"]
            .as_array()
            .ok_or_else(|| invalid("no env"))?
            .iter()
            .map(|entry| {
                let key = entry[0].as_str().ok_or_else(|| invalid("a variable has no name"))?;
                let value = match &entry[1] {
                    Value::Null => None,
                    Value::String(value) => Some(OsString::from(value)),
                    _ => return Err(invalid("a variable's value is not text")),
                };
                Ok((OsString::from(key), value))
            })
            .collect::<io::Result<Vec<(OsString, Option<OsString>)>>>()?;
        Ok(Self {
            program: PathBuf::from(program),
            args,
            env,
            launcher_file: None,
        })
    }

    /// The command that starts the candidate.
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        for (key, value) in &self.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        command
    }
}

/// The text of an OS string for the hand-over file.
fn text_of<'a>(value: &'a OsStr, what: &str) -> io::Result<&'a str> {
    value.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the hand-over cannot be saved: {what} is not Unicode"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hand_over_file_round_trips_and_refuses_text_that_is_not_unicode() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("handover.json");
        let handover = Handover {
            program: PathBuf::from("versions/0.2.12/spidair.exe"),
            args: vec![OsString::from("--session"), OsString::from("s.jsonl")],
            env: vec![
                (OsString::from("SPIDAIR_RESTART_REASON"), None),
                (OsString::from("SPIDAIR_RESTART_TO"), Some(OsString::from("abc123"))),
            ],
            launcher_file: None,
        };
        handover.save(&file).unwrap();
        assert_eq!(Handover::load(&file).unwrap(), handover);

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let not_text = Handover {
                program: PathBuf::from("spidair"),
                args: vec![OsString::from_vec(vec![0xff])],
                env: Vec::new(),
                launcher_file: None,
            };
            let error = not_text.save(&file).unwrap_err();
            assert!(error.to_string().contains("an argument is not Unicode"), "{error}");
        }
    }
}
