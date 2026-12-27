//! The prompt's draft across a restart. A short draft of typed text travels in an environment variable. One with pastes
//! or images (their contents are not in the text), or a long one (Linux refuses to start a process with a variable of
//! 128 KiB or more, Windows with one of 32,768 characters), travels in a private file that another variable names.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::{App, Handover, UiRequest};
use crate::editor::EditorDraft;
use crate::widgets::Level;

/// The environment variable that names the draft's file.
pub const RESTART_DRAFT_FILE_ENV: &str = "SPIDAIR_RESTART_DRAFT_FILE";

/// The longest draft that goes into the variable itself, in bytes: well under what Windows takes, the smaller limit.
const ENV_DRAFT_MAX: usize = 8_000;

/// How the name of a draft's file starts. The new build removes no other file, whatever the variable names.
const FILE_PREFIX: &str = "restart-draft-";

/// The draft this build was started with, until the prompt takes it.
#[derive(Debug)]
pub(super) enum RestartDraft {
    Text(String),
    File(PathBuf),
}

impl App {
    /// The prompt starts with `draft`: the text a restart carried into this build (see [`super::RESTART_DRAFT_ENV`]). Empty means
    /// none.
    #[must_use]
    pub fn with_restart_draft(mut self, draft: Option<String>) -> Self {
        if let Some(draft) = draft.filter(|draft| !draft.is_empty()) {
            self.restart_draft = Some(RestartDraft::Text(draft));
        }
        self
    }

    /// The prompt starts with the draft in `file`, which a restart wrote (see [`RESTART_DRAFT_FILE_ENV`]).
    #[must_use]
    pub fn with_restart_draft_file(mut self, file: Option<String>) -> Self {
        if let Some(file) = file.filter(|file| !file.is_empty()) {
            self.restart_draft = Some(RestartDraft::File(file.into()));
        }
        self
    }

    /// `handover` with the prompt's draft, for the build it starts.
    pub(super) fn carry_draft(&mut self, handover: Handover) -> Handover {
        let draft = self.editor.draft();
        if draft.is_plain() && draft.text().len() <= ENV_DRAFT_MAX {
            return with_draft_in(handover, draft.text(), None);
        }
        let folder = self.attachments.clone().unwrap_or_else(std::env::temp_dir);
        let file = folder.join(format!("{FILE_PREFIX}{}.json", std::process::id()));
        let Err(error) = write_private(&file, &draft) else {
            return with_draft_in(handover, "", Some(&file));
        };
        spidair_types::log_line(&format!(
            "hand-over: the draft could not be written to {}: {error}",
            file.display()
        ));
        let text = self.editor.expanded_text();
        if text.len() <= ENV_DRAFT_MAX {
            // The markers become their contents: nothing is lost.
            with_draft_in(handover, &text, None)
        } else {
            // Too long for the variable: the new build finds no file and says that the draft did not come along.
            with_draft_in(handover, "", Some(&file))
        }
    }

    /// Puts the draft a restart carried into the prompt, ahead of what was typed since; the draft's file goes then. A
    /// paste made since has a marker whose number the file's draft may use too: that draft stays in its file.
    pub(super) fn prefill_restart_draft(&mut self) {
        let now = Instant::now();
        match self.restart_draft.take() {
            Some(RestartDraft::Text(draft)) => self.handle_ui(UiRequest::PrefillEditor(draft), now),
            Some(RestartDraft::File(file)) => match read_draft(&file) {
                Ok(draft) if self.editor.draft().is_plain() => {
                    // As a draft in the variable does: neither is lost.
                    let typed = self.editor.text();
                    self.editor.put_draft(draft);
                    if !typed.trim().is_empty() {
                        self.editor.set_text(&format!("{}\n\n{typed}", self.editor.text()));
                    }
                    if is_draft_file(&file) {
                        std::fs::remove_file(&file).ok();
                    }
                    self.dirty = true;
                }
                Ok(_) => self.widgets.notify(
                    format!(
                        "The draft from before the restart was not put into the prompt, which holds a paste by now. It is in {}",
                        file.display()
                    ),
                    Level::Warning,
                    now,
                ),
                Err(error) => self.widgets.notify(
                    format!(
                        "The draft did not come through the restart: {}: {error}",
                        file.display()
                    ),
                    Level::Error,
                    now,
                ),
            },
            None => {}
        }
    }
}

fn is_draft_file(file: &Path) -> bool {
    let name = file.file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| name.starts_with(FILE_PREFIX)) && file.extension().is_some_and(|ext| ext == "json")
}

/// `handover` with both draft variables set or removed, so no older draft reaches the new build.
fn with_draft_in(handover: Handover, text: &str, file: Option<&Path>) -> Handover {
    let mut handover = handover.with_draft(text);
    let file = file.map(|file| OsString::from(file.as_os_str()));
    handover.env.push((OsString::from(RESTART_DRAFT_FILE_ENV), file));
    handover
}

/// Writes `draft` to `file`, readable by the user alone.
fn write_private(file: &Path, draft: &EditorDraft) -> io::Result<()> {
    let bytes = serde_json::to_vec(draft)?;
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // A file left from before is removed, not written through: the name is predictable in a shared folder. What cannot
    // be removed makes `create_new` below fail.
    std::fs::remove_file(file).ok();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(&bytes)
}

fn read_draft(file: &Path) -> io::Result<EditorDraft> {
    Ok(serde_json::from_slice(&std::fs::read(file)?)?)
}

#[cfg(test)]
#[path = "restart_draft_tests.rs"]
mod tests;
