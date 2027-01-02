//! Paste attachment in the prompt. A big paste (at least `minLines` lines) is offered as a file right when it is
//! pasted (operator: ask at paste time, not on send). Nothing is inserted until the answer: Attach saves it into the
//! session's attachments folder and inserts the reference line in its place; Send inline inserts it as it is and it is
//! not asked again; Esc cancels the paste, so the prompt is left as it was. A prompt that still has an undecided big
//! paste on submit (none in practice) is offered as before. The logic (which blocks, the title, the text) is
//! [`crate::paste_file`].

use std::io;
use std::path::PathBuf;
use std::time::Instant;

use spidair_image::Fit;

use super::{App, AppCommand, Reply};
use crate::clipboard_image::{self, ClipboardImage};
use crate::clipboard_paste::{Contents, FileAction, file_actions};
use crate::commands;
use crate::component::Component;
use crate::dialog::{Dialog, DialogOutcome, Select, SelectItem};
use crate::paste_file::{self, ATTACH_OPTION, Block, INLINE_OPTION};
use crate::widgets::Level;

/// A prompt held for the attach dialog: its text and the blocks found in it.
#[derive(Debug)]
pub(super) struct Offer {
    text: String,
    blocks: Vec<Block>,
    /// Sent as a follow-up (Alt+Enter while the agent runs), not as a steer or a prompt.
    follow_up: bool,
}

/// A whole paste as one block.
fn paste_block(text: &str) -> Block {
    Block {
        start: 0,
        end: text.len(),
        text: text.to_owned(),
        lines: paste_file::line_count(text),
    }
}

/// The command that sends `text` to the agent: a follow-up when asked for, else a steer while it runs, else a prompt.
/// Decided when the text is sent (not when it was submitted): the agent may end, or start, while a dialog is open.
pub(super) fn prompt_command(text: String, running: bool, follow_up: bool) -> AppCommand {
    if follow_up {
        AppCommand::FollowUp(text)
    } else if running {
        AppCommand::Steer(text)
    } else {
        AppCommand::Prompt(text)
    }
}

impl App {
    /// Ctrl+V (and an empty paste, the terminal's answer to a clipboard that holds no text) pastes what the clipboard
    /// holds. Files copied in Explorer: an image is attached, another file is inserted as its quoted path. An image is
    /// saved to a file and the prompt gets an `[image #N]` marker for it, which the message sends as that image (Node's
    /// clipboard paste). Text is inserted as a bracketed paste is (see [`Self::paste_into_prompt`]). Nothing to paste,
    /// or no reader on this system, is a notice.
    pub(super) fn paste_clipboard(&mut self, now: Instant) {
        match self.clipboard_reader.contents() {
            Ok(Contents::Files(paths)) => self.paste_files(&paths, now),
            Ok(Contents::Image(image)) => self.attach_clipboard_image(&image, now),
            Ok(Contents::Text(text)) => self.paste_into_prompt(&text, now),
            Ok(Contents::Nothing) => self
                .widgets
                .notify("Nothing on the clipboard to paste", Level::Info, now),
            Err(e) => self
                .widgets
                .notify(format!("Clipboard unavailable: {e}"), Level::Error, now),
        }
        self.dirty = true;
    }

    /// Saves `image` to a file and inserts its `[image #N]` marker at the cursor; a failed save is a notice. An image over
    /// the attach limits is scaled first (the marker says so); one that cannot be scaled is not attached.
    pub(super) fn attach_clipboard_image(&mut self, image: &ClipboardImage, now: Instant) {
        let (image, note) = match spidair_image::fit(&image.bytes, spidair_image::ATTACH) {
            Fit::Unchanged => (image.clone(), None),
            Fit::Scaled(scaled) => {
                let note = scaled.label();
                let image = ClipboardImage {
                    bytes: scaled.bytes,
                    mime: scaled.kind.mime().into(),
                };
                (image, Some(note))
            }
            Fit::Unscalable => {
                self.widgets.notify(
                    "Image not attached: it is over the size limit and only PNG and JPEG are scaled to it",
                    Level::Error,
                    now,
                );
                return;
            }
        };
        match clipboard_image::save(&image) {
            Ok(path) => self.editor.insert_image(&path.display().to_string(), note.as_deref()),
            Err(e) => self
                .widgets
                .notify(format!("Clipboard image not saved: {e}"), Level::Error, now),
        }
    }

    /// The files copied in Explorer, in order: an image is attached (read from its file), any other file is inserted as
    /// its quoted path followed by a space.
    fn paste_files(&mut self, paths: &[PathBuf], now: Instant) {
        for action in file_actions(paths) {
            match action {
                FileAction::Image { path, mime } => match std::fs::read(&path) {
                    Ok(bytes) => self.attach_clipboard_image(
                        &ClipboardImage {
                            bytes,
                            mime: mime.to_owned(),
                        },
                        now,
                    ),
                    Err(e) => self
                        .widgets
                        .notify(format!("Could not read {}: {e}", path.display()), Level::Error, now),
                },
                FileAction::Quoted(quoted) => self.editor.insert_text(&format!("{quoted} ")),
            }
        }
    }

    /// A paste into the prompt (the editor, not a dialog). A big one is not inserted yet: it is offered as a file, and
    /// the answer inserts it (see [`Self::answer_paste`]). Any other paste is inserted at once.
    pub(super) fn paste_into_prompt(&mut self, text: &str, now: Instant) {
        // A plan's feedback box takes a paste as it is: a question about a file would wait unseen behind the plan's dialog.
        if self.plan_feedback() || !self.offers_paste(text) {
            self.editor.handle_paste(text);
        } else if !self.paste_file.ask {
            self.attach_paste(text, now);
        } else {
            let block = paste_block(text);
            let items = [ATTACH_OPTION, INLINE_OPTION].map(|label| SelectItem {
                label: label.to_owned(),
                description: None,
            });
            let select = Select::new(paste_file::attach_title(std::slice::from_ref(&block)), items);
            self.dialogs
                .push_back((Dialog::Select(select), Reply::AttachPaste(text.to_owned())));
        }
        self.dirty = true;
    }

    /// Whether a paste of `text` into the prompt is offered as a file: a big one, with paste-file on, and not into a
    /// command (a prompt that starts with "/" is never offered, as on submit). Checked on the prompt before the paste.
    fn offers_paste(&self, text: &str) -> bool {
        let cfg = &self.paste_file;
        let current = self.editor.text();
        // A prompt that runs a command (from its start or inline, see `commands`) is never offered, as on submit; the
        // paste is not in the editor yet, so a paste into an empty prompt is judged on its own text.
        let slash =
            commands::is_command_line(&current) || (current.trim().is_empty() && commands::is_command_line(text));
        cfg.enabled && !slash && paste_file::line_count(text) >= cfg.min_lines
    }

    /// The answer for a paste just offered: Attach saves it and inserts its reference line; Send inline inserts it as
    /// it is; Esc cancels, so nothing is inserted and nothing is saved.
    pub(super) fn answer_paste(&mut self, text: &str, outcome: &DialogOutcome, now: Instant) {
        match outcome {
            DialogOutcome::Selected(0) => self.attach_paste(text, now),
            DialogOutcome::Selected(_) => self.insert_inline(text),
            _ => {}
        }
    }

    /// Saves the paste into the session's attachments folder and inserts its reference line at the cursor; a failed save
    /// inserts the paste as it is.
    fn attach_paste(&mut self, text: &str, now: Instant) {
        let block = paste_block(text);
        let saved = match &self.attachments {
            Some(dir) => paste_file::save_blocks(dir, std::slice::from_ref(&block)),
            None => Err(io::Error::other("no session folder")),
        };
        match saved.as_deref() {
            Ok([path]) => self.editor.insert_text(&paste_file::reference_line(&block, path)),
            Ok(_) => self.insert_inline(text),
            Err(e) => {
                self.insert_inline(text);
                self.widgets.notify(
                    format!("paste-file: could not save the paste ({e}); it stays in the prompt"),
                    Level::Error,
                    now,
                );
            }
        }
        self.dirty = true;
    }

    /// Inserts `text` as a paste the prompt keeps as it is: not offered again on submit.
    fn insert_inline(&mut self, text: &str) {
        self.editor.handle_paste(text);
        self.editor.forget_paste(text);
    }

    /// The prompt the editor submitted (not a command): offered as files when it has big pastes, else sent at once.
    /// `pastes` are the editor's recorded pastes of the prompt. `follow_up` is Alt+Enter while the agent runs.
    pub(super) fn submit_prompt(
        &mut self,
        text: String,
        pastes: &[String],
        follow_up: bool,
        now: Instant,
    ) -> Option<AppCommand> {
        let cfg = &self.paste_file;
        let skip = !cfg.enabled || commands::is_command_line(&text);
        let blocks = if skip {
            Vec::new()
        } else {
            paste_file::find_blocks(&text, pastes, cfg.min_lines)
        };
        if blocks.is_empty() {
            return Some(self.typed_prompt(text, follow_up));
        }
        if !self.paste_file.ask {
            let text = self.attached_text(&text, &blocks, now);
            return Some(self.typed_prompt(text, follow_up));
        }
        let items = [ATTACH_OPTION, INLINE_OPTION].map(|label| SelectItem {
            label: label.to_owned(),
            description: None,
        });
        let select = Select::new(paste_file::attach_title(&blocks), items);
        let offer = Offer {
            text,
            blocks,
            follow_up,
        };
        self.dialogs.push_back((Dialog::Select(select), Reply::Attach(offer)));
        self.dirty = true;
        None
    }

    /// The attach dialog's answer: Attach (item 0) saves the blocks; anything else (Send inline, Esc) sends the prompt
    /// as it is.
    pub(super) fn answer_attach(&mut self, offer: Offer, outcome: &DialogOutcome, now: Instant) -> AppCommand {
        let text = if *outcome == DialogOutcome::Selected(0) {
            self.attached_text(&offer.text, &offer.blocks, now)
        } else {
            offer.text
        };
        self.typed_prompt(text, offer.follow_up)
    }

    /// The command that sends a message the operator typed. It is the one thing that takes a scrolled-up chat to its end:
    /// a program's line, a slash command and whatever the agent or the host adds leave the view where it is.
    fn typed_prompt(&mut self, text: String, follow_up: bool) -> AppCommand {
        self.transcript.scroll_to_bottom();
        prompt_command(text, self.running, follow_up)
    }

    /// The prompt with the blocks saved and replaced by their reference lines. A save that fails notes the error and
    /// returns the prompt as it was.
    fn attached_text(&mut self, text: &str, blocks: &[Block], now: Instant) -> String {
        let saved = match &self.attachments {
            Some(dir) => paste_file::attach(text, blocks, dir),
            None => Err(io::Error::other("no session folder")),
        };
        match saved {
            Ok(attached) => attached,
            Err(e) => {
                self.widgets.notify(
                    format!("paste-file: could not save the paste ({e}); sent inline"),
                    Level::Error,
                    now,
                );
                text.to_owned()
            }
        }
    }
}
