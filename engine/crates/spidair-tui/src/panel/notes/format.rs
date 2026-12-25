//! The markdown of one note file: a `# title` heading and a task list the operator and the agent both read and edit.
//!
//! A note is `<cwd>/.spidair/notes/<slug>.md` and its markup is the smallest that survives a hand edit: the first
//! line that starts with `# ` is the note's title, and the task list is ordinary markdown — `- [ ] item` open,
//! `- [x]` or `- [X]` done, indented at will. A file a hand wrote without a heading takes its title from its name, so
//! nothing is ever rejected: the title is metadata, the rest of the file is the operator's own text.
//!
//! **The hint.** The list's one-line hint under a note's title is the first item that is still open: the text after
//! the first `- [ ]` line's box. A note whose boxes are all ticked has no hint, and neither has a note with no list.
//!
//! **The file name.** [`slug`] folds a title into a portable name: letters (any script) and digits kept, lowercased,
//! every run of anything else a single `-`, cut to [`SLUG_MAX`] characters and never empty (`note`). Two titles that
//! slug the same are told apart by a suffix the store adds (`buy-milk`, `buy-milk-2`, …).
//!
//! Titles are written with [`heading`] and replaced with [`with_title`]; the task list itself is never parsed into a
//! model, because the main view edits the file's own bytes through the edit pane.

/// Longest slug, in characters: a title long enough to test the filesystem's name limit is cut here.
pub const SLUG_MAX: usize = 48;

/// The title of `text`: the first line that starts with `# `, its heading marker and surrounding blanks gone.
pub fn title(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let heading = line.trim_start().strip_prefix("# ")?;
        let title = heading.trim();
        (!title.is_empty()).then(|| title.to_owned())
    })
}

/// The title of a note file whose text has no heading: its name, with the dashes a slug put there as spaces.
pub fn stem_title(path: &std::path::Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let title = stem.replace(['-', '_'], " ");
    let title = title.trim();
    if title.is_empty() {
        "note".to_owned()
    } else {
        title.to_owned()
    }
}

/// The first open item of `text`, one line, as the list's hint shows it: the text after a `- [ ]` box. Empty boxes
/// are skipped (`- [ ]` alone says nothing), and so is a note whose items are all done.
pub fn hint(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix("- [ ]")?;
        let item = rest.trim();
        (!item.is_empty()).then(|| item.to_owned())
    })
}

/// The task list of `text` as `(done, total)`: `- [x]` and `- [X]` count as done, `- [ ]` as open, and an empty box
/// (`- [ ]` alone) is not an item at all, as it is not a hint. A note with no list is `(0, 0)`.
pub fn counts(text: &str) -> (usize, usize) {
    let mut done = 0;
    let mut total = 0;
    for line in text.lines() {
        let rest = line.trim_start();
        let (item, checked) = if let Some(item) = rest.strip_prefix("- [ ]") {
            (item, false)
        } else if let Some(item) = rest.strip_prefix("- [x]").or_else(|| rest.strip_prefix("- [X]")) {
            (item, true)
        } else {
            continue;
        };
        if item.trim().is_empty() {
            continue;
        }
        total += 1;
        done += usize::from(checked);
    }
    (done, total)
}

/// The heading line of `title`.
pub fn heading(title: &str) -> String {
    format!("# {}\n", title.trim())
}

/// `text` with its title set to `title`: the first heading replaced where it is, or a heading put on top of a file
/// that has none (an imported list, a hand-written file). The body is never touched.
pub fn with_title(text: &str, title: &str) -> String {
    let heading = format!("# {}", title.trim());
    let mut lines: Vec<&str> = text.split('\n').collect();
    if let Some(at) = lines.iter().position(|line| line.trim_start().starts_with("# ")) {
        lines[at] = &heading;
        let mut out = lines.join("\n");
        // A file that ended in a newline still does; one that did not keeps its shape.
        if text.ends_with('\n') && !out.ends_with('\n') {
            out.push('\n');
        }
        return out;
    }
    if text.is_empty() {
        format!("{heading}\n")
    } else {
        format!("{heading}\n\n{text}")
    }
}

/// A portable file name for a title: letters and digits kept (lowercased), every other run a single `-`, at most
/// [`SLUG_MAX`] characters, and never empty.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    let cut: String = trimmed.chars().take(SLUG_MAX).collect();
    let cut = cut.trim_end_matches('-');
    if cut.is_empty() {
        "note".to_owned()
    } else {
        cut.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_title_is_the_first_heading_and_the_hint_the_first_open_item() {
        let text = "# Errands\n\n- [x] rent\n- [ ] milk\n- [ ] call the plumber\n";
        assert_eq!(title(text).as_deref(), Some("Errands"));
        assert_eq!(hint(text).as_deref(), Some("milk"));
        assert_eq!(title("just a list\n- [ ] one\n"), None);
        assert_eq!(hint("- [x] all done\n"), None, "a done list has no hint");
        assert_eq!(hint("- [ ]\n- [ ] real\n"), Some("real".to_owned()));
    }

    #[test]
    fn the_counts_are_the_checked_boxes_over_every_item() {
        let text = "# Errands\n\n- [x] rent\n- [ ] milk\n- [X] call\n- [ ]\n";
        assert_eq!(counts(text), (2, 3), "an empty box is not an item");
        assert_eq!(counts("- [ ] one\n- [ ] two\n"), (0, 2));
        assert_eq!(counts("- [x] done\n"), (1, 1));
        assert_eq!(counts("just prose\n"), (0, 0));
        assert_eq!(counts(""), (0, 0));
    }

    #[test]
    fn a_heading_is_replaced_in_place_or_put_on_top_and_the_body_is_kept() {
        let body = "# Old\n- [ ] one\n";
        assert_eq!(with_title(body, "New"), "# New\n- [ ] one\n");
        assert_eq!(with_title("- [ ] one\n", "New"), "# New\n\n- [ ] one\n");
        assert_eq!(with_title("", "New"), "# New\n");
        assert_eq!(heading(" New "), "# New\n");
        // A file that did not end in a newline keeps not ending in one.
        assert_eq!(with_title("# Old\n- [ ] one", "New"), "# New\n- [ ] one");
    }

    #[test]
    fn a_slug_is_lowercase_dashed_and_never_empty() {
        assert_eq!(slug("Buy Milk"), "buy-milk");
        assert_eq!(slug("  why   does  it drop? "), "why-does-it-drop");
        assert_eq!(slug("---"), "note");
        assert_eq!(slug(""), "note");
        assert_eq!(slug("a/b:c*?"), "a-b-c");
        assert_eq!(slug("Über café"), "über-café");
        assert!(slug(&"x".repeat(200)).chars().count() <= SLUG_MAX);
    }

    #[test]
    fn a_file_without_a_heading_takes_its_name() {
        let path = std::path::Path::new("/tmp/buy-milk.md");
        assert_eq!(stem_title(path), "buy milk");
        assert_eq!(stem_title(std::path::Path::new("/tmp/---.md")), "note");
    }
}
