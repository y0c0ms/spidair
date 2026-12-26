//! `--session <id>`: the session file a session id (or a unique id prefix) names. The folder's sessions come first; when
//! they hold no match, every folder's sessions under the sessions root are searched, as `/resume` of another folder
//! opens its file.

use std::path::{Path, PathBuf};

use spidair_session::Session;
use spidair_types::{Error, Result};

/// The shortest prefix of a session id that names a session.
const MIN_PREFIX: usize = 6;

/// True when a `--session` argument is a session id: no path separator and not a `.jsonl` file name.
pub(crate) fn is_session_id(arg: &Path) -> bool {
    let text = arg.to_string_lossy();
    !text.contains(['/', '\\']) && !text.ends_with(".jsonl")
}

/// The session file of `id` (a full id or a prefix of at least [`MIN_PREFIX`] characters): the one in `folder` when
/// it has a match, else the one in the sessions of any folder under `root`. Several matches are an error that lists
/// them; none is an error (no session is created).
pub(crate) fn find(folder: &Path, root: &Path, id: &str) -> Result<PathBuf> {
    let mut found = matching(folder, id);
    if found.is_empty() {
        for dir in folder_dirs(root) {
            found.extend(matching(&dir, id));
        }
    }
    match found.len() {
        0 => Err(Error::Session(format!("no session with id {id}"))),
        1 => Ok(found.swap_remove(0)),
        _ => {
            let listed: Vec<String> = found.iter().map(|p| p.display().to_string()).collect();
            Err(Error::Session(format!(
                "several sessions match {id}: {}",
                listed.join(", ")
            )))
        }
    }
}

/// The session files in `dir` whose id is `id` or starts with it (a prefix counts from [`MIN_PREFIX`] characters).
fn matching(dir: &Path, id: &str) -> Vec<PathBuf> {
    Session::list(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|info| info.header.id == id || (id.len() >= MIN_PREFIX && info.header.id.starts_with(id)))
        .map(|info| info.path)
        .collect()
}

/// The per-folder session directories under `root` (none when `root` does not exist).
fn folder_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{Message, UserMessage};

    const FULL: &str = "bab93cd6-b154-4459-b17b-282e9638f758";
    const OTHER: &str = "bab93cd6-0000-4459-b17b-282e9638f758";

    /// A session of `cwd` written to `dir` whose header id is `id`: the file is written by [`Session`] and its id
    /// replaced, so a test names the ids it needs. Returns the id and the file.
    fn session_in(dir: &Path, cwd: &Path, id: &str, text: &str) -> (String, PathBuf) {
        let mut session = Session::create(dir, cwd).unwrap();
        session.append_message(Message::User(UserMessage::new(text))).unwrap();
        let path = session.path().to_path_buf();
        let written = std::fs::read_to_string(&path).unwrap();
        let generated = session.id().to_owned();
        std::fs::write(&path, written.replacen(&generated, id, 1)).unwrap();
        (id.to_owned(), path)
    }

    #[test]
    fn an_id_is_a_bare_name_that_is_not_a_jsonl_file() {
        assert!(is_session_id(Path::new(FULL)));
        assert!(is_session_id(Path::new("bab93cd6")));
        assert!(!is_session_id(Path::new("sessions/bab93cd6")));
        assert!(!is_session_id(Path::new("child.jsonl")));
    }

    #[test]
    fn a_full_id_and_a_unique_prefix_find_the_file() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("--a--");
        let (id, path) = session_in(&folder, Path::new("/work/a"), FULL, "one");
        assert_eq!(find(&folder, root.path(), &id).unwrap(), path);
        assert_eq!(find(&folder, root.path(), &id[..8]).unwrap(), path);
    }

    #[test]
    fn a_prefix_shorter_than_six_characters_finds_nothing() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("--a--");
        session_in(&folder, Path::new("/work/a"), FULL, "one");
        let error = find(&folder, root.path(), &FULL[..5]).unwrap_err();
        assert_eq!(error.to_string(), format!("session: no session with id {}", &FULL[..5]));
    }

    #[test]
    fn an_ambiguous_prefix_lists_the_matches() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("--a--");
        session_in(&folder, Path::new("/work/a"), FULL, "one");
        session_in(&folder, Path::new("/work/a"), OTHER, "two");
        let message = find(&folder, root.path(), "bab93cd6").unwrap_err().to_string();
        assert!(
            message.starts_with("session: several sessions match bab93cd6: "),
            "{message}"
        );
        assert!(message.contains("--a--"), "{message}");
    }

    #[test]
    fn a_missing_id_is_an_error_naming_it() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("--a--");
        session_in(&folder, Path::new("/work/a"), FULL, "one");
        let error = find(&folder, root.path(), "00000000-0000-0000-0000-000000000000").unwrap_err();
        assert_eq!(
            error.to_string(),
            "session: no session with id 00000000-0000-0000-0000-000000000000"
        );
    }

    #[test]
    fn a_session_of_another_folder_is_found_under_the_root() {
        let root = tempfile::tempdir().unwrap();
        let here = root.path().join("--here--");
        let other = root.path().join("--other--");
        let (id, path) = session_in(&other, Path::new("/other"), FULL, "elsewhere");
        assert_eq!(find(&here, root.path(), &id).unwrap(), path);
    }

    #[test]
    fn this_folders_match_wins_over_another_folders() {
        let root = tempfile::tempdir().unwrap();
        let here = root.path().join("--here--");
        let other = root.path().join("--other--");
        let (_, path) = session_in(&here, Path::new("/here"), FULL, "mine");
        session_in(&other, Path::new("/other"), OTHER, "theirs");
        // The prefix matches both sessions.
        assert_eq!(find(&here, root.path(), "bab93cd6").unwrap(), path);
    }

    #[test]
    fn a_missing_root_finds_nothing_and_creates_nothing() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("no-sessions");
        assert!(find(&missing.join("--a--"), &missing, FULL).is_err());
        assert!(!missing.exists());
    }
}
