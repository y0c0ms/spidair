//! The Notes tab's two halves: the markdown [`format`](mod@format) of one note file under `<cwd>/.spidair/notes/` and the
//! [`store`] that scans that folder, imports the old single `notes.md` once, and creates, renames and trashes notes
//! off the UI thread. The tab itself is [`crate::panel::side::notes`].

pub mod format;
pub mod store;

#[cfg(test)]
mod tests;
