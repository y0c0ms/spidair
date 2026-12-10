//! The stash list: what the STASHES group shows and the references its verbs take (`stash@{0}`).
//!
//! Read like every other Git read (see [`super::status`]): one `git stash list` call, on the read thread, with the
//! same timeout. Nothing here writes; the verbs are [`super::act::Act`]'s.

use std::path::Path;

use super::status::{self, TIMEOUT};

/// One stash, newest first as git lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stash {
    /// The reference the verbs take (`stash@{0}`).
    pub(crate) reference: String,
    /// The message git recorded (`On main: wip`).
    pub(crate) subject: String,
    /// When it was stashed, in Unix seconds.
    pub(crate) when: i64,
}

/// Reads the stashes of the repository at `repo` (its top directory).
///
/// # Errors
///
/// When git fails or times out.
pub(crate) fn read(repo: &Path) -> Result<Vec<Stash>, String> {
    let out = status::git(repo, &["stash", "list", "--format=%gd%x1f%ct%x1f%gs"], TIMEOUT)?;
    Ok(parse(&out))
}

/// Parses the `%gd`, `%ct` and `%gs` fields of `git stash list`, one stash a line.
pub(crate) fn parse(out: &str) -> Vec<Stash> {
    out.lines()
        .filter_map(|line| {
            let mut fields = line.split('\u{1f}');
            let reference = fields.next()?.trim();
            let when = fields.next()?.trim().parse().ok()?;
            let subject = fields.next().unwrap_or("").trim();
            (!reference.is_empty()).then(|| Stash {
                reference: reference.to_owned(),
                subject: subject.to_owned(),
                when,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_line_is_a_reference_a_time_and_a_message() {
        let out = "stash@{0}\u{1f}1765000000\u{1f}On main: wip\nstash@{1}\u{1f}1764000000\u{1f}WIP on feat: x\n";
        let stashes = parse(out);
        assert_eq!(stashes.len(), 2);
        assert_eq!(stashes[0].reference, "stash@{0}");
        assert_eq!(stashes[0].subject, "On main: wip");
        assert_eq!(stashes[1].when, 1_764_000_000);
    }

    #[test]
    fn a_line_without_a_time_is_dropped_not_guessed() {
        assert_eq!(parse("stash@{0}\u{1f}soon\u{1f}On main: wip\n"), Vec::new());
    }
}
