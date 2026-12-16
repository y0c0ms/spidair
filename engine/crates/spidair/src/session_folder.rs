//! The folder a session runs in. A session records the folder it was started in (`cwd` in its header). Starting on a
//! session of another folder (`-c`, `--session <file or id>`) moves the run into that folder before anything reads the
//! folder: the working directory is the one every tool, the footer, the project's context files, the extensions and the
//! child agents use. A recorded folder that does not exist keeps the run where it is, and the run says so once.

use std::fs;
use std::path::{Path, PathBuf};

use spidair_session::{Entry, Session};
use spidair_types::Result;

use crate::args::Args;
use crate::config::{AgentDir, Config, Env};
use crate::session_lookup;

/// Where a session recorded in one folder belongs, for a start in another.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Folder {
    /// This folder, or none is recorded: nothing moves.
    Here,
    /// The recorded folder exists and is another one: the run moves there.
    Enter(PathBuf),
    /// The recorded folder does not exist here (gone, or a path of another system): the run stays here.
    Gone(PathBuf),
}

/// The folder a session that records `recorded` belongs to, for a run in `current`. The two are compared as the
/// filesystem resolves them, so one folder spelled two ways (a Windows `C:\proj` and `\\?\C:\proj`, a symlink) is the
/// same folder.
pub(crate) fn folder_for(recorded: &str, current: &Path) -> Folder {
    if recorded.is_empty() {
        return Folder::Here;
    }
    let path = PathBuf::from(recorded);
    let target = path
        .is_absolute()
        .then(|| fs::canonicalize(&path).ok())
        .flatten()
        .filter(|target| target.is_dir());
    let Some(target) = target else {
        return Folder::Gone(path);
    };
    if fs::canonicalize(current).is_ok_and(|here| here == target) {
        Folder::Here
    } else {
        Folder::Enter(path)
    }
}

/// Whether `session` was brought over from another tool: sesync marks the assistant messages it converts (see
/// `IMPORTED_FROM`). Only the path is read: the messages the session would show.
pub(crate) fn brought_over(session: &Session) -> bool {
    session.path_entries().is_ok_and(|entries| {
        entries.iter().any(|entry| {
            matches!(entry, Entry::Message(m) if matches!(&m.message, spidair_types::Message::Assistant(a) if a.is_imported()))
        })
    })
}

/// Why the run may not move into `folder` for a session brought over from another tool: the root of the file system and
/// the home directory. `None` when it may move there.
pub(crate) fn refused_folder(folder: &Path) -> Option<&'static str> {
    let target = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    if target.parent().is_none() {
        return Some("the root of the file system");
    }
    let get = |key: &str| std::env::var(key).ok();
    let home = spidair_types::home::home_from(&get, cfg!(windows))?;
    let home = fs::canonicalize(&home).unwrap_or(home);
    (home == target).then_some("the home directory")
}

/// The line a run says when its session's folder does not exist here.
pub(crate) fn gone_notice(folder: &Path) -> String {
    format!(
        "The session's folder {} does not exist here; the session opens in this folder.",
        folder.display()
    )
}

/// Moves the run into the folder of the session the arguments open, when that session records another folder which exists,
/// and names the session's file in `args` (absolute, so it is still found after the move; `-c` names it too). A recorded
/// folder that does not exist leaves the run here, with the notice in `args.folder_notice`. A start with no session to
/// open (none named, `--no-session`) is left alone.
pub(crate) fn enter(args: &mut Args) -> Result<()> {
    // A subagent child runs in the folder its parent gave it (a worktree, say), whatever its session file records.
    if args.no_session || !(args.resume || args.session.is_some()) || crate::subagents::spawn_depth(&Env::process()) > 0
    {
        return Ok(());
    }
    let current = std::env::current_dir()?;
    let config = Config::load(AgentDir::locate()?, Env::process())?;
    let Some(path) = session_path(args, &config, &current) else {
        return Ok(());
    };
    // A file that cannot be read is reported by the start's own open, in this folder.
    let Ok(recorded) = Session::recorded_cwd(&path) else {
        return Ok(());
    };
    args.resume = false;
    args.session = Some(std::path::absolute(&path)?);
    match folder_for(&recorded, &current) {
        Folder::Here => {}
        Folder::Enter(folder) => std::env::set_current_dir(folder)?,
        Folder::Gone(folder) => args.folder_notice = Some(gone_notice(&folder)),
    }
    Ok(())
}

/// The session file a start with these arguments opens, as the start itself finds it: the `--session` file that exists,
/// the file the id names (this folder's sessions first, then every folder's), or the most recent of this folder for
/// `-c`. `None` when the start creates its session, or names nothing that exists (the start reports that).
fn session_path(args: &Args, config: &Config, current: &Path) -> Option<PathBuf> {
    let dir = config.sessions_dir(current).ok()?;
    match &args.session {
        Some(arg) if arg.exists() => Some(arg.clone()),
        Some(arg) if session_lookup::is_session_id(arg) => {
            let root = config.dir().path().join("sessions");
            session_lookup::find(&dir, &root, &arg.to_string_lossy()).ok()
        }
        Some(_) => None,
        None => Session::most_recent(&dir).ok().flatten(),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;

    const FULL: &str = "bab93cd6-b154-4459-b17b-282e9638f758";

    fn args(text: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("spidair").chain(text.iter().copied())).unwrap()
    }

    /// A session of `cwd` in the sessions dir the config names for it; returns its id and file.
    fn session_of(config: &Config, cwd: &Path) -> (String, PathBuf) {
        let mut session = Session::create(&config.sessions_dir(cwd).unwrap(), cwd).unwrap();
        session
            .append_message(spidair_types::Message::User(spidair_types::UserMessage::new("hi")))
            .unwrap();
        (session.id().to_owned(), session.path().to_path_buf())
    }

    #[test]
    fn a_session_with_no_recorded_folder_stays_here() {
        assert_eq!(folder_for("", Path::new("/work")), Folder::Here);
    }

    #[test]
    fn the_folder_the_run_is_in_stays_and_another_existing_folder_is_entered() {
        let root = tempfile::tempdir().unwrap();
        let here = root.path().join("here");
        let there = root.path().join("there");
        fs::create_dir_all(&here).unwrap();
        fs::create_dir_all(&there).unwrap();
        assert_eq!(folder_for(&here.display().to_string(), &here), Folder::Here);
        assert_eq!(
            folder_for(&there.display().to_string(), &here),
            Folder::Enter(there.clone())
        );
    }

    #[test]
    fn a_recorded_folder_that_is_gone_is_reported_as_gone() {
        let root = tempfile::tempdir().unwrap();
        let gone = root.path().join("deleted");
        assert_eq!(folder_for(&gone.display().to_string(), root.path()), Folder::Gone(gone));
    }

    #[test]
    fn a_windows_path_is_no_folder_on_this_system_unless_it_exists() {
        // A session written on Windows, opened on another system: the path is not a folder here, and that is not an
        // error. A drive-letter path is absolute only on Windows, so both spellings name a missing folder everywhere.
        let current = tempfile::tempdir().unwrap();
        for recorded in ["D:\\no-such-spidair-folder\\proj", "\\no-such-spidair-folder\\proj"] {
            assert!(
                matches!(folder_for(recorded, current.path()), Folder::Gone(_)),
                "{recorded} is not a folder here"
            );
        }
    }

    #[test]
    fn the_root_and_the_home_directory_are_refused_for_an_imported_session() {
        assert_eq!(refused_folder(Path::new("/")), Some("the root of the file system"));
        let get = |key: &str| std::env::var(key).ok();
        if let Some(home) = spidair_types::home::home_from(&get, cfg!(windows)) {
            assert_eq!(refused_folder(&home), Some("the home directory"));
        }
        let work = tempfile::tempdir().unwrap();
        assert_eq!(
            refused_folder(work.path()),
            None,
            "an ordinary folder may be moved into"
        );
    }

    #[test]
    fn the_gone_notice_names_the_folder_once() {
        assert_eq!(
            gone_notice(Path::new("/work/proj")),
            "The session's folder /work/proj does not exist here; the session opens in this folder."
        );
    }

    #[test]
    fn the_file_a_start_opens_is_the_one_the_id_or_the_recent_file_names() {
        let agent = tempfile::tempdir().unwrap();
        let config = Config::load(
            AgentDir::new(agent.path()),
            Env::fixed(std::iter::empty::<(&str, &str)>()),
        )
        .unwrap();
        let folder = agent.path().join("project");
        fs::create_dir_all(&folder).unwrap();
        let (id, path) = session_of(&config, &folder);

        let by_id = args(&["--session", &id[..8]]);
        assert_eq!(session_path(&by_id, &config, &folder), Some(path.clone()));
        let recent = args(&["-c"]);
        assert_eq!(session_path(&recent, &config, &folder), Some(path.clone()));
        let named = args(&["--session", &path.display().to_string()]);
        assert_eq!(session_path(&named, &config, &folder), Some(path));
        assert_eq!(session_path(&args(&["--session", FULL]), &config, &folder), None);
        assert_eq!(
            session_path(&args(&["--session", "fresh.jsonl"]), &config, &folder),
            None,
            "a file that does not exist is created by the start"
        );
    }
}
