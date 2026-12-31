//! The prompt frame's values from the app: the run timer, per-run tokens, latest usage, timing, the thinking estimate,
//! the git status, the quit hint and the footer data. [`Stats::input`] turns them into the frame's [`FrameInput`];
//! nothing here runs git, reads files or spawns processes on the draw path (git runs on [`GitWatch`]'s thread).
//!
//! Mirrors `extensions/status-line/index.ts` (`buildInput`, `agent_start`/`agent_end`, `message_*`, `refreshGit`).

use std::path::PathBuf;
use std::task::Poll;
use std::time::{Duration, Instant};

use spidair_types::{AgentEvent, AssistantEvent, Message, RequestWait, Usage, ids};

use super::{QUIT_WINDOW, STOP_WINDOW};
use crate::editor::{Chrome, EditorFrame, FrameSegment};
use crate::footer::FooterData;
use crate::git_status::{GitStatus, GitWatch, RepoStamp, StampWatch};
use crate::prompt_frame::format::compute_timing;
use crate::prompt_frame::icons::IconMode;
use crate::prompt_frame::{Borders, Context, FrameInput, Hint, Latest, Swarm, Timing, Working};
use crate::text::slice_or_empty;
use crate::theme::Token;

/// Providers with no cost (Node's `LOCAL_PROVIDERS`).
pub(super) const LOCAL_PROVIDERS: &[&str] = &["llama-swap"];
/// Characters per thinking token, the estimate of Node's thinking-guard (`estimateTokens`).
const THINKING_CHARS_PER_TOKEN: f64 = 4.0;
/// Spinner frame period of a live run (Node's `SPINNER_PERIOD_MS`).
const SPINNER_PERIOD_MS: u64 = 100;
/// How long git may run before the branch is read again while it is still busy.
const GIT_POLL: Duration = Duration::from_millis(50);
/// How often the folder's repository is checked while the frame is shown (the 1 s tick). A check reads the repository's
/// stamp (see [`RepoStamp`]); git runs only when the stamp moved since the last read.
const GIT_PERIOD: Duration = Duration::from_secs(1);
/// The longest a status goes unread. An edit to a working file moves no stamp, so its changed counts come at this read.
const GIT_FALLBACK: Duration = Duration::from_secs(30);
/// The period once nothing runs and [`GIT_QUIET_READS`] reads in a row found the same status: two git processes a
/// second were most of an idle session's CPU (2 % on the welcome screen, 2026-12-03). A run, its end, or a change
/// brings the 1 s period back.
const GIT_IDLE_PERIOD: Duration = Duration::from_secs(5);
/// Unchanged reads before [`GIT_IDLE_PERIOD`] applies.
const GIT_QUIET_READS: u32 = 5;

/// What the prompt frame keeps from the run and the session.
pub(super) struct Stats {
    /// The clock of the last call that took one: the frame is drawn at this time.
    now: Instant,
    icons: IconMode,
    /// When the current run started (`AgentStart`); `None` while idle.
    run_started: Option<Instant>,
    /// Duration of the last finished run, shown frozen until the next run ends.
    last_run: Option<Duration>,
    /// Input and output tokens of the current run's finished responses.
    run_tokens: (u64, u64),
    /// Usage of the response in flight (its `Usage` event), if it sent one.
    in_flight: Option<Usage>,
    /// Usage of the latest finished response.
    latest: Option<Usage>,
    /// When the response in flight started (`MessageStart`) and when its first delta arrived.
    stream_started: Option<Instant>,
    first_delta: Option<Instant>,
    /// Timing of the latest finished response.
    timing: Option<Timing>,
    /// Characters of the thinking block that is streaming; `None` outside one.
    thinking_chars: Option<usize>,
    git: GitStatus,
    git_watch: GitWatch,
    /// The folder git was last asked about.
    git_cwd: Option<PathBuf>,
    /// When git was last asked (the fallback of [`GIT_FALLBACK`] counts from here).
    git_asked: Option<Instant>,
    /// When the repository was last checked (the period of [`GIT_PERIOD`] counts from here).
    git_checked: Option<Instant>,
    /// The repository's stamp when git was last asked.
    git_stamp: Option<RepoStamp>,
    git_stamps: StampWatch,
    /// Reads in a row that found the status unchanged (see [`GIT_IDLE_PERIOD`]).
    git_quiet: u32,
    /// The current model's runtime state (a local llama-swap model that is starting or stopping).
    model_state: Option<crate::prompt_frame::ModelState>,
    /// The folder as shown: the home directory as `~`.
    cwd_label: String,
    /// Ctrl+c was pressed: the top border shows the quit hint until this instant.
    quit_until: Option<Instant>,
    /// Esc was pressed once at the prompt during a run: the top border shows the stop hint until this instant.
    stop_until: Option<Instant>,
    /// The model request of the run that waits now for a usage window or a refusal: the top border counts it down.
    waiting: Option<RequestWait>,
    /// Who holds the keys when it is not the prompt, as the top border names it (see [`Stats::set_keys_owner`]).
    keys_owner: Option<String>,
    /// The browser has the keys: the way back to the prompt is its own.
    in_browser: bool,
    /// The prompt is a plan's feedback box: the top border says so (see [`Stats::set_feedback`]).
    feedback: bool,
    /// The prompt holds a command of the user's own (`!command`); true inside when the model is not told of it (`!!`).
    shell: Option<bool>,
}

impl Stats {
    /// Nothing run yet, drawn at `now`.
    pub(super) fn new(now: Instant) -> Self {
        Self {
            now,
            icons: IconMode::Unicode,
            run_started: None,
            last_run: None,
            run_tokens: (0, 0),
            in_flight: None,
            latest: None,
            stream_started: None,
            first_delta: None,
            timing: None,
            thinking_chars: None,
            git: GitStatus::default(),
            git_watch: GitWatch::new(),
            git_cwd: None,
            git_asked: None,
            git_checked: None,
            git_stamp: None,
            git_stamps: StampWatch::default(),
            git_quiet: 0,
            model_state: None,
            cwd_label: String::new(),
            quit_until: None,
            stop_until: None,
            waiting: None,
            keys_owner: None,
            in_browser: false,
            feedback: false,
            shell: None,
        }
    }

    /// True while the quit hint shows.
    pub(super) fn quit_armed(&self) -> bool {
        self.quit_until.is_some()
    }

    /// True while the stop hint shows.
    pub(super) fn stop_armed(&self) -> bool {
        self.stop_until.is_some()
    }

    /// True while the run's model request waits for a usage window or a refusal.
    pub(super) fn waiting(&self) -> bool {
        self.waiting.is_some()
    }

    /// Esc was pressed once at the prompt during a run, at `now`: the stop hint shows for [`STOP_WINDOW`].
    pub(super) fn arm_stop(&mut self, now: Instant) {
        self.now = now;
        self.stop_until = Some(now + STOP_WINDOW);
    }

    /// The run is stopped: the stop hint goes at once.
    pub(super) fn clear_stop(&mut self) {
        self.stop_until = None;
    }

    /// Sets the glyph set (and so the chrome) of the frame.
    pub(super) fn set_icons(&mut self, icons: IconMode) {
        self.icons = icons;
    }

    /// The chrome the editor draws the frame with.
    pub(super) fn chrome(&self) -> Chrome {
        match self.icons {
            IconMode::Unicode => Chrome::Unicode,
            IconMode::Nerd => Chrome::Nerd,
            IconMode::Ascii => Chrome::Ascii,
        }
    }

    /// The glyph set of the frame.
    pub(super) fn glyphs(&self) -> &'static crate::prompt_frame::icons::Glyphs {
        crate::prompt_frame::icons::glyphs(self.icons)
    }

    /// The current model's runtime state; `None` hides the state item's detail.
    pub(super) fn set_model_state(&mut self, state: Option<crate::prompt_frame::ModelState>) {
        self.model_state = state;
    }

    /// Ctrl+c was pressed once at `now`: the quit hint shows for [`QUIT_WINDOW`].
    pub(super) fn arm_quit(&mut self, now: Instant) {
        self.now = now;
        self.quit_until = Some(now + QUIT_WINDOW);
    }

    /// A new folder or session start asks git for the branch; a new folder label follows the footer data.
    pub(super) fn on_footer(&mut self, footer: &FooterData, now: Instant) {
        self.now = now;
        let home = home_dir();
        self.cwd_label = cwd_label(&footer.cwd, home.as_deref());
        if footer.cwd.is_empty() {
            return;
        }
        let cwd = folder_of(&footer.cwd, home.as_deref());
        if self.git_cwd.as_ref() != Some(&cwd) {
            self.git_cwd = Some(cwd);
            self.ask_git(now);
        }
    }

    /// Asks the git watch for the status of the folder, now or after the read in flight. The stamp is taken before the
    /// read, so a change that lands during it is seen by the next check.
    fn ask_git(&mut self, now: Instant) {
        if let Some(cwd) = self.git_cwd.clone() {
            // One that has not answered is taken as none: it differs from the one that answers later, which asks git again.
            self.git_stamp = match self.git_stamps.look(&cwd) {
                Poll::Ready(stamp) => stamp,
                Poll::Pending => None,
            };
            self.git_watch.request(cwd);
            self.git_asked = Some(now);
            self.git_checked = Some(now);
        }
    }

    /// One check of the folder's repository: git is asked when the stamp moved since the last read or the fallback
    /// ([`GIT_FALLBACK`]) has passed. Otherwise nothing runs, and the check counts as a read that found nothing new.
    fn check_git(&mut self, now: Instant) {
        let Some(cwd) = self.git_cwd.clone() else {
            return;
        };
        self.git_checked = Some(now);
        let Poll::Ready(stamp) = self.git_stamps.look(&cwd) else {
            return;
        };
        let stale = self.git_asked.is_some_and(|asked| now >= asked + GIT_FALLBACK);
        if stamp != self.git_stamp || stale {
            self.ask_git(now);
        } else {
            self.git_quiet = self.git_quiet.saturating_add(1);
        }
    }

    /// Follows the agent's run and response events at `now`.
    pub(super) fn on_agent(&mut self, ev: &AgentEvent, now: Instant) {
        self.now = now;
        match ev {
            AgentEvent::AgentStart => {
                self.git_quiet = 0;
                self.run_started = Some(now);
                self.run_tokens = (0, 0);
            }
            AgentEvent::AgentEnd { .. } => {
                self.waiting = None;
                self.last_run = self.run_started.map(|start| now.saturating_duration_since(start));
                self.run_started = None;
                self.in_flight = None;
                self.stream_started = None;
                self.first_delta = None;
                self.thinking_chars = None;
                self.git_quiet = 0;
                self.ask_git(now);
            }
            AgentEvent::MessageStart { message } if matches!(**message, Message::Assistant(_)) => {
                self.stream_started = Some(now);
                self.first_delta = None;
                self.in_flight = None;
                self.thinking_chars = None;
            }
            AgentEvent::MessageUpdate {
                assistant_message_event,
            } => self.on_stream(assistant_message_event, now),
            AgentEvent::RequestWait { wait } => self.waiting = Some(wait.clone()),
            AgentEvent::RequestWaitEnd { .. } => self.waiting = None,
            AgentEvent::MessageEnd { message } => {
                if let Message::Assistant(msg) = &**message {
                    self.finish_response(&msg.usage, now);
                }
            }
            _ => {}
        }
    }

    fn on_stream(&mut self, ev: &AssistantEvent, now: Instant) {
        match ev {
            AssistantEvent::Usage { usage } => self.in_flight = Some(usage.clone()),
            AssistantEvent::TextDelta { .. } | AssistantEvent::ToolCallDelta { .. } => self.note_delta(now),
            AssistantEvent::ThinkingDelta { delta, .. } => {
                self.note_delta(now);
                let chars = self.thinking_chars.unwrap_or(0) + delta.chars().count();
                self.thinking_chars = Some(chars);
            }
            AssistantEvent::ThinkingStart { .. } => self.thinking_chars = Some(0),
            AssistantEvent::ThinkingEnd { .. } => self.thinking_chars = None,
            _ => {}
        }
    }

    fn note_delta(&mut self, now: Instant) {
        self.first_delta.get_or_insert(now);
    }

    /// The response ended: its usage joins the run and the latest usage, and its timing is kept.
    fn finish_response(&mut self, usage: &Usage, now: Instant) {
        self.run_tokens.0 += usage.input;
        self.run_tokens.1 += usage.output;
        self.latest = Some(usage.clone());
        self.timing = self
            .stream_started
            .map(|start| timing_at(start, self.first_delta, now, usage.output));
        self.in_flight = None;
        self.stream_started = None;
        self.first_delta = None;
        self.thinking_chars = None;
    }

    /// Expires the quit hint, checks the repository once [`GIT_PERIOD`] has passed, and polls the git reads. The status when
    /// a read finished since the last call and it differs from the one shown: a read that found the same status is
    /// not a change.
    pub(super) fn tick(&mut self, now: Instant) -> Option<GitStatus> {
        self.now = now;
        if self.quit_until.is_some_and(|t| now >= t) {
            self.quit_until = None;
        }
        if self.stop_until.is_some_and(|t| now >= t) {
            self.stop_until = None;
        }
        if self.git_checked.is_some_and(|t| now >= t + self.git_period()) {
            self.check_git(now);
        }
        let status = self.git_watch.poll()?;
        self.adopt_git(status)
    }

    /// Takes a finished read: the status when it differs from the one shown (a read that found the same changes
    /// nothing on screen), and counts the reads that found nothing new (see [`Self::git_period`]).
    fn adopt_git(&mut self, status: GitStatus) -> Option<GitStatus> {
        let same = status == self.git;
        self.git_quiet = if same { self.git_quiet.saturating_add(1) } else { 0 };
        if same {
            return None;
        }
        self.git = status.clone();
        Some(status)
    }

    /// The git period now: 1 s while a run goes on or the status moved lately, [`GIT_IDLE_PERIOD`] otherwise.
    fn git_period(&self) -> Duration {
        if self.run_started.is_none() && self.git_quiet >= GIT_QUIET_READS {
            GIT_IDLE_PERIOD
        } else {
            GIT_PERIOD
        }
    }

    /// When the next tick is due: the spinner's next frame while a run goes on, the quit hint's end, the next git
    /// ask, or a git read's poll.
    pub(super) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let spin = self.run_started.map(|_| now + Duration::from_millis(SPINNER_PERIOD_MS));
        let quit = self.quit_until.map(|t| t.max(now));
        let stop = self.stop_until.map(|t| t.max(now));
        let ask = self.git_checked.map(|t| (t + self.git_period()).max(now));
        let poll = self.git_watch.busy().then(|| now + GIT_POLL);
        [spin, quit, stop, ask, poll].into_iter().flatten().min()
    }

    /// Who holds the keys when it is not the prompt (`None`: the prompt does). The frame names it on its top border and
    /// dims itself, so a box without the keys never looks like the one that takes them.
    pub(super) fn set_keys_owner(&mut self, owner: Option<String>) {
        self.keys_owner = owner;
    }

    /// Who holds the keys now, as [`Stats::set_keys_owner`] was told.
    pub(super) fn keys_owner(&self) -> Option<&str> {
        self.keys_owner.as_deref()
    }

    /// The browser has every key (`true`), Esc included: the top border names the key that gives them back.
    pub(super) fn set_in_browser(&mut self, on: bool) {
        self.in_browser = on;
    }

    /// The prompt is a plan's feedback box (`true`): its top border says what Enter and Esc do.
    pub(super) fn set_feedback(&mut self, feedback: bool) {
        self.feedback = feedback;
    }

    /// The prompt is a command of the user's own (`!command`), and whether the model is not told of it: the top border says
    /// what Enter does.
    pub(super) fn set_shell(&mut self, shell: Option<bool>) {
        self.shell = shell;
    }

    /// The frame's borders for `width` columns: the frame's values, `scrolled_up` from the transcript.
    pub(super) fn borders(&self, footer: &FooterData, scrolled_up: bool, width: u16) -> Borders {
        let input = self.input(footer, scrolled_up);
        crate::prompt_frame::borders(&input, width, self.glyphs())
    }

    /// The editor frame for `b`: the items and the hint, with the frame hiding the default footer lines.
    pub(super) fn editor_frame(&self, b: Borders) -> EditorFrame {
        EditorFrame {
            top: b.top,
            bottom: b.bottom,
            hide_footer: true,
            hint: b.hint.map(|h: Hint| FrameSegment {
                text: h.text.to_owned(),
                token: if h.dim {
                    Token::Dim
                } else if h.warning {
                    Token::Warning
                } else {
                    Token::Accent
                },
                bold: false,
            }),
            chrome: self.chrome(),
        }
    }

    /// The frame's input at the current clock. Tokens are per run, cost is the session total (Node's rule).
    fn input(&self, footer: &FooterData, scrolled_up: bool) -> FrameInput {
        let now = self.now;
        let (run_in, run_out) = self.run_tokens;
        let in_flight = self.in_flight.as_ref();
        let latest = in_flight.or(self.latest.as_ref());
        let window = footer.context_window;
        let percent = footer
            .context_used
            .filter(|_| window > 0)
            .map(|used| count(used) * 100.0 / count(window));
        FrameInput {
            model: footer.model.clone().unwrap_or_default(),
            thinking: footer.thinking_level.clone(),
            cwd_label: self.cwd_label.clone(),
            branch: self.git.branch.clone(),
            changed: self.git.changed,
            added: self.git.added,
            deleted: self.git.deleted,
            working: self.run_started.map(|start| {
                let elapsed_ms = millis(now.saturating_duration_since(start));
                Working {
                    spinner_frame: usize::try_from(elapsed_ms / SPINNER_PERIOD_MS).unwrap_or(0),
                    elapsed_ms,
                }
            }),
            last_run_ms: self.last_run.map(millis),
            elapsed: true,
            state: self.model_state.clone(),
            pulse: false,
            cost: footer.cost,
            tokens_in: count(run_in + in_flight.map_or(0, |u| u.input)),
            tokens_out: count(run_out + in_flight.map_or(0, |u| u.output)),
            local: footer.provider.as_deref().is_some_and(|p| LOCAL_PROVIDERS.contains(&p)),
            latest: latest.map(|u| Latest {
                input: count(u.input),
                cache_read: count(u.cache_read),
                cache_write: count(u.cache_write),
            }),
            context: Context { percent },
            thinking_tokens: self.thinking_chars.map(chars_to_tokens),
            timing: match self.stream_started {
                Some(start) => Some(timing_at(start, self.first_delta, now, 0)),
                None => self.timing,
            },
            show_ttft: false,
            swarm: (footer.swarm > 0).then_some(Swarm { total: footer.swarm }),
            jobs: footer.jobs,
            scrolled_up,
            quit_armed: self.quit_until.is_some(),
            stop_armed: self.stop_until.is_some(),
            keys_owner: self.keys_owner.clone(),
            in_browser: self.in_browser,
            feedback: self.feedback,
            shell: self.shell,
            usage: footer.usage.clone(),
            wait_note: self
                .waiting
                .as_ref()
                .map(|wait| wait.status_line(ids::now_ms()))
                .or_else(|| footer.wait_note.clone()),
            not_saved: footer.not_saved,
        }
    }
}

/// A count as a float for display. Counts stay far below 2^52.
#[expect(
    clippy::cast_precision_loss,
    reason = "token counts and milliseconds stay far below 2^52"
)]
fn count(n: u64) -> f64 {
    n as f64
}

/// Milliseconds of `d`, saturating.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Node's `computeTiming` for a stream that started at `start`, with its first delta at `first` and `end` now.
fn timing_at(start: Instant, first: Option<Instant>, end: Instant, output_tokens: u64) -> Timing {
    let since = |t: Instant| millis(t.saturating_duration_since(start));
    compute_timing(Some(0), first.map(since), since(end), output_tokens)
}

/// The thinking tokens estimate of `chars` characters (rounded, as Node's thinking-guard does).
fn chars_to_tokens(chars: usize) -> f64 {
    (f64::from(u32::try_from(chars).unwrap_or(u32::MAX)) / THINKING_CHARS_PER_TOKEN).round()
}

/// The folder a footer label names: a `~` (or `~/...`) label is under the home directory, anything else is the path.
fn folder_of(label: &str, home: Option<&str>) -> PathBuf {
    match (label.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            PathBuf::from(format!("{home}{rest}"))
        }
        _ => PathBuf::from(label),
    }
}

/// The home directory the footer's `~` stands for: `HOME`, else (Windows, where `HOME` is usually unset)
/// `USERPROFILE`, the variable the host's footer data uses there.
fn home_dir() -> Option<String> {
    ["HOME", "USERPROFILE"].into_iter().find_map(|key| {
        std::env::var_os(key)
            .and_then(|h| h.into_string().ok())
            .filter(|h| !h.is_empty())
    })
}

/// The folder with the home directory shown as `~` (Node's `cwdLabel`).
fn cwd_label(cwd: &str, home: Option<&str>) -> String {
    match home {
        Some(home) if !home.is_empty() && cwd.starts_with(home) => {
            format!("~{}", slice_or_empty(cwd, home.len()..))
        }
        _ => cwd.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Stdio;

    use super::*;

    #[test]
    fn git_is_read_less_often_once_idle_and_unchanged() {
        let now = Instant::now();
        let mut stats = Stats::new(now);
        assert_eq!(stats.git_period(), GIT_PERIOD, "a fresh frame reads every second");
        stats.git_quiet = GIT_QUIET_READS;
        assert_eq!(stats.git_period(), GIT_IDLE_PERIOD, "idle and unchanged: every 5 s");
        stats.on_agent(&AgentEvent::AgentStart, now);
        assert_eq!(stats.git_period(), GIT_PERIOD, "a run brings the 1 s period back");
        stats.git_quiet = GIT_QUIET_READS;
        assert_eq!(stats.git_period(), GIT_PERIOD, "while it runs");
        stats.on_agent(&AgentEvent::AgentEnd { messages: Vec::new() }, now);
        assert_eq!(stats.git_quiet, 0, "its end starts the count again");
        assert_eq!(stats.git_period(), GIT_PERIOD);
    }

    #[test]
    fn home_is_shown_as_tilde() {
        assert_eq!(cwd_label("/home/u/src/x", Some("/home/u")), "~/src/x");
        assert_eq!(cwd_label("/srv/x", Some("/home/u")), "/srv/x");
        assert_eq!(cwd_label("/srv/x", None), "/srv/x");
    }

    #[test]
    fn the_git_folder_of_a_tilde_label_is_under_home() {
        assert_eq!(folder_of("~/src/x", Some("/home/u")), PathBuf::from("/home/u/src/x"));
        assert_eq!(folder_of("~", Some("/home/u")), PathBuf::from("/home/u"));
        // A Windows label: the host writes `~` + the rest of the path with backslashes.
        assert_eq!(
            folder_of(r"~\src\x", Some(r"C:\Users\u")),
            PathBuf::from(r"C:\Users\u\src\x")
        );
        assert_eq!(folder_of("~x", Some("/home/u")), PathBuf::from("~x"));
        assert_eq!(folder_of("/srv/x", Some("/home/u")), PathBuf::from("/srv/x"));
        assert_eq!(folder_of("~/src/x", None), PathBuf::from("~/src/x"));
    }

    #[test]
    fn thinking_tokens_round_like_the_guard() {
        assert_eq!(chars_to_tokens(0), 0.0);
        assert_eq!(chars_to_tokens(10), 3.0);
        assert_eq!(chars_to_tokens(14), 4.0);
    }

    /// A git repository with one commit, in `dir`.
    fn repo(dir: &Path) {
        git(dir, &["init", "-q"]);
        git(dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
    }

    fn git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    /// Stats of a prompt on a fresh repository, whose first read has landed. The repository is kept by the returned
    /// directory, and `t0` is the time of that read.
    fn started_on_repo() -> (tempfile::TempDir, Stats, Instant) {
        let dir = tempfile::tempdir().expect("tempdir");
        repo(dir.path());
        let t0 = Instant::now();
        let mut stats = Stats::new(t0);
        let footer = FooterData {
            cwd: dir.path().display().to_string(),
            ..FooterData::default()
        };
        stats.on_footer(&footer, t0);
        for _ in 0..1000 {
            if stats.tick(t0).is_some() {
                return (dir, stats, t0);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the first git read never landed");
    }

    /// The proof of the lazy read: a repository nothing changed in is not asked again at its checks. Before it, git ran
    /// at every check (every second, then every five), each read two git processes. Now only the fallback reads it.
    #[test]
    fn an_unchanged_repository_is_not_asked_again_until_the_fallback() {
        let (_dir, mut stats, t0) = started_on_repo();
        for second in 1..30 {
            stats.tick(t0 + Duration::from_secs(second));
        }
        assert_eq!(
            stats.git_asked,
            Some(t0),
            "no git ran in 29 checks of an unchanged repository"
        );
        stats.tick(t0 + Duration::from_secs(30));
        assert_eq!(
            stats.git_asked,
            Some(t0 + Duration::from_secs(30)),
            "the fallback reads at 30 s"
        );
    }

    /// A commit moves the repository's stamp, so the next check reads the status again.
    #[test]
    fn a_commit_is_read_at_the_next_check() {
        let (dir, mut stats, t0) = started_on_repo();
        git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "second"]);
        stats.tick(t0 + Duration::from_secs(1));
        assert_eq!(stats.git_asked, Some(t0 + Duration::from_secs(1)));
    }
}

#[cfg(test)]
mod local_state_tests {
    use super::*;
    use crate::prompt_frame::ModelState;
    use crate::prompt_frame::StateName;

    /// The frame's top border at 120 columns, as text.
    fn top(shown: Option<ModelState>) -> String {
        let mut stats = Stats::new(Instant::now());
        stats.set_model_state(shown);
        let footer = FooterData {
            model: Some("qwen3-8b".into()),
            provider: Some("llama-swap".into()),
            ..FooterData::default()
        };
        stats
            .borders(&footer, false, 120)
            .top
            .iter()
            .flat_map(|item| item.segments.iter().map(|seg| seg.text.clone()))
            .collect()
    }

    #[test]
    fn a_local_model_that_is_starting_or_stopping_says_so_on_the_frame() {
        assert!(top(None).contains("qwen3-8b"));
        assert!(!top(None).contains("starting"), "an idle local model looks idle");
        let starting = top(Some(ModelState {
            state: StateName::Loading,
            detail: Some("starting (llama-swap)".into()),
        }));
        assert!(starting.contains("loading: starting (llama-swap)"), "{starting}");
        let stopping = top(Some(ModelState {
            state: StateName::Stopping,
            detail: Some("llama-swap".into()),
        }));
        assert!(stopping.contains("stopping: llama-swap"), "{stopping}");
    }
}

#[cfg(test)]
mod run_tests {
    use super::*;
    use spidair_types::AssistantMessage;

    fn response(input: u64, output: u64) -> Message {
        Message::Assistant(AssistantMessage {
            usage: Usage {
                input,
                output,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        })
    }

    fn end(stats: &mut Stats, msg: Message, now: Instant) {
        stats.on_agent(&AgentEvent::MessageEnd { message: Box::new(msg) }, now);
    }

    #[test]
    fn tokens_are_per_run_and_timing_follows_the_stream() {
        let t0 = Instant::now();
        let mut stats = Stats::new(t0);
        stats.on_agent(&AgentEvent::AgentStart, t0);
        end(&mut stats, response(10, 100), t0 + Duration::from_millis(500));
        let input = stats.input(&FooterData::default(), false);
        assert_eq!((input.tokens_in, input.tokens_out), (10.0, 100.0));
        stats.on_agent(
            &AgentEvent::AgentEnd { messages: Vec::new() },
            t0 + Duration::from_secs(1),
        );
        stats.on_agent(&AgentEvent::AgentStart, t0 + Duration::from_secs(2));
        let input = stats.input(&FooterData::default(), false);
        assert_eq!(
            (input.tokens_in, input.tokens_out),
            (0.0, 0.0),
            "the next run starts at zero"
        );
        assert_eq!(
            input.last_run_ms,
            Some(1000),
            "the last run stays frozen until the next one ends"
        );
    }

    #[test]
    fn ttft_and_thinking_follow_the_stream_events() {
        let t0 = Instant::now();
        let mut stats = Stats::new(t0);
        let start = AgentEvent::MessageStart {
            message: Box::new(response(0, 0)),
        };
        stats.on_agent(&start, t0);
        stats.on_agent(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::ThinkingStart { content_index: 0 },
            },
            t0 + Duration::from_millis(100),
        );
        stats.on_agent(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::ThinkingDelta {
                    content_index: 0,
                    delta: "abcdefgh".into(),
                },
            },
            t0 + Duration::from_millis(300),
        );
        let input = stats.input(&FooterData::default(), false);
        assert_eq!(input.thinking_tokens, Some(2.0), "8 characters are 2 estimated tokens");
        assert_eq!(
            input.timing.and_then(|t| t.ttft_ms),
            Some(300.0),
            "the first delta ends the wait"
        );
        stats.on_agent(
            &AgentEvent::MessageUpdate {
                assistant_message_event: AssistantEvent::ThinkingEnd {
                    content_index: 0,
                    thinking_signature: None,
                    redacted: None,
                },
            },
            t0 + Duration::from_millis(400),
        );
        assert_eq!(stats.input(&FooterData::default(), false).thinking_tokens, None);
        end(&mut stats, response(5, 7), t0 + Duration::from_millis(900));
        let input = stats.input(&FooterData::default(), false);
        assert_eq!(input.latest.map(|l| l.input), Some(5.0));
        assert_eq!(
            input.timing.and_then(|t| t.ttft_ms),
            Some(300.0),
            "the finished response keeps its timing"
        );
    }

    /// A git read that finds the status already shown is not a change: the prompt frame is not drawn again for it.
    #[test]
    fn a_git_read_that_finds_the_same_status_is_not_a_change() {
        let mut stats = Stats::new(Instant::now());
        let main = GitStatus {
            branch: Some("main".into()),
            changed: 2,
            added: 0,
            deleted: 0,
        };
        assert_eq!(
            stats.adopt_git(main.clone()),
            Some(main.clone()),
            "a new status is a change"
        );
        assert_eq!(stats.adopt_git(main.clone()), None, "the same status again is not");
        assert_eq!(stats.git_quiet, 1, "and counts as a quiet read");
        let dirtier = GitStatus { deleted: 1, ..main };
        assert!(stats.adopt_git(dirtier).is_some(), "a changed count is a change");
    }
}
