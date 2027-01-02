//! The voice answer to an approval question (design 10.1 to 10.3): the question is read by the voice line, then listened
//! for, and each utterance is judged against the closed set of the question (in `spidair-voice`). One question at a time
//! per bridge (a second question of the turn waits for the first). While away mode is on no question is answered by voice
//! (VM-77). Every voice answer is logged once through the sink, with its rule and outcome and never its words (VM-79).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use spidair_bash::{Kind, Piece, Redirect, Script, Stage, Target, Word};
use spidair_types::BoxFuture;
use spidair_voice::answer::{Ask, Pick, ask_for_rule};
pub use spidair_voice::question::HeardAs;
use spidair_voice::question::{
    ANSWER_WINDOW_MS, Heard, Outcome, Question, Readout, Step, Ticket, Turn, approval_text, destructive_text,
    names_line, secret_text,
};

use crate::{Answer, AskBridge, AskRequest};

/// What the voice is doing with the question on screen. Speech is taken only while it is [`VoicePhase::Listening`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePhase {
    /// The question is being read (or waits behind what is still spoken).
    Reading,
    /// The read-back after the first accept is being said.
    ReadingBack,
    /// A re-ask is being said.
    AskingAgain,
    /// An answer is taken now.
    Listening,
    /// The question could not be said: the screen alone answers it.
    GaveUp,
}

/// The state of a question asked by voice, as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceStatus {
    /// A destructive question: it takes two accepts.
    pub two_step: bool,
    /// The first accept is in: the second is asked for.
    pub second: bool,
    /// What the voice does now.
    pub phase: VoicePhase,
    /// The last utterance heard for this question, and what was made of it.
    pub heard: Option<(String, HeardAs)>,
    /// What the question is about, in words ("Delete build-cache"), as it is read out.
    pub about: String,
}

/// The voice channel the bridge speaks and listens on. The helper and the TUI implement it; the bridge only sees these
/// calls. Times are on the channel's clock, in ms.
pub trait VoiceLine: Send + Sync {
    /// The channel's clock now.
    fn now_ms(&self) -> u64;
    /// A question starts: utterances that begin from now on go to it.
    fn open(&self);
    /// The question is over however it ended: its speech stops, and utterances go to the agent again.
    fn close(&self);
    /// Speaks `text`; resolves when its audio has ended (or was stopped). True only when the line was played to its end.
    fn say(&self, text: &str) -> BoxFuture<'_, bool>;
    /// Speaks `text` without waiting for its audio.
    fn tell(&self, text: &str);
    /// The question's state changed: shown on the screen.
    fn status(&self, status: &VoiceStatus);
    /// Resolves at `at_ms` on the channel's clock.
    fn wait_until(&self, at_ms: u64) -> BoxFuture<'_, ()>;
    /// The next utterance captured before `until_ms`, or `None` when that time passes first.
    fn next_utterance(&self, until_ms: u64) -> BoxFuture<'_, Option<Heard>>;
}

/// What one voice answer came to (VM-79).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceOutcome {
    /// Allowed.
    Allow,
    /// Denied.
    Deny,
    /// The first accept of a destructive question: the question asks for the second one.
    Confirm,
    /// Not an answer; the question asks again.
    ReAsk,
    /// No answer within the window.
    Timeout,
    /// An utterance that was not taken as an answer, and why.
    NotTaken(HeardAs),
}

/// One voice answer for `spidair.log`: the rule id, the call's key text (hashed by the writer, never written), the
/// outcome and the time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceLog {
    /// The guard rule id, or `approve` for an approval question.
    pub rule: String,
    /// The call's key text (tool and command).
    pub command: String,
    /// The outcome.
    pub outcome: VoiceOutcome,
    /// When, in ms on the channel's clock.
    pub at_ms: u64,
}

/// Where voice answers are logged.
pub type LogSink = Arc<dyn Fn(VoiceLog) + Send + Sync>;

/// How often a question waiting for its turn looks again, in ms.
const TURN_POLL_MS: u64 = 100;

/// The voice channel as an [`AskBridge`]: one question at a time, read aloud, answered from the closed sets.
pub struct VoiceBridge {
    line: Arc<dyn VoiceLine>,
    away: Arc<AtomicBool>,
    log: LogSink,
    turn: Mutex<Turn>,
}

impl VoiceBridge {
    /// A bridge over `line`. While `away` is set, no question is answered by voice (VM-77).
    #[must_use]
    pub fn new(line: Arc<dyn VoiceLine>, away: Arc<AtomicBool>, log: LogSink) -> Self {
        Self {
            line,
            away,
            log,
            turn: Mutex::new(Turn::default()),
        }
    }

    fn turn(&self) -> std::sync::MutexGuard<'_, Turn> {
        self.turn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, rule: &str, command: &str, outcome: VoiceOutcome) {
        (self.log)(VoiceLog {
            rule: rule.to_owned(),
            command: command.to_owned(),
            outcome,
            at_ms: self.line.now_ms(),
        });
    }

    /// Says `text` once. An utterance that arrives while it is said began before listening: the screen is told at once.
    async fn say_once(&self, asked: &mut Asked<'_>, text: &str) -> bool {
        let mut said = self.line.say(text);
        loop {
            tokio::select! {
                biased;
                played = &mut said => return played,
                heard = self.line.next_utterance(self.line.now_ms() + ANSWER_WINDOW_MS) => {
                    let Some(heard) = heard else { break };
                    self.not_taken(asked, heard.text, HeardAs::NotListening);
                }
            }
        }
        said.await
    }

    /// Tells why the question ignored `heard`, when it was an utterance.
    fn ignored(&self, question: &Question, asked: &mut Asked<'_>, heard: Option<Heard>) {
        if let Some(heard) = heard {
            let why = question.why_ignored(&heard);
            self.not_taken(asked, heard.text, why);
        }
    }

    fn not_taken(&self, asked: &mut Asked<'_>, text: String, why: HeardAs) {
        self.record(asked.rule, asked.command, VoiceOutcome::NotTaken(why));
        asked.status.heard = Some((text, why));
        self.line.status(&asked.status);
    }

    /// Reads `text` aloud in `phase`, then opens listening when its audio has ended. A line that was not played to its end is
    /// said once more. When the second try is not played to its end either, the question gives up its voice: the line is
    /// closed (the user's words go to the agent again), and the question stays pending, so the screen decides alone. It
    /// ends when the screen's answer drops this future.
    async fn read_line(
        &self,
        question: &Question,
        hold: &Hold<'_>,
        asked: &mut Asked<'_>,
        phase: VoicePhase,
        text: &str,
    ) {
        asked.status.phase = phase;
        self.line.status(&asked.status);
        if self.say_once(asked, text).await || self.say_once(asked, text).await {
            question.audio_ended(self.line.now_ms());
            if let Some(from) = question.listen_from() {
                self.line.wait_until(from).await;
            }
            asked.status.phase = VoicePhase::Listening;
            self.line.status(&asked.status);
            return;
        }
        asked.status.phase = VoicePhase::GaveUp;
        self.line.status(&asked.status);
        hold.close();
        std::future::pending::<()>().await;
    }

    async fn run(&self, req: AskRequest) -> Answer {
        if self.away.load(Ordering::SeqCst) {
            return Answer::Deny;
        }
        // the logged rule is the guard's, or `approve`: nothing is read from the text of the call (VM-79)
        let rule = req.rule.clone().unwrap_or_else(|| "approve".to_owned());
        let command = command_of(&req);
        // A shell call (the approval of the shell tool, or a guard question about one) is read for what it deletes, resets,
        // force-pushes or overwrites (VM-74). A command that cannot be read is destructive when in doubt.
        let shell = if req.tool == SHELL_TOOL {
            Some(shell_rule_of(&req, &command))
        } else {
            None
        }
        .flatten();
        // a guard question is never an approval: an unrecognised rule is asked as a destructive command (VM-74)
        let (ask, read_as) = match (&req.rule, shell) {
            (_, Some(found)) => (Ask::Destructive, found.to_owned()),
            (Some(guard), None) => (ask_for_rule(guard).unwrap_or(Ask::Destructive), guard.clone()),
            (None, None) => (
                Ask::Approval {
                    session: req.offers_session,
                },
                String::new(),
            ),
        };
        let text = question_text(&req, ask, &read_as, &command);
        let question = Question::new(&text.text, &text.subject, ask);
        let ticket = self.turn().ticket();
        // the place in the line is given back however this future ends, so a dropped question cannot hold the line
        let _seat = Seat {
            turn: &self.turn,
            ticket,
        };
        while !self.turn().try_start(ticket) {
            let now = self.line.now_ms();
            self.line.wait_until(now + TURN_POLL_MS).await;
        }
        // declared after the seat, so the line is closed before the place is given back, however this future ends
        let hold = Hold::start(&*self.line);
        let asked = Asked {
            rule: &rule,
            command: &req.pattern,
            status: VoiceStatus {
                two_step: ask == Ask::Destructive,
                second: false,
                phase: VoicePhase::Reading,
                heard: None,
                about: text.subject.clone(),
            },
        };
        self.converse(&question, &hold, asked, &text.text).await
    }

    /// Reads the question, then judges each utterance until the question is decided.
    async fn converse(&self, question: &Question, hold: &Hold<'_>, mut asked: Asked<'_>, text: &str) -> Answer {
        self.read_line(question, hold, &mut asked, VoicePhase::Reading, text)
            .await;
        loop {
            let deadline = question
                .deadline()
                .unwrap_or_else(|| self.line.now_ms() + ANSWER_WINDOW_MS);
            let (step, heard) = match self.line.next_utterance(deadline).await {
                // away mode is checked again before an utterance is acted on: nothing is allowed by voice while away (VM-77)
                Some(_) if self.away.load(Ordering::SeqCst) => (Step::Ignored, None),
                Some(heard) => (question.utterance(&heard), Some(heard)),
                None => (question.tick(deadline), None),
            };
            match step {
                Step::Ignored => self.ignored(question, &mut asked, heard),
                Step::ReAsk { line } => {
                    self.record(asked.rule, asked.command, VoiceOutcome::ReAsk);
                    asked.status.heard = heard.map(unanswered);
                    self.read_line(question, hold, &mut asked, VoicePhase::AskingAgain, &line)
                        .await;
                }
                Step::Confirm { line } => {
                    self.record(asked.rule, asked.command, VoiceOutcome::Confirm);
                    asked.status.second = true;
                    asked.status.heard = heard.map(|heard| (heard.text, HeardAs::FirstAccept));
                    self.read_line(question, hold, &mut asked, VoicePhase::ReadingBack, &line)
                        .await;
                }
                Step::Decided { outcome, line } => {
                    return self.finish(hold, asked.rule, asked.command, outcome, &line);
                }
            }
        }
    }
}

impl VoiceBridge {
    /// Logs the decided question, closes the line, speaks its last line (when it has one, not waited for) and returns the
    /// answer. The line is closed before the last line: a click after the decision cannot allow what was refused by voice.
    fn finish(&self, hold: &Hold<'_>, rule: &str, command: &str, outcome: Outcome, line: &str) -> Answer {
        let voice = match outcome {
            Outcome::Allow(_) => VoiceOutcome::Allow,
            Outcome::Deny => VoiceOutcome::Deny,
            Outcome::Timeout => VoiceOutcome::Timeout,
        };
        self.record(rule, command, voice);
        hold.close();
        if !line.is_empty() {
            self.line.tell(line);
        }
        answer_of(outcome)
    }
}

impl AskBridge for VoiceBridge {
    fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
        Box::pin(async move { self.run(req).await })
    }
}

/// An utterance that got a re-ask, and why it was no answer.
fn unanswered(heard: Heard) -> (String, HeardAs) {
    let why = if heard.low_confidence {
        HeardAs::Unclear
    } else {
        HeardAs::NotAnAnswer
    };
    (heard.text, why)
}

/// A question being asked: what its log lines name, and what the screen is told.
struct Asked<'a> {
    rule: &'a str,
    command: &'a str,
    status: VoiceStatus,
}

/// A place in the turn's line, held by a question's future. When the future ends, or is dropped part way, the place is
/// given back, so the questions after it go on.
struct Seat<'a> {
    turn: &'a Mutex<Turn>,
    ticket: Ticket,
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.turn
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .finish(self.ticket);
    }
}

/// A question's hold on the voice line: opened when its turn starts, closed once: by [`Hold::close`] when it is decided,
/// or when it is dropped (a dropped question closes too, and only if it was opened).
struct Hold<'a> {
    line: &'a dyn VoiceLine,
    open: AtomicBool,
}

impl<'a> Hold<'a> {
    fn start(line: &'a dyn VoiceLine) -> Self {
        line.open();
        Self {
            line,
            open: AtomicBool::new(true),
        }
    }

    fn close(&self) {
        if self.open.swap(false, Ordering::SeqCst) {
            self.line.close();
        }
    }
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.close();
    }
}

/// The answer the approver acts on for a decided question. Only the approval picks allow: the thinking and cache-bust
/// picks ("keep the level", "not yet", ...) are not answers to a tool call and deny it (VM-81).
fn answer_of(outcome: Outcome) -> Answer {
    match outcome {
        Outcome::Allow(Pick::Once) => Answer::AllowOnce,
        Outcome::Allow(Pick::Session) => Answer::AllowSession,
        Outcome::Allow(_) | Outcome::Deny => Answer::Deny,
        Outcome::Timeout => Answer::TimedOut(Duration::from_millis(ANSWER_WINDOW_MS)),
    }
}

/// The command a question is about: a guard question's command (its key is `rule tool command`, so the command is what
/// follows that prefix), or else a shell approval's whole command (its detail, which the approver keeps whole). Only a
/// shell or guard question reads it. The summary is never read: a backtick in a command does not cut it.
fn command_of(req: &AskRequest) -> String {
    if req.rule.is_some() {
        // the key's rule need not be `rule`: a guard question with several rules is keyed by its worst one
        let prefix = format!(" {} ", req.tool);
        return req
            .pattern
            .split_once(&prefix)
            .map_or_else(|| req.pattern.clone(), |(_, command)| command.to_owned());
    }
    req.detail.clone()
}

/// The rule of the destructive part of a shell question's command, or `None` when it has none. A shell approval with no
/// detail has no command the reader can see: it is unreadable, so destructive when in doubt.
fn shell_rule_of(req: &AskRequest, command: &str) -> Option<&'static str> {
    if req.rule.is_none() && req.detail.trim().is_empty() {
        return Some(DOUBT);
    }
    shell_rule(command)
}

/// The shell tool's name: its approvals are read for what they delete, reset or force-push (VM-74).
const SHELL_TOOL: &str = "bash";
/// The word of an argument the shell reader cannot know (a variable, a substitution): the program or the text it runs is
/// not known, so the command is destructive when in doubt.
const UNKNOWN: &str = "\u{1}unknown";
/// Commands that run another command given to them (`sudo rm x`, `xargs rm`, `eval`): what follows them is read too.
const WRAPPERS: &[&str] = &[
    "sudo", "doas", "env", "command", "exec", "builtin", "nohup", "nice", "ionice", "time", "timeout", "stdbuf",
    "setsid", "busybox", "xargs", "parallel", "eval", "flock", "setarch", "fakeroot", "chronic",
];
/// The shells: `sh -c "text"` runs the text, which is read too.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];
/// The rule a command that cannot be read is asked under: destructive when in doubt, and read out as that, not as known.
const DOUBT: &str = "shell.unparsed";
/// How deep the shell reader goes into substitutions and `sh -c` texts before it gives up (destructive).
const DEPTH_LIMIT: usize = 8;

/// The rule of the destructive command in a shell command, or `None` when the command does not delete, reset, force-push or
/// overwrite: `rm`, `rmdir`, `unlink`, `shred`, `truncate`, `dd`, `mkfs*`, `find -delete`, `git reset`, `git clean`, `git push` with a
/// force (`-f`, `--force*`, `--mirror`, a `+` refspec) or a delete (`--delete`, `-d`, a `:` refspec), and the git
/// commands that discard or drop (see [`git_rule`]). A redirection that truncates a file is destructive too (`> notes.txt`,
/// `&>`, `>|`), but not to a device or a descriptor. Read behind wrappers, paths, `xargs`, `eval`, `sh -c`, substitutions and
/// every simple command of a line. A command the reader cannot read, and a shell, interpreter or remote command that runs
/// text it is not given to read, is destructive (`shell.unparsed`).
#[must_use]
pub fn shell_rule(command: &str) -> Option<&'static str> {
    match spidair_bash::parse(command) {
        Ok(script) => script_rule(&script, 0),
        Err(_) => Some(DOUBT),
    }
}

/// Programs that run the text they are given (a command string, a program in their own language, a file of commands),
/// which the reader cannot see: destructive when in doubt, whatever their arguments.
#[rustfmt::skip]
const UNREADABLE: &[&str] = &[
    "ssh", "su", "runuser", "watch", "awk", "gawk", "mawk", "nawk", "sed", "gsed", "script", "expect", "tclsh", "wish",
    "fish", "csh", "tcsh", "ash", "pwsh", "powershell", "screen", "tmux", "at", "batch", "crontab", "systemd-run",
    "chroot", "unshare", "nsenter", "newgrp", "sg", "pkexec", "chrt", "taskset", "prlimit", "strace", "ltrace",
    "setpriv", "unbuffer", "vi", "vim", "nvim", "ex", "ed", "emacs", "gdb", "lldb", "sqlite3", "psql", "mysql", "deno",
    "bun", "Rscript", "julia", "source", "alias", "mapfile", "readarray", "coproc", "compgen", "complete", "bind",
    "fc",
];
/// Interpreters: run code given inline (`-c`, `-e`, ...) or read it from stdin (`-`, a pipe, no script).
const INTERPRETERS: &[&str] = &["python", "perl", "ruby", "node", "php", "lua"];
/// Container and cluster tools: `exec` runs a command inside, which the reader cannot see.
const EXEC_TOOLS: &[&str] = &["docker", "podman", "kubectl"];
/// The actions of `find` that run a command: the command follows them up to `;` or `+`.
const EXEC_ACTIONS: &[&str] = &["-exec", "-execdir", "-ok", "-okdir"];
/// `find`'s placeholder for the file, in an exec action: literal text, though the shell reads its braces as a list.
const FIND_FILE: &str = "{}";
/// The rule of a truncating redirection (`> notes.txt`).
const OVERWRITE: &str = "redirect.overwrite";
/// Targets a redirection may write to without losing a file: the devices, and a descriptor (`2>&1`).
const HARMLESS_TARGETS: &[&str] = &["/dev/null", "/dev/stdout", "/dev/stderr", "/dev/tty"];

fn script_rule(script: &Script, depth: usize) -> Option<&'static str> {
    script.pipelines.iter().find_map(|pipeline| {
        pipeline
            .stages
            .iter()
            .enumerate()
            // a stage after a `|` reads a pipe: `echo x | python3` runs what it is given
            .find_map(|(at, stage)| stage_rule(stage, depth, at > 0))
    })
}

fn stage_rule(stage: &Stage, depth: usize, fed: bool) -> Option<&'static str> {
    if depth > DEPTH_LIMIT {
        return Some(DOUBT);
    }
    if let Some(rule) = stage
        .substitutions()
        .into_iter()
        .find_map(|sub| script_rule(&sub.script, depth + 1))
    {
        return Some(rule);
    }
    // a redirection truncates whatever the command is, also a compound command and a line with no program
    if let Some(rule) = stage.redirects.iter().find_map(redirect_rule) {
        return Some(rule);
    }
    if stage.kind != Kind::Command {
        return None;
    }
    let words: Vec<Option<String>> = stage
        .words
        .iter()
        .map(|word| word.literal().or_else(|| find_file(word)))
        .collect();
    // assignments in front (`A=1 rm x`) are not the program
    let skip = words
        .iter()
        .take_while(|word| word.as_deref().is_some_and(is_assignment))
        .count();
    // a value may be a command a program runs later (`GIT_PAGER='rm x' git log`)
    if let Some(rule) = words[..skip].iter().flatten().find_map(|word| {
        let (_, value) = word.split_once('=')?;
        value
            .contains(char::is_whitespace)
            .then(|| spidair_bash::parse(value).ok())?
            .and_then(|script| script_rule(&script, depth + 1))
    }) {
        return Some(rule);
    }
    let args: Vec<String> = words[skip..]
        .iter()
        .map(|word| word.clone().unwrap_or_else(|| UNKNOWN.to_owned()))
        .collect();
    if fed && program_name(&args).is_some_and(|name| SHELLS.contains(&name) || is_interpreter(name)) {
        return Some(DOUBT);
    }
    // `. file` is `source file`; only as the program, since `.` is a common argument (`find .`)
    if args.first().is_some_and(|program| program == ".") {
        return Some(DOUBT);
    }
    command_rule(&args, depth)
}

/// The rule of a redirection that truncates a file: `>`, `>|` and `&>` to anything but a device, and `>&` to a file (not to a
/// descriptor such as `2>&1`). `>>` appends and is not destructive.
fn redirect_rule(redirect: &Redirect) -> Option<&'static str> {
    let Target::Word(word) = &redirect.target else {
        return None;
    };
    let truncates = match redirect.operator.as_str() {
        ">" | ">|" | "&>" => true,
        // a descriptor is a number (`2>&1`) or `-` (close); a word that is not known is a file, when in doubt
        ">&" => !word
            .literal()
            .is_some_and(|text| text == "-" || text.chars().all(|c| c.is_ascii_digit())),
        _ => false,
    };
    let harmless = word
        .literal()
        .is_some_and(|text| HARMLESS_TARGETS.contains(&text.as_str()));
    (truncates && !harmless).then_some(OVERWRITE)
}

/// The word `{}` alone: `find`'s file placeholder, which is text and not an unknown word.
fn find_file(word: &Word) -> Option<String> {
    match word.pieces.as_slice() {
        [Piece::Text { text, quoted: false }] if text == FIND_FILE => Some(FIND_FILE.to_owned()),
        _ => None,
    }
}

/// `NAME=value` or `NAME+=value`: a word that sets a variable for the command.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let name = name.strip_suffix('+').unwrap_or(name);
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The name of the program of a simple command: its last path part, without the arguments.
fn program_name(args: &[String]) -> Option<&str> {
    let program = args.first()?;
    Some(program.rsplit('/').next().unwrap_or(program))
}

/// An interpreter, by its name with any version (`python3.12`, `perl5`).
fn is_interpreter(name: &str) -> bool {
    let bare = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    INTERPRETERS.contains(&bare)
}

/// An interpreter that runs code it is given inline (`-c`, `-e`, `-E`, `-r`, `-p`, `--eval`, `--print`), reads its code
/// from stdin (`-`), or has no script to run (it reads stdin). Destructive when in doubt.
fn interpreter_rule(rest: &[String]) -> Option<&'static str> {
    let inline = rest.iter().any(|arg| {
        arg == "-"
            || arg.starts_with("--eval")
            || arg.starts_with("--print")
            || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(['c', 'e', 'E', 'r', 'p']))
    });
    let script = rest.iter().any(|arg| !arg.starts_with('-'));
    (inline || !script).then_some(DOUBT)
}

/// The rule of a command that an option of `env`, `flock`, `tar` or `rsync` gives: the program alone does not say it.
fn option_rule(name: &str, rest: &[String], depth: usize) -> Option<&'static str> {
    let any = |prefixes: &[&str]| {
        rest.iter()
            .any(|a| a == UNKNOWN || prefixes.iter().any(|p| a.starts_with(p)))
    };
    let runs = match name {
        "env" => return env_split_rule(rest, depth),
        // `flock -c'rm x'`: a command line attached to its option is not read
        "flock" => rest
            .iter()
            .any(|a| a.starts_with("--command=") || (a.starts_with("-c") && a.len() > 2)),
        "tar" => any(&[
            "--to-",
            "--checkpoint",
            "--use",
            "--rm",
            "--remove",
            "--info",
            "--new-v",
            "--rsh",
            "-I",
        ]),
        "rsync" => any(&["-e", "--rsh", "--del", "--remove"]),
        _ => false,
    };
    runs.then_some(DOUBT)
}

/// The rule of a command line given as text to a program that runs it.
fn line_rule(text: &str, depth: usize) -> Option<&'static str> {
    match spidair_bash::parse(text) {
        Ok(script) => script_rule(&script, depth + 1),
        Err(_) => Some(DOUBT),
    }
}

/// `sh -c TEXT` (also `-lc`): the text is a command line of its own, and it is the first operand after `-c`, behind any
/// more options and `--`. A shell without `-c`, and an option that is not understood, are doubt.
fn shell_text_rule(rest: &[String], depth: usize) -> Option<&'static str> {
    const FLAGS: &str = "abcefhiklmnprstuvxBCEHPT";
    let is_option = |arg: &str| arg.len() > 1 && arg.starts_with(['-', '+']);
    let Some(at) = rest
        .iter()
        .position(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains('c'))
    else {
        return Some(DOUBT);
    };
    // before `-c`: only options, and the names that `-o` and `-O` take
    let operand_before = (0..at).any(|i| !(is_option(&rest[i]) || i > 0 && rest[i - 1].ends_with(['o', 'O'])));
    if operand_before || rest[at].contains(['o', 'O']) {
        return Some(DOUBT);
    }
    // the word with `-c` is read like any other option: a letter that is not understood is doubt
    let mut words = rest[at..].iter();
    let text = loop {
        match words.next() {
            // a lone `-` ends the options like `--`; what a lone `+` does differs, so it is not guessed
            Some(arg) if arg == "--" || arg == "-" => break words.next(),
            Some(arg) if arg == "+" => return Some(DOUBT),
            Some(arg) if is_option(arg) => {
                if !arg[1..].chars().all(|c| FLAGS.contains(c)) {
                    return Some(DOUBT);
                }
            }
            other => break other,
        }
    };
    match text {
        Some(text) => line_rule(text, depth),
        None => Some(DOUBT),
    }
}

/// `trap ACTION SIGNAL...` runs its action later: the action is read as a command line.
fn trap_rule(rest: &[String], depth: usize) -> Option<&'static str> {
    let action = match rest.first().map(String::as_str) {
        Some("--") => rest.get(1)?,
        Some("-p" | "-l" | "-") | None => return None,
        Some(option) if option.starts_with('-') => return Some(DOUBT),
        Some(_) => &rest[0],
    };
    if action == UNKNOWN {
        return Some(DOUBT);
    }
    line_rule(action, depth)
}

/// `env -S TEXT` splits its text by rules of its own: a text with an escape or a variable, and an option form that is not
/// understood, are doubt; a text attached to the option (`-Srm`) is read with the words after it.
fn env_split_rule(rest: &[String], depth: usize) -> Option<&'static str> {
    rest.iter().enumerate().find_map(|(at, arg)| {
        let attached = if let Some(text) = arg.strip_prefix("--split-string=") {
            text
        } else if let Some(text) = arg.strip_prefix("-S") {
            text
        } else if arg == "--split-string" {
            ""
        } else if arg.starts_with("--s") || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('S')) {
            return Some(DOUBT);
        } else {
            return None;
        };
        let text = if attached.is_empty() {
            rest.get(at + 1)?.clone()
        } else {
            std::iter::once(attached)
                .chain(rest[at + 1..].iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        };
        if text.contains(['\\', '$']) || text == UNKNOWN {
            return Some(DOUBT);
        }
        line_rule(&text, depth)
    })
}

/// The rule of the command a wrapper runs: each word after it is tried as a command (`sudo -u root rm x`, `xargs -I{} rm {}`,
/// `find . -exec rm {} ;`). A word that is one argument with whitespace in it is a command line of its own (`env -S 'rm x'`,
/// `parallel 'rm {}' ::: a`), read as one. For a wrapper that runs what it is given (`unknown_is_doubt`), a word the reader
/// cannot know is destructive, wherever it stands: it may be the program (`sudo -u root $CMD`). For `find`, an unknown word is
/// an argument, which is not read (`find . -name *.rs`).
fn after_wrapper(args: &[String], depth: usize, unknown_is_doubt: bool) -> Option<&'static str> {
    if unknown_is_doubt && args.iter().skip(1).any(|arg| arg == UNKNOWN) {
        return Some(DOUBT);
    }
    (1..args.len()).find_map(|at| {
        let word = &args[at];
        if word.contains(char::is_whitespace) {
            // `env -S 'rm x'` and `env --split-string=rm\ x` carry the command line in the option's value. A word that
            // reads as nothing destructive does not end the search: the next word is read.
            let text = word
                .strip_prefix("--split-string=")
                .or_else(|| word.strip_prefix("-S"))
                .unwrap_or(word);
            let read = match spidair_bash::parse(text) {
                Ok(script) => script_rule(&script, depth + 1),
                Err(_) => unknown_is_doubt.then_some(DOUBT),
            };
            if let Some(rule) = read {
                return Some(rule);
            }
            return None;
        }
        if args[at] == UNKNOWN {
            return unknown_is_doubt.then_some(DOUBT);
        }
        command_rule(&args[at..], depth + 1)
    })
}

/// The rule of one simple command: its program is read by its name (the last part of its path), then its arguments.
fn command_rule(args: &[String], depth: usize) -> Option<&'static str> {
    let (program, rest) = args.split_first()?;
    if program == UNKNOWN {
        return Some(DOUBT);
    }
    if depth > DEPTH_LIMIT {
        return Some(DOUBT);
    }
    let name = program_name(args)?;
    if SHELLS.contains(&name) {
        return shell_text_rule(rest, depth);
    }
    if UNREADABLE.contains(&name) || (EXEC_TOOLS.contains(&name) && rest.iter().any(|arg| arg == "exec")) {
        return Some(DOUBT);
    }
    if is_interpreter(name) {
        // `python -m timeit` runs the code it is given
        if rest.windows(2).any(|pair| pair[0] == "-m" && pair[1] == "timeit") {
            return Some(DOUBT);
        }
        return interpreter_rule(rest);
    }
    if name == "eval" {
        // `eval` runs its words joined by spaces, read again as a command line; a word that is not known is doubt
        if rest.iter().any(|arg| arg == UNKNOWN) {
            return Some(DOUBT);
        }
        let words = match rest.first().map(String::as_str) {
            Some("--") => &rest[1..],
            Some(option) if option.starts_with('-') => return Some(DOUBT),
            _ => rest,
        };
        return line_rule(&words.join(" "), depth);
    }
    if name == "trap" {
        return trap_rule(rest, depth);
    }
    if let Some(rule) = option_rule(name, rest, depth) {
        return Some(rule);
    }
    if WRAPPERS.contains(&name) {
        return after_wrapper(args, depth, true);
    }
    if name == "find" && rest.iter().any(|arg| arg == "-delete") {
        return Some("find.delete");
    }
    if name == "find" {
        // `-exec rm`, `-execdir rm`, `-ok`, `-okdir`: the command after the action is read; a word after it that cannot be
        // read may be the program or its argument, so it is doubt
        let action = rest.iter().position(|arg| EXEC_ACTIONS.contains(&arg.as_str()));
        if let Some(at) = action {
            let unreadable = args[at + 2..]
                .iter()
                .any(|arg| arg == UNKNOWN || (arg.contains(char::is_whitespace) && spidair_bash::parse(arg).is_err()));
            if unreadable {
                return Some(DOUBT);
            }
        }
        return after_wrapper(args, depth, false);
    }
    // `fd -x`/`-X` runs a command for what it finds
    if name == "fd"
        && rest
            .iter()
            .any(|arg| matches!(arg.as_str(), "-x" | "-X" | "--exec" | "--exec-batch"))
    {
        return Some(DOUBT);
    }
    if name == "git" {
        return git_rule(args);
    }
    match name {
        // the read-out's verb: a delete (`rm.*`), a write to a device (`dd.*`, `mkfs.*`)
        "rm" | "rmdir" | "unlink" | "truncate" => Some("rm.approval"),
        "shred" => Some("shred.approval"),
        "dd" => Some("dd.approval"),
        _ if name.starts_with("mkfs") => Some("mkfs.approval"),
        _ => None,
    }
}

/// The git subcommands that lose work: an unknown word in their arguments may be the option or the path that makes them lose it.
const HIDING_SUBS: &[&str] = &[
    "checkout",
    "restore",
    "switch",
    "branch",
    "stash",
    "tag",
    "worktree",
    "update-ref",
    "reflog",
];

/// `git checkout` of paths without `--` is two-step (`git checkout HEAD notes.txt`, `git checkout notes.txt`), and so are the
/// path options (`-p`, `--ours`, `--theirs`, `--pathspec-from-file`), `-f`, `-B`, `--` and a `.` pathspec. Otherwise one plain
/// word that is a branch (`main`) is one step, and so is a new branch with its start point (`-b x main`, `--track origin/x`):
/// with `-b`, `--orphan` or `--track` the first word is the name and a second is the start point; a third word is a path.
fn checkout_rule(rest: &[String]) -> bool {
    let has = |flag: &str| rest.iter().any(|arg| arg == flag);
    let short = |letter: char| {
        rest.iter()
            .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(letter))
    };
    let forced = has("--")
        || has("--force")
        || has("--ours")
        || has("--theirs")
        || has("--patch")
        || rest.iter().any(|arg| arg.starts_with("--pathspec-from-file"))
        || short('f')
        || short('p')
        || short('B');
    if forced || has(".") {
        return true;
    }
    let words: Vec<&String> = rest.iter().filter(|arg| !arg.starts_with('-')).collect();
    if short('b') || has("--orphan") || has("--track") || short('t') {
        return words.len() > 2;
    }
    match words.as_slice() {
        [] => false,
        [one] => ['.', '/', '*', ':'].iter().any(|c| one.contains(*c)),
        _ => true,
    }
}

/// Whether the global option at `at` is a setting that may be a command git runs (`-c alias.x=!rm`, `-c core.pager=...`).
fn is_command_setting(args: &[String], at: usize) -> bool {
    if args[at].starts_with("--config-env") {
        return true;
    }
    let setting = args.get(at + 1).filter(|_| args[at] == "-c");
    setting.is_some_and(|value| {
        let value = value.to_ascii_lowercase();
        value == UNKNOWN || value.starts_with("alias.") || value.starts_with("core.") || value.contains('!')
    })
}

/// Whether the git subcommand runs a command it is given, in this form.
fn runs_given_command(sub: &str, rest: &[String]) -> bool {
    let has = |flag: &str| rest.iter().any(|arg| arg == flag);
    let option = |letter: char, long: &str| {
        rest.iter().any(|arg| {
            arg.starts_with(long) || (arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(letter))
        })
    };
    match sub {
        "filter-branch" | "for-each-repo" => true,
        "submodule" => has("foreach"),
        "bisect" => has("run"),
        "rebase" => option('x', "--ex"),
        "difftool" | "mergetool" => option('x', "--ext"),
        _ => false,
    }
}

/// `git [global options] SUB ARGS`: the commands that discard, drop or delete (see the rule ids below). Each is destructive
/// only in the form that loses something: `git restore --staged a` and `git checkout main` are one-step.
fn git_rule(args: &[String]) -> Option<&'static str> {
    let mut at = 1;
    while let Some(arg) = args.get(at) {
        if ["-C", "-c", "--git-dir", "--work-tree", "--namespace"].contains(&arg.as_str()) {
            at += 2;
        } else if arg.starts_with('-') {
            at += 1;
        } else {
            break;
        }
    }
    let sub = args.get(at)?;
    let rest = &args[at + 1..];
    let has = |flag: &str| rest.iter().any(|arg| arg == flag);
    // a letter of a short option, in any cluster (`-fd`)
    let short = |letter: char| {
        rest.iter()
            .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg[1..].contains(letter))
    };
    // the first word that is not an option (`git stash clear`, `git reflog expire`)
    let first = rest.iter().find(|arg| !arg.starts_with('-')).map(String::as_str);
    // a word the reader cannot know, in a subcommand that loses work, may be the option or the path that makes it lose it
    if HIDING_SUBS.contains(&sub.as_str()) && rest.iter().any(|arg| arg == UNKNOWN) {
        return Some(DOUBT);
    }
    if (1..at).any(|i| is_command_setting(args, i)) || runs_given_command(sub, rest) {
        return Some(DOUBT);
    }
    match sub.as_str() {
        UNKNOWN => Some(DOUBT),
        "reset" => Some("git.reset-hard"),
        "clean" => Some("rm.git-clean"),
        "push" => {
            let deletes = rest
                .iter()
                .any(|a| a == "--delete" || a == "-d" || a.starts_with(':') || a == UNKNOWN);
            let forces = rest.iter().any(|a| {
                a == "--mirror"
                    || a.starts_with("--force")
                    || a.starts_with('+')
                    || (a.starts_with('-') && !a.starts_with("--") && a.contains('f'))
                    || a == UNKNOWN
            });
            if deletes {
                Some("git.push-delete")
            } else if forces {
                Some("git.push-force")
            } else {
                None
            }
        }
        // `--staged` alone moves the index only; the work tree is what is lost otherwise
        "restore" => {
            let staged = has("--staged") || short('S');
            let worktree = has("--worktree") || short('W');
            (!staged || worktree).then_some("git.restore")
        }
        "checkout" => checkout_rule(rest).then_some("git.checkout"),
        "switch" => {
            let forced =
                has("--force") || has("--force-create") || has("--discard-changes") || short('f') || short('C');
            forced.then_some("git.switch")
        }
        "branch" => {
            // `-M` and `-C` overwrite the branch they name; `-D`, and `-d` with `-f`, delete it
            let moves = short('M')
                || short('C')
                || ((has("--move") || short('m') || has("--copy") || short('c')) && (has("--force") || short('f')));
            let deletes = short('D') || ((has("--delete") || short('d')) && (has("--force") || short('f')));
            if moves {
                Some("git.move-branch")
            } else if deletes {
                Some("git.branch")
            } else {
                None
            }
        }
        "stash" => matches!(first, Some("clear" | "drop")).then_some("git.stash"),
        "tag" => (has("--delete") || short('d')).then_some("git.tag"),
        "worktree" => (first == Some("remove") && (has("--force") || short('f'))).then_some("git.worktree"),
        "update-ref" => (has("--delete") || short('d')).then_some("git.update-ref"),
        "reflog" => matches!(first, Some("expire" | "delete")).then_some("git.reflog"),
        "rm" => Some("rm.git-rm"),
        _ => None,
    }
}

/// The read-out of a `git checkout` that discards. It names a target only when the target is certainly a path: the words
/// after `--` of a plain command. Any other word (a branch, a start point, a word before `--`) may be a branch, so it is
/// not named. The read-out is built here, not by `destructive_text`, which would name them.
fn checkout_readout(command: &str) -> Readout {
    let words: Vec<&str> = command.split_whitespace().collect();
    let plain = !command.contains(|c: char| "&|;<>()$`\"'\\*?[{}\n".contains(c));
    let targets = match words.iter().position(|w| *w == "--") {
        Some(at) if plain => names_line(&words[at + 1..].iter().map(|w| (*w).to_owned()).collect::<Vec<_>>()),
        _ => String::new(),
    };
    let subject = if targets.is_empty() {
        "Discard the changes in what the command on screen names".to_owned()
    } else {
        format!("Discard the changes in {targets}")
    };
    Readout {
        text: format!("{subject}. This is a destructive command. Shall I run it?"),
        subject,
    }
}

/// The read-out of a question, built by code from its ask and the parsed command (VM-70). The model writes none of it.
fn question_text(req: &AskRequest, ask: Ask, rule: &str, command: &str) -> Readout {
    match ask {
        Ask::Destructive if rule == "git.checkout" => checkout_readout(command),
        Ask::Destructive => destructive_text(rule, command),
        Ask::SecretThirdTry => secret_text(),
        // Thinking and bust questions are not asked through the approver; an approval text is the safe fallback.
        Ask::Approval { .. } | Ask::Thinking | Ask::Bust => approval_text(&req.summary),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_approval_picks_allow() {
        // "keep the level" and "not yet" are thinking and cache-bust picks: they never allow a tool call (VM-81)
        assert_eq!(answer_of(Outcome::Allow(Pick::Once)), Answer::AllowOnce);
        assert_eq!(answer_of(Outcome::Allow(Pick::Session)), Answer::AllowSession);
        for pick in [
            Pick::KeepLevel,
            Pick::NotYet,
            Pick::SwitchNow,
            Pick::CompactThenSwitch,
            Pick::GoAhead,
            Pick::CompactFirst,
        ] {
            assert_eq!(answer_of(Outcome::Allow(pick)), Answer::Deny, "{pick:?}");
        }
    }
}
