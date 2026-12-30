//! `/rewind` in the terminal UI, and the checkpoints' following of the session the conversation is in. The store and
//! its rules are `spidair-checkpoint`'s (the calls here are its public API, as `rewind` makes them for the line mode);
//! the dialogs are the app's select and confirm.

use std::path::Path;
use std::sync::{MutexGuard, PoisonError};

use spidair_checkpoint::{Checkpoints, RestoreReport, SharedCheckpoints, TurnInfo};
use spidair_tui::app::UiRequest;
use spidair_tui::commands::session_label;
use spidair_tui::widgets::Level;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::compact_host::lock as lock_session;
use crate::interactive::Controls;
use crate::rewind::Rewind;

/// Lines of diff the viewer lists; a longer diff ends with a line saying how many more there are.
const DIFF_LINES: usize = 1000;

/// `/rewind`: the turns, newest first; the chosen turn's files and diff; the restore. A file changed since the agent
/// last wrote it is asked about first (nothing is written until the answer). Esc at any step changes nothing.
pub(crate) async fn run(ui: &UnboundedSender<UiRequest>, rewind: Option<&Rewind>) {
    let Some(rewind) = rewind else {
        return notify(
            ui,
            "rewind: this run has no session file, so there are no checkpoints",
            Level::Error,
        );
    };
    // Idle here (the caller ended the answer): a turn still open came from a background job's edit, so it ends now.
    if let Err(e) = lock(&rewind.store).finish_turn() {
        return notify(ui, format!("rewind failed: {e}"), Level::Error);
    }
    let turns = lock(&rewind.store).list();
    if turns.is_empty() {
        return notify(
            ui,
            "rewind: no checkpoints yet. Only edit and write calls are tracked; edits made by bash are not rewound.",
            Level::Info,
        );
    }
    let labels = turns.iter().map(turn_label).collect();
    let Some(i) = choose(ui, "Rewind to which turn?", labels).await else {
        return cancelled(ui);
    };
    let turn = &turns[i];
    let plan = match lock(&rewind.store).plan(turn.id) {
        Ok(plan) => plan,
        Err(e) => return notify(ui, format!("rewind failed: {e}"), Level::Error),
    };
    if plan.is_empty() {
        return notify(
            ui,
            format!(
                "rewind: turn {} and the later ones touched no files, so there is nothing to restore",
                turn.id
            ),
            Level::Info,
        );
    }
    let restore = crate::rewind::restore_question(turn, &plan);
    let title = format!("Turn #{}: {}", turn.id, turn_prompt(turn));
    loop {
        match choose(ui, title.clone(), vec![restore.clone(), "Show the diff".into()]).await {
            Some(0) => break,
            Some(1) => show_diff(ui, rewind, turn, &plan).await,
            _ => return cancelled(ui),
        }
    }
    restore_turn(ui, rewind, turn.id).await;
}

/// `/rewind` from the UI: the answer in progress ends first (as `/tree` does), then the dialogs run in a task of their own.
pub(crate) fn spawn_rewind(controls: Controls) {
    tokio::spawn(async move {
        // Kept while the dialogs run: a prompt queued behind the answer waits until the rewind is done.
        let _held = controls.settle().await;
        run(&controls.ui, controls.rewind.as_deref()).await;
        controls.remember_cache_prefix();
    });
}

/// The checkpoints follow the session the conversation is saved to (`/new`, `/resume`, `/fork`, `/clone`).
pub(crate) fn follow_session(controls: &Controls) {
    let (Some(rewind), Some(shared)) = (&controls.rewind, &controls.session) else {
        return;
    };
    let path = lock_session(shared).path().to_owned();
    if let Err(e) = follow(rewind, &path, &controls.cwd()) {
        notify(
            &controls.ui,
            format!("checkpoints not moved to the session: {e}"),
            Level::Error,
        );
    }
}

/// Points the checkpoints at `session` (the session file the conversation is saved to now): the store the tool hook
/// and `/rewind` share is replaced in place, so the hook follows too. Called when `/new`, `/resume`, `/fork` or `/clone`
/// changes the session.
pub(crate) fn follow(rewind: &Rewind, session: &Path, cwd: &Path) -> spidair_checkpoint::Result<()> {
    let fresh = Checkpoints::open(&session.with_extension(""), cwd)?;
    let mut old = lock(&rewind.store);
    old.finish_turn()?;
    *old = fresh;
    Ok(())
}

/// The restore of turn `id`: a conflict is confirmed before anything is written; Esc or No changes nothing.
async fn restore_turn(ui: &UnboundedSender<UiRequest>, rewind: &Rewind, id: u64) {
    let report = match lock(&rewind.store).restore(id, false) {
        Ok(report) => report,
        Err(e) => return notify(ui, format!("rewind failed: {e}"), Level::Error),
    };
    let report = if report.conflicts.is_empty() {
        report
    } else {
        let title = format!("Overwrite {} files changed outside the agent?", report.conflicts.len());
        let message = report.conflicts.join("\n");
        if !confirm(ui, title, message).await {
            return cancelled(ui);
        }
        match lock(&rewind.store).restore(id, true) {
            Ok(forced) => forced,
            Err(e) => return notify(ui, format!("rewind failed: {e}"), Level::Error),
        }
    };
    outcome(ui, &report);
}

/// The diff of every file of `plan` (the restore to before `turn`) against its state now, one line per item of a select (scrolled and closed with
/// Esc; Enter just closes it too).
async fn show_diff(ui: &UnboundedSender<UiRequest>, rewind: &Rewind, turn: &TurnInfo, plan: &[(String, u64)]) {
    let title = format!("Diff of turn #{} (esc to close)", turn.id);
    choose(ui, title, diff_lines(&rewind.store, plan)).await;
}

fn diff_lines(store: &SharedCheckpoints, plan: &[(String, u64)]) -> Vec<String> {
    let store = lock(store);
    let mut lines = Vec::new();
    for (file, turn) in plan {
        match store.diff(*turn, file) {
            Ok(text) if text.is_empty() => lines.push(format!("{file}: no change since the turn")),
            Ok(text) => lines.extend(text.lines().map(str::to_owned)),
            Err(e) => lines.push(format!("{file}: {e}")),
        }
    }
    if lines.len() > DIFF_LINES {
        let more = lines.len() - DIFF_LINES;
        lines.truncate(DIFF_LINES);
        lines.push(format!("… {more} more lines"));
    }
    lines
}

fn outcome(ui: &UnboundedSender<UiRequest>, report: &RestoreReport) {
    if !report.restored.is_empty() {
        let files = report.restored.join(", ");
        notify(
            ui,
            format!("Restored {} files: {files}", report.restored.len()),
            Level::Info,
        );
    }
    if !report.errors.is_empty() {
        let errors = report.errors.join("; ");
        let text = format!(
            "Could not restore {} files; the turns are kept: {errors}",
            report.errors.len()
        );
        notify(ui, text, Level::Error);
    }
    if report.restored.is_empty() && report.errors.is_empty() {
        notify(ui, "Nothing to restore.", Level::Info);
    }
}

/// A turn as the list shows it: `#id · n file(s) · start time · prompt`.
fn turn_label(turn: &TurnInfo) -> String {
    let files = turn.files.len();
    format!(
        "#{} · {files} file(s) · {}",
        turn.id,
        session_label(Some(turn_prompt(turn).as_str()), &turn.started_at)
    )
}

fn turn_prompt(turn: &TurnInfo) -> String {
    if turn.prompt.is_empty() {
        "(no prompt)".to_owned()
    } else {
        turn.prompt.clone()
    }
}

fn cancelled(ui: &UnboundedSender<UiRequest>) {
    notify(ui, "rewind: cancelled, nothing changed", Level::Info);
}

fn lock(store: &SharedCheckpoints) -> MutexGuard<'_, Checkpoints> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

fn notify(ui: &UnboundedSender<UiRequest>, text: impl Into<String>, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level,
    })
    .ok();
}

/// Asks `items` under `title`; the index chosen, `None` when cancelled (or the app is gone).
async fn choose(ui: &UnboundedSender<UiRequest>, title: impl Into<String>, items: Vec<String>) -> Option<usize> {
    let (reply, answer) = oneshot::channel();
    ui.send(UiRequest::Select {
        title: title.into(),
        items,
        reply,
    })
    .ok()?;
    answer.await.ok().flatten()
}

/// Asks yes or no with "No" highlighted first (Enter cancels), `message` below the title. Only a yes is true: Esc and a
/// closed app are no.
pub(crate) async fn confirm(
    ui: &UnboundedSender<UiRequest>,
    title: impl Into<String>,
    message: impl Into<String>,
) -> bool {
    let (reply, answer) = oneshot::channel();
    let sent = ui.send(UiRequest::ConfirmDefaultNo {
        title: title.into(),
        message: message.into(),
        reply,
    });
    sent.is_ok() && answer.await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    /// A session at `session` in a temp dir with `a.txt`, and its checkpoints.
    fn open_at(dir: &Path, session: &str) -> Rewind {
        let work = dir.join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("a.txt"), "one\n").unwrap();
        crate::rewind::open(&dir.join(session), &work).unwrap()
    }

    fn drain(requests: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> Vec<(String, Level)> {
        std::iter::from_fn(|| requests.try_recv().ok())
            .filter_map(|r| match r {
                UiRequest::Notify { text, level } => Some((text, level)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn no_session_says_there_are_no_checkpoints() {
        let (ui, mut requests) = unbounded_channel();
        run(&ui, None).await;
        assert_eq!(
            drain(&mut requests),
            [(
                "rewind: this run has no session file, so there are no checkpoints".to_owned(),
                Level::Error
            )]
        );
    }

    #[tokio::test]
    async fn an_empty_store_says_so_and_names_what_is_not_tracked() {
        let dir = tempfile::tempdir().unwrap();
        let rewind = open_at(dir.path(), "session.jsonl");
        let (ui, mut requests) = unbounded_channel();
        run(&ui, Some(&rewind)).await;
        let notes = drain(&mut requests);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].0.starts_with("rewind: no checkpoints yet."), "{notes:?}");
        assert!(notes[0].0.contains("bash"), "{notes:?}");
    }

    #[tokio::test]
    async fn the_checkpoints_follow_the_session_they_are_moved_to() {
        let dir = tempfile::tempdir().unwrap();
        let rewind = open_at(dir.path(), "first.jsonl");
        // An edit in the first session's turn.
        rewind.begin_turn("first").unwrap();
        rewind.hook.before("write", &json!({"path": "a.txt"})).unwrap();
        rewind.finish_turn().unwrap();
        assert_eq!(lock(&rewind.store).list().len(), 1);

        // Moved to a second session: its store is empty, and the hook (which shares the store) writes there.
        follow(&rewind, &dir.path().join("second.jsonl"), &dir.path().join("work")).unwrap();
        assert_eq!(lock(&rewind.store).list().len(), 0);
        rewind.begin_turn("second").unwrap();
        rewind.hook.before("write", &json!({"path": "a.txt"})).unwrap();
        rewind.finish_turn().unwrap();
        let turns = lock(&rewind.store).list();
        assert_eq!(turns.iter().map(|t| t.prompt.as_str()).collect::<Vec<_>>(), ["second"]);
        // Each session keeps its own manifests: the first one still has its turn.
        assert!(dir.path().join("first/checkpoints/turns/1.json").exists());
        assert!(dir.path().join("second/checkpoints/turns/1.json").exists());
    }

    /// A restore takes the later turns back too, and the question named the files of the chosen turn only.
    #[test]
    fn the_question_and_the_diff_name_every_file_a_restore_changes() {
        let dir = tempfile::tempdir().unwrap();
        let rewind = open_at(dir.path(), "session.jsonl");
        let work = dir.path().join("work");
        for (prompt, file) in [("first", "a.txt"), ("second", "new.txt")] {
            rewind.begin_turn(prompt).unwrap();
            rewind.hook.before("write", &json!({"path": file})).unwrap();
            fs::write(work.join(file), "changed\n").unwrap();
            rewind.finish_turn().unwrap();
        }
        let turns = lock(&rewind.store).list();
        let first = turns.iter().find(|t| t.id == 1).unwrap();
        let plan = lock(&rewind.store).plan(1).unwrap();
        assert_eq!(plan, [("a.txt".to_owned(), 1), ("new.txt".to_owned(), 2)]);
        let question = crate::rewind::restore_question(first, &plan);
        assert_eq!(question, "Restore 2 files, 1 of them of later turns");
        let lines = diff_lines(&rewind.store, &plan).join("\n");
        assert!(
            lines.contains("before a.txt") && lines.contains("before new.txt"),
            "{lines}"
        );
        let restored = lock(&rewind.store).restore(1, false).unwrap().restored;
        assert_eq!(restored, ["a.txt", "new.txt"], "what the question named");
    }

    #[test]
    fn a_long_diff_is_cut_with_a_line_saying_how_many_are_left() {
        let dir = tempfile::tempdir().unwrap();
        let rewind = open_at(dir.path(), "session.jsonl");
        let work = dir.path().join("work");
        rewind.begin_turn("big").unwrap();
        rewind.hook.before("write", &json!({"path": "a.txt"})).unwrap();
        let after: String = (0..DIFF_LINES + 50)
            .map(|i| format!("line {i}\n"))
            .collect::<Vec<_>>()
            .concat();
        fs::write(work.join("a.txt"), after).unwrap();
        rewind.finish_turn().unwrap();
        let plan = lock(&rewind.store).plan(1).unwrap();
        let lines = diff_lines(&rewind.store, &plan);
        assert_eq!(lines.len(), DIFF_LINES + 1);
        // The whole diff is two header lines, the hunk line, the removed "one" and the added lines: 54 past the cut.
        assert_eq!(lines[DIFF_LINES], "… 54 more lines");
        assert!(lines[0].starts_with("--- before a.txt"), "{lines:?}");
    }
}
