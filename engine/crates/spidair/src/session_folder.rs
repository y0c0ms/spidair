//! The folder a session runs in. A session records the folder it was started in (`cwd` in its header). Starting on a
//! session of another folder (`-c`, `--session <file or id>`) moves the run into that folder before anything reads the
//! folder: the working directory is the one every tool, the footer, the project's context files, the extensions and the
//! child agents use. A session brought over from another tool records that tool's folder: the run moves there only when the
//! operator says yes, and never into the root or the home directory. A recorded folder that does not exist, or does not answer (a share whose host is gone), keeps the run
//! where it is, and the run says so once.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use spidair_session::Session;
use spidair_types::Result;
use spidair_types::startup_steps::{waiting, within};

use crate::args::Args;
use crate::config::{AgentDir, Config, Env};
use crate::session_lookup;

/// How long the folder a session records may take to answer. A disk that has to spin up answers in time; a share whose host is
/// gone takes tens of seconds to fail, or never does.
const FOLDER_LIMIT: Duration = Duration::from_secs(10);

/// Waits until the folder `dir` answers. For a folder the start cannot do without, so there is no limit: the loading screen and
/// the log name it (`what`), and ctrl+c ends the start. What the answer is does not matter here: whoever uses the folder
/// handles a missing one.
pub(crate) fn wait_for(what: &str, dir: &Path) {
    let _step = waiting(format!("{what} {}", dir.display()));
    let _ = fs::metadata(dir);
}

/// Where a session recorded in one folder belongs, for a start in another.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Folder {
    /// This folder, or none is recorded: nothing moves.
    Here,
    /// The recorded folder exists and is another one: the run moves there.
    Enter(PathBuf),
    /// The recorded folder does not exist here (gone, or a path of another system): the run stays here.
    Gone(PathBuf),
    /// The recorded folder has not answered within [`FOLDER_LIMIT`]: the run stays here.
    Silent(PathBuf),
}

/// The folder a session that records `recorded` belongs to, for a run in `current`. The two are compared as the
/// filesystem resolves them, so one folder spelled two ways (a Windows `C:\proj` and `\\?\C:\proj`, a symlink) is the
/// same folder. The filesystem is asked on another thread, for [`FOLDER_LIMIT`] at most.
pub(crate) fn folder_for(recorded: &str, current: &Path) -> Folder {
    folder_within(FOLDER_LIMIT, recorded, current, folder_now)
}

fn folder_within(
    limit: Duration,
    recorded: &str,
    current: &Path,
    ask: impl FnOnce(PathBuf, &Path) -> Folder + Send + 'static,
) -> Folder {
    if recorded.is_empty() {
        return Folder::Here;
    }
    let (path, here) = (PathBuf::from(recorded), current.to_path_buf());
    let what = format!("the session's folder {recorded}");
    within(limit, what, {
        let path = path.clone();
        move || ask(path, &here)
    })
    .unwrap_or(Folder::Silent(path))
}

/// [`folder_for`] of the folder `path`, for as long as the filesystem takes.
fn folder_now(path: PathBuf, current: &Path) -> Folder {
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

/// Whether a run may move into another folder because a session records it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Move {
    /// The session is spidair's own: the operator worked there with it.
    Enter,
    /// The session was brought over from another tool: only the operator can say that the run moves there.
    Ask,
    /// The run stays, whatever the operator would say; the text is why.
    Stay(String),
}

/// Whether the run moves into `folder`, which the session file at `path` records. The one rule for the start and for `/resume`.
/// A file that cannot be read may be an imported one.
pub(crate) fn move_for(path: &Path, folder: &Path) -> Move {
    if matches!(Session::imported_from(path), Ok(None)) {
        return Move::Enter;
    }
    match refused_folder(folder) {
        Some(why) => Move::Stay(format!(
            "The session opens here, not in {why} it records: {}",
            folder.display()
        )),
        None => Move::Ask,
    }
}

/// The line a run says when it stays out of the folder an imported session records.
pub(crate) fn stay_notice(folder: &Path) -> String {
    format!(
        "The run stays in this folder; the session records {}.",
        folder.display()
    )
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

/// The line a run says when its session's folder does not answer.
pub(crate) fn silent_notice(folder: &Path) -> String {
    format!(
        "The session opens in this folder: its own, {}, does not answer.",
        folder.display()
    )
}

/// Moves the run into the folder of the session the arguments open, when that session records another folder which exists,
/// and names the session's file in `args` (absolute, so it is still found after the move; `-c` names it too). A recorded
/// folder that does not exist leaves the run here, with the notice in `args.folder_notice`. A session brought over from another
/// tool moves nothing here: the interactive start asks (`args.folder_question`), every other mode stays and says so. The engine
/// a restart starts works where the old one did. A start with no session to open (none named, `--no-session`) is left alone.
pub(crate) fn enter(args: &mut Args) -> Result<()> {
    // A subagent child runs in the folder its parent gave it (a worktree, say), whatever its session file records.
    if args.no_session || !(args.resume || args.session.is_some()) || crate::subagents::spawn_depth(&Env::process()) > 0
    {
        return Ok(());
    }
    let current = std::env::current_dir()?;
    let config = Config::load(AgentDir::locate()?, Env::process())?;
    let step = waiting(match &args.session {
        Some(named) => format!("the session {}", named.display()),
        None => "the last session of this folder".to_owned(),
    });
    let Some(path) = session_path(args, &config, &current) else {
        return Ok(());
    };
    // A file that cannot be read is reported by the start's own open, in this folder.
    let Ok(recorded) = Session::recorded_cwd(&path) else {
        return Ok(());
    };
    drop(step);
    args.resume = false;
    args.session = Some(std::path::absolute(&path)?);
    if let Some(folder) = crate::restart::folder_at_start(crate::restart::start_value)
        && std::env::set_current_dir(folder).is_ok()
    {
        return Ok(());
    }
    match folder_for(&recorded, &current) {
        Folder::Here => {}
        Folder::Enter(folder) => match move_for(&path, &folder) {
            Move::Enter => std::env::set_current_dir(folder)?,
            Move::Ask if crate::interactive::wanted(args) => args.folder_question = Some(folder),
            Move::Ask => args.folder_notice = Some(stay_notice(&folder)),
            Move::Stay(why) => args.folder_notice = Some(why),
        },
        Folder::Gone(folder) => args.folder_notice = Some(gone_notice(&folder)),
        Folder::Silent(folder) => args.folder_notice = Some(silent_notice(&folder)),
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
    fn a_recorded_folder_that_does_not_answer_keeps_the_run_here() {
        let (_hold, held) = std::sync::mpsc::channel::<()>();
        let share = Path::new("/mnt/share/project");
        let asked = std::time::Instant::now();
        let folder = folder_within(
            Duration::from_millis(50),
            "/mnt/share/project",
            Path::new("/work"),
            move |_, _| {
                held.recv().ok();
                Folder::Here
            },
        );
        assert_eq!(folder, Folder::Silent(share.to_path_buf()));
        assert!(
            asked.elapsed() < Duration::from_secs(5),
            "it did not wait for the share"
        );
        assert!(silent_notice(share).contains("/mnt/share/project, does not answer"));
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

    /// Its own session moves the run; an imported one asks, or stays when the folder is the home directory or the root. A file
    /// nobody can read is not taken for an own one.
    #[test]
    fn only_a_session_of_spidairs_own_moves_the_run_without_a_question() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("project");
        fs::create_dir_all(&folder).unwrap();
        let mut own = Session::create(dir.path(), &folder).unwrap();
        own.append_message(spidair_types::Message::User(spidair_types::UserMessage::new("hi")))
            .unwrap();
        assert_eq!(move_for(own.path(), &folder), Move::Enter);

        // Only a question, no answer: the import's header is all that says where it came from.
        let journal = dir.path().join("journal.jsonl");
        let header =
            serde_json::json!({"type": "session", "id": "j1", "timestamp": "2026-11-20T10:00:00.000Z", "cwd": folder});
        let asked = serde_json::json!({"type": "message", "id": "u1", "timestamp": "2026-11-20T10:00:00.000Z",
            "message": {"role": "user", "content": "hi"}});
        fs::write(&journal, format!("{header}\n{asked}\n")).unwrap();
        let imported = crate::resume_host::import(dir.path(), dir.path(), &journal, "omp").unwrap();
        assert_eq!(move_for(&imported.path, &folder), Move::Ask);
        assert_eq!(move_for(&dir.path().join("none.jsonl"), &folder), Move::Ask);
        let root = folder.ancestors().last().unwrap();
        let Move::Stay(why) = move_for(&imported.path, root) else {
            panic!("the root is never moved into");
        };
        assert!(why.contains("the root of the file system"), "{why}");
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
