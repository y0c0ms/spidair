//! The workspace brief the engine appends to the first prompt (`\n\n<workspace>\n...\n</workspace>`): the model
//! gets it, the transcript shows only a one-line chip.
use spidair_types::ContentBlock;

use crate::text::slice_or_empty;

const OPEN: &str = "<workspace>\n";
const SEP_OPEN: &str = "\n\n<workspace>\n";
const CLOSE: &str = "</workspace>";

/// A brief cut from a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Brief {
    /// Files in the block (lines that start with `--- `).
    pub(super) files: usize,
    /// Byte length of the block, tags included.
    pub(super) bytes: usize,
    /// The block text, tags included.
    pub(super) body: String,
}

impl Brief {
    /// `workspace brief: 3 files, 1.2 KB`.
    pub(super) fn chip(&self) -> String {
        let files = if self.files == 1 {
            "1 file".to_owned()
        } else {
            format!("{} files", self.files)
        };
        // One decimal, rounded half up, in integer tenths.
        let tenths = (self.bytes * 10 + 512) / 1024;
        format!("workspace brief: {files}, {}.{} KB", tenths / 10, tenths % 10)
    }
}

/// Splits `text` into the user's own text and the brief at its end, if it has one.
pub(super) fn split(text: &str) -> (&str, Option<Brief>) {
    let trimmed = text.trim_end();
    if !(trimmed.ends_with(&format!("\n{CLOSE}")) || trimmed == CLOSE) {
        return (text, None);
    }
    let (user, start) = match trimmed.rfind(SEP_OPEN) {
        Some(i) => (slice_or_empty(trimmed, ..i), i + 2),
        None if trimmed.starts_with(OPEN) => ("", 0),
        None => return (text, None),
    };
    let body = slice_or_empty(trimmed, start..);
    let files = body.lines().filter(|l| l.starts_with("--- ")).count();
    (
        user.trim_end(),
        Some(Brief {
            files,
            bytes: body.len(),
            body: body.to_owned(),
        }),
    )
}

/// Takes the brief out of a user message's `blocks`: from the last text block that ends with one, wherever images stand (a label
/// joined after the text would hide the brief's end). A text block that held only the brief goes with it.
pub(super) fn take(blocks: &mut Vec<ContentBlock>) -> Option<Brief> {
    for i in (0..blocks.len()).rev() {
        let Some(ContentBlock::Text(t)) = blocks.get_mut(i) else {
            continue;
        };
        let (user, brief) = split(&t.text);
        if brief.is_none() {
            continue;
        }
        t.text = user.to_owned();
        if t.text.is_empty() {
            blocks.remove(i);
        }
        return brief;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_last_block() {
        let t = "hi\n\n<workspace>\n--- z.rs\n</workspace>\n\n<workspace>\nroot\n--- a.rs\n--- b.rs\n</workspace>\n";
        let (u, b) = split(t);
        assert_eq!(u, "hi\n\n<workspace>\n--- z.rs\n</workspace>");
        let b = b.expect("brief");
        assert_eq!(b.files, 2);
        assert!(b.body.starts_with("<workspace>") && b.body.ends_with("</workspace>"));
    }

    #[test]
    fn plain_text_is_kept() {
        assert_eq!(split("use <workspace>\nx\n</workspace>").1, None);
        assert_eq!(split("a\n\n<workspace>\nx").1, None);
    }

    #[test]
    fn chip_text() {
        let b = Brief {
            files: 1,
            bytes: 1536,
            body: String::new(),
        };
        assert_eq!(b.chip(), "workspace brief: 1 file, 1.5 KB");
    }
}
