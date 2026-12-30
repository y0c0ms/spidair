//! `/rewind`: puts the files the agent edited back to their state before a chosen turn. A turn is one run (one user
//! prompt); the store is `spidair-checkpoint`, fed by its tool hook. The prompts are line-mode questions on the line
//! loop's input, behind [`Prompter`] so a TUI select can replace them. Files only: the conversation is not rewound.

use std::future::Future;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, MutexGuard, PoisonError};

use spidair_agent::ToolHook;
use spidair_checkpoint::{Checkpoints, RestoreReport, SharedCheckpoints, TurnInfo};
use tokio::io::AsyncBufRead;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::input::LineInput;

/// The longest prompt preview kept for a turn, in characters.
const PREVIEW_CHARS: usize = 60;

/// The checkpoints of one session: the store, and the tool hook that snapshots into it.
pub struct Rewind {
    /// The store: the turns begin and finish here, and `/rewind` lists, diffs and restores through it.
    pub store: SharedCheckpoints,
    /// The hook that snapshots the files `edit` and `write` are about to change. Compose it into the agent's hooks.
    pub hook: Arc<dyn ToolHook>,
}

/// Opens the checkpoints of the session file at `session_path` for the workspace `cwd`. They live in a directory
/// named like the session file without its extension, next to it.
pub fn open(session_path: &Path, cwd: &Path) -> spidair_checkpoint::Result<Rewind> {
    let store = spidair_checkpoint::open(&session_path.with_extension(""), cwd)?;
    let hook = spidair_checkpoint::hook(&store);
    Ok(Rewind { store, hook })
}

impl Rewind {
    /// Starts the turn of a run that answers `prompt`.
    pub fn begin_turn(&self, prompt: &str) -> spidair_checkpoint::Result<()> {
        lock(&self.store).begin_turn(&preview(prompt)).map(|_| ())
    }

    /// Ends the open turn (after the run, whatever ended it).
    pub fn finish_turn(&self) -> spidair_checkpoint::Result<()> {
        lock(&self.store).finish_turn()
    }

    /// Records the session entry of the open turn's prompt (the run's first user message).
    pub fn tag_turn(&self, entry: &str) -> spidair_checkpoint::Result<()> {
        lock(&self.store).tag_open_turn(entry)
    }

    /// Whether the turn that the session entry `entry` started changed files. A turn recorded before entries were
    /// kept has no entry, so it is never found: the answer is then no.
    pub fn entry_changed_files(&self, entry: &str) -> bool {
        lock(&self.store)
            .list()
            .iter()
            .find(|turn| turn.entry.as_deref() == Some(entry))
            .is_some_and(|turn| !turn.files.is_empty())
    }
}

fn lock(store: &SharedCheckpoints) -> MutexGuard<'_, Checkpoints> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The first non-blank line of `prompt`, cut to [`PREVIEW_CHARS`] characters.
fn preview(prompt: &str) -> String {
    // A spoken prompt carries the voice note in front: the checkpoint names the user's words.
    let prompt = spidair_types::without_voice_note(prompt);
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    if line.chars().count() <= PREVIEW_CHARS {
        return line.to_owned();
    }
    let head: String = line.chars().take(PREVIEW_CHARS).collect();
    format!("{head}...")
}

/// Asks the user one question. `None` when the user cancels or the input ends.
pub trait Prompter {
    /// Asks `question` and returns the answer line.
    fn ask(&mut self, question: &str) -> impl Future<Output = Option<String>>;
}

/// The line-mode prompts: the question on stdout, the answer read from the process's shared line input (the same reader
/// the line loop uses). Ctrl-C cancels.
pub struct LinePrompt<'a, R> {
    input: &'a LineInput<R>,
    interrupts: &'a mut UnboundedReceiver<()>,
}

impl<'a, R> LinePrompt<'a, R> {
    /// Prompts on `input`; `interrupts` are the Ctrl-C presses of the line loop.
    pub fn new(input: &'a LineInput<R>, interrupts: &'a mut UnboundedReceiver<()>) -> Self {
        Self { input, interrupts }
    }
}

impl<R: AsyncBufRead + Unpin> Prompter for LinePrompt<'_, R> {
    async fn ask(&mut self, question: &str) -> Option<String> {
        let mut out = io::stdout();
        out.write_all(question.as_bytes()).ok()?;
        out.flush().ok()?;
        tokio::select! {
            line = self.input.next_line() => line,
            Some(()) = self.interrupts.recv() => None,
        }
    }
}

/// `/rewind`: lists the turns, asks which to rewind to, shows diffs on `d`, restores after `y`. A file changed since
/// the agent's last write asks once more before it is overwritten. `rewind` is `None` when the run has no session.
pub async fn command<P: Prompter>(rewind: Option<&Rewind>, prompter: &mut P, out: &mut impl Write) -> io::Result<()> {
    let Some(rewind) = rewind else {
        return writeln!(out, "rewind: this run has no session file, so there are no checkpoints");
    };
    // Idle here: a turn still open was opened by an edit after a run (a background job), so it ends now.
    if let Err(e) = lock(&rewind.store).finish_turn() {
        return writeln!(out, "rewind failed: {e}");
    }
    let turns = lock(&rewind.store).list();
    if turns.is_empty() {
        return writeln!(out, "rewind: no checkpoints yet. {BASH_NOTE}");
    }
    list_turns(&turns, out)?;
    let Some(answer) = prompter.ask("Rewind to turn (number, empty to cancel): ").await else {
        return cancelled(out);
    };
    let answer = answer.trim().trim_start_matches('#');
    if answer.is_empty() {
        return cancelled(out);
    }
    let Ok(id) = answer.parse::<u64>() else {
        return writeln!(out, "rewind: {answer} is not a turn number");
    };
    let Some(turn) = turns.iter().find(|t| t.id == id) else {
        return writeln!(out, "rewind: no turn {id}");
    };
    let plan = match lock(&rewind.store).plan(id) {
        Ok(plan) => plan,
        Err(e) => return writeln!(out, "rewind failed: {e}"),
    };
    if plan.is_empty() {
        return writeln!(
            out,
            "rewind: turn {id} and the later ones touched no files, so there is nothing to restore"
        );
    }
    loop {
        let question = format!("{}? [y/N], d = show the diff: ", restore_question(turn, &plan));
        match prompter.ask(&question).await.as_deref().map(str::trim) {
            Some("d" | "D") => show_diffs(rewind, &plan, out)?,
            Some("y" | "Y" | "yes") => break,
            _ => return cancelled(out),
        }
    }
    let report = match lock(&rewind.store).restore(id, false) {
        Ok(report) => report,
        Err(e) => return writeln!(out, "rewind failed: {e}"),
    };
    let report = if report.conflicts.is_empty() {
        report
    } else {
        writeln!(out, "Changed outside the agent since its last edit:")?;
        for file in &report.conflicts {
            writeln!(out, "  {file}")?;
        }
        let question = format!(
            "Overwrite {} files changed outside the agent? [y/N]: ",
            report.conflicts.len()
        );
        match prompter.ask(&question).await.as_deref().map(str::trim) {
            Some("y" | "Y" | "yes") => {}
            _ => return cancelled(out),
        }
        match lock(&rewind.store).restore(id, true) {
            Ok(forced) => forced,
            Err(e) => return writeln!(out, "rewind failed: {e}"),
        }
    };
    outcome(&report, out)
}

/// The note on what the checkpoints do not cover.
const BASH_NOTE: &str = "Only edit and write calls are tracked; edits made by bash are not rewound.";

fn list_turns(turns: &[TurnInfo], out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "Checkpoints, newest first:")?;
    for turn in turns {
        let files = turn.files.len();
        let prompt = if turn.prompt.is_empty() {
            "(no prompt)"
        } else {
            turn.prompt.as_str()
        };
        writeln!(out, "  #{}  {}  {files} file(s)  {prompt}", turn.id, turn.started_at)?;
    }
    writeln!(out, "{BASH_NOTE}")
}

/// Prints the diff of every file of `turn` against its state now.
/// What the restore to before `turn` does, for its question: a restore takes the later turns back too.
pub(crate) fn restore_question(turn: &TurnInfo, plan: &[(String, u64)]) -> String {
    let later = plan.iter().filter(|(file, _)| !turn.files.contains(file)).count();
    if later == 0 {
        format!("Restore {} files", plan.len())
    } else {
        format!("Restore {} files, {later} of them of later turns", plan.len())
    }
}

fn show_diffs(rewind: &Rewind, plan: &[(String, u64)], out: &mut impl Write) -> io::Result<()> {
    for (file, turn) in plan {
        let diff = lock(&rewind.store).diff(*turn, file);
        match diff {
            Ok(text) if text.is_empty() => writeln!(out, "{file}: no change since the turn")?,
            Ok(text) => {
                write!(out, "{text}")?;
                if !text.ends_with('\n') {
                    writeln!(out)?;
                }
            }
            Err(e) => writeln!(out, "{file}: {e}")?,
        }
    }
    Ok(())
}

fn outcome(report: &RestoreReport, out: &mut impl Write) -> io::Result<()> {
    if !report.restored.is_empty() {
        writeln!(out, "Restored {} files:", report.restored.len())?;
        for file in &report.restored {
            writeln!(out, "  {file}")?;
        }
    }
    if !report.errors.is_empty() {
        writeln!(
            out,
            "Could not restore {} files; the turns are kept:",
            report.errors.len()
        )?;
        for error in &report.errors {
            writeln!(out, "  {error}")?;
        }
    }
    if report.restored.is_empty() && report.errors.is_empty() {
        writeln!(out, "Nothing to restore.")?;
    }
    Ok(())
}

fn cancelled(out: &mut impl Write) -> io::Result<()> {
    writeln!(out, "rewind: cancelled, nothing changed")
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::fs;

    use serde_json::json;

    use super::*;

    /// Answers the questions in order; records them. Runs out into `None` (a cancel).
    struct Script {
        answers: VecDeque<&'static str>,
        asked: Vec<String>,
    }

    impl Script {
        fn new(answers: &[&'static str]) -> Self {
            Self {
                answers: answers.iter().copied().collect(),
                asked: Vec::new(),
            }
        }
    }

    impl Prompter for Script {
        fn ask(&mut self, question: &str) -> impl Future<Output = Option<String>> {
            self.asked.push(question.to_owned());
            std::future::ready(self.answers.pop_front().map(str::to_owned))
        }
    }

    /// A session in a temp dir, a workspace with `a.txt` = "one", and the rewind over them.
    fn setup() -> (tempfile::TempDir, std::path::PathBuf, Rewind) {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("a.txt"), "one\n").unwrap();
        let rewind = open(&tmp.path().join("session.jsonl"), &work).unwrap();
        (tmp, work, rewind)
    }

    /// One agent turn: runs the hook before the write, then writes `content` to `path`.
    fn edit(rewind: &Rewind, work: &Path, path: &str, content: &str) {
        rewind.hook.before("write", &json!({ "path": path })).unwrap();
        fs::write(work.join(path), content).unwrap();
    }

    async fn run(rewind: Option<&Rewind>, answers: &[&'static str]) -> (String, Script) {
        let mut prompter = Script::new(answers);
        let mut out = Vec::new();
        command(rewind, &mut prompter, &mut out).await.unwrap();
        (String::from_utf8(out).unwrap(), prompter)
    }

    #[test]
    fn preview_is_the_first_line_cut_to_the_limit() {
        assert_eq!(preview("  fix the parser \nmore"), "fix the parser");
        assert_eq!(preview("\n\nsecond"), "second");
        assert_eq!(preview(""), "");
        let long = "x".repeat(PREVIEW_CHARS + 5);
        assert_eq!(preview(&long), format!("{}...", "x".repeat(PREVIEW_CHARS)));
        let spoken = format!("{}\n\n[voice] check the pods", spidair_types::VOICE_NOTE);
        assert_eq!(preview(&spoken), "[voice] check the pods");
    }

    #[tokio::test]
    async fn no_session_means_no_checkpoints() {
        let (out, prompter) = run(None, &[]).await;
        assert!(out.contains("no session file"));
        assert_eq!(prompter.asked.len(), 0);
    }

    #[tokio::test]
    async fn empty_store_says_so_and_notes_bash() {
        let (_tmp, _work, rewind) = setup();
        let (out, prompter) = run(Some(&rewind), &[]).await;
        assert!(out.contains("no checkpoints yet"));
        assert!(out.contains("bash"));
        assert_eq!(prompter.asked.len(), 0);
    }

    #[tokio::test]
    async fn restores_the_files_of_the_chosen_turn() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("change a").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        let (out, _) = run(Some(&rewind), &["1", "y"]).await;
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "one\n");
        assert!(out.contains("#1  "), "{out}");
        assert!(out.contains("1 file(s)  change a"), "{out}");
        assert!(out.contains("Restored 1 files:"), "{out}");
        assert_eq!(rewind.store.lock().unwrap().list().len(), 0);
    }

    #[tokio::test]
    async fn d_shows_the_diff_before_the_question_is_answered() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("change a").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        let (out, prompter) = run(Some(&rewind), &["#1", "d", "y"]).await;
        assert!(out.contains("-one"), "{out}");
        assert!(out.contains("+two"), "{out}");
        assert_eq!(prompter.asked.len(), 3);
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "one\n");
    }

    #[tokio::test]
    async fn any_other_answer_cancels_and_changes_nothing() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("change a").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        let (out, _) = run(Some(&rewind), &["1", "n"]).await;
        assert!(out.contains("cancelled"), "{out}");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "two\n");
        assert_eq!(rewind.store.lock().unwrap().list().len(), 1);
    }

    #[tokio::test]
    async fn empty_turn_answer_cancels_and_input_end_cancels() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("change a").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        let (out, _) = run(Some(&rewind), &[""]).await;
        assert!(out.contains("cancelled"), "{out}");
        let (out, _) = run(Some(&rewind), &["1"]).await;
        assert!(out.contains("cancelled"), "{out}");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "two\n");
    }

    #[tokio::test]
    async fn unknown_and_non_numeric_turns_are_reported() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("change a").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        let (out, _) = run(Some(&rewind), &["9"]).await;
        assert!(out.contains("no turn 9"), "{out}");
        let (out, _) = run(Some(&rewind), &["first"]).await;
        assert!(out.contains("not a turn number"), "{out}");
    }

    #[tokio::test]
    async fn rewinding_to_an_earlier_turn_drops_the_later_ones() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("first").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        rewind.begin_turn("second").unwrap();
        edit(&rewind, &work, "a.txt", "three\n");
        rewind.finish_turn().unwrap();
        rewind.begin_turn("third").unwrap();
        edit(&rewind, &work, "a.txt", "four\n");
        rewind.finish_turn().unwrap();
        let (_, _) = run(Some(&rewind), &["2", "y"]).await;
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "two\n");
        let turns = rewind.store.lock().unwrap().list();
        assert_eq!(turns.len(), 1, "the third turn is dropped with the second");
        assert_eq!(turns[0].prompt, "first");
    }

    #[tokio::test]
    async fn a_file_the_turn_created_is_removed() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("make b").unwrap();
        edit(&rewind, &work, "b.txt", "new\n");
        rewind.finish_turn().unwrap();
        let (out, _) = run(Some(&rewind), &["1", "y"]).await;
        assert!(!work.join("b.txt").exists());
        assert!(out.contains("Restored 1 files:"), "{out}");
    }

    #[tokio::test]
    async fn a_file_changed_outside_asks_again_and_is_overwritten_on_yes() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("change a").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        fs::write(work.join("a.txt"), "by the user\n").unwrap();
        let (out, prompter) = run(Some(&rewind), &["1", "y", "y"]).await;
        assert_eq!(prompter.asked.len(), 3);
        assert!(
            prompter.asked[2].starts_with("Overwrite 1 files"),
            "{:?}",
            prompter.asked
        );
        assert!(out.contains("Changed outside the agent"), "{out}");
        assert!(out.contains("  a.txt"), "{out}");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "one\n");
    }

    #[tokio::test]
    async fn a_file_changed_outside_is_kept_when_the_overwrite_is_declined() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("change a").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.finish_turn().unwrap();
        fs::write(work.join("a.txt"), "by the user\n").unwrap();
        let (out, _) = run(Some(&rewind), &["1", "y", "n"]).await;
        assert!(out.contains("cancelled"), "{out}");
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "by the user\n");
        assert_eq!(rewind.store.lock().unwrap().list().len(), 1);
    }

    #[tokio::test]
    async fn a_turn_without_files_has_nothing_to_restore() {
        let (_tmp, _work, rewind) = setup();
        rewind.begin_turn("just talk").unwrap();
        rewind.finish_turn().unwrap();
        let (out, prompter) = run(Some(&rewind), &["1"]).await;
        assert!(out.contains("touched no files"), "{out}");
        assert_eq!(prompter.asked.len(), 1);
    }

    #[tokio::test]
    async fn an_edit_outside_a_run_is_rewound_too() {
        let (_tmp, work, rewind) = setup();
        edit(&rewind, &work, "a.txt", "two\n");
        let (out, _) = run(Some(&rewind), &["1", "y"]).await;
        assert_eq!(fs::read_to_string(work.join("a.txt")).unwrap(), "one\n");
        assert!(out.contains("Restored 1 files:"), "{out}");
    }

    #[tokio::test]
    async fn a_run_that_never_finished_is_finished_by_the_next_begin() {
        let (_tmp, work, rewind) = setup();
        rewind.begin_turn("aborted").unwrap();
        edit(&rewind, &work, "a.txt", "two\n");
        rewind.begin_turn("next").unwrap();
        let list = rewind.store.lock().unwrap().list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].prompt, "aborted");
        assert_eq!(list[1].files, vec!["a.txt".to_owned()]);
    }
}
