//! The line the interactive TUI prints on the normal screen once it has quit (issue #38): the command that resumes the
//! session. It is printed after the alternate screen is restored, and only for a session that holds a message. Its
//! quoting follows the shell the operator will paste it into: POSIX double quotes everywhere, and on Windows the form
//! that Git Bash and PowerShell both read the same way, or both forms when a path needs more than that.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::compact_host::{SharedSession, lock};

/// The start of every resume line.
const LEAD: &str = "Resume this session";

/// Prints the resume line for `session` on the normal screen. Nothing is printed without a session, for an empty one,
/// or when the session cannot be read (its stats are the message count).
pub(crate) fn print_on_exit(session: Option<&SharedSession>) {
    let Some(shared) = session else {
        return;
    };
    let (path, cwd, messages) = {
        let mut session = lock(shared);
        if let Err(e) = session.save_unsaved() {
            let lost = session.unsaved();
            // As below: a closed stdout is not worth a report.
            writeln!(io::stdout(), "{lost} message(s) of this session are not saved: {e}").ok();
        }
        let messages = session.stats().map_or(0, |stats| stats.messages);
        (session.path().to_owned(), PathBuf::from(session.cwd()), messages)
    };
    if messages == 0 {
        return;
    }
    let process_cwd = std::env::current_dir().ok();
    let cwd = cd_target(cwd, process_cwd.as_deref());
    let mut out = io::stdout().lock();
    for line in lines(&path, &cwd, process_cwd.as_deref(), cfg!(windows)) {
        // The terminal is restored and the process is leaving: a closed stdout is not worth a report.
        writeln!(out, "{line}").ok();
    }
    out.flush().ok();
}

/// The folder the resume line goes to: the session's own, or the process's folder when the session's is gone (a session
/// whose folder is missing opens where it is started, and a `cd` into the missing one would stop the line).
fn cd_target(session_cwd: PathBuf, process_cwd: Option<&Path>) -> PathBuf {
    match process_cwd {
        Some(here) if !session_cwd.is_dir() => here.to_owned(),
        _ => session_cwd,
    }
}

/// The resume line(s) for the session file `path`, recorded in the folder `session_cwd`, when the process is in
/// `process_cwd` (`None` when it cannot tell). A different folder gets a `cd` first. On Windows, one line when no `cd` is
/// needed and a double-quoted path reads the same in Git Bash and PowerShell; otherwise one line per shell.
pub(crate) fn lines(path: &Path, session_cwd: &Path, process_cwd: Option<&Path>, windows: bool) -> Vec<String> {
    let path = path.display().to_string();
    let cwd = session_cwd.display().to_string();
    let elsewhere = process_cwd != Some(session_cwd);
    if !windows {
        let cd = if elsewhere {
            format!("cd {} && ", posix_double(&cwd))
        } else {
            String::new()
        };
        return vec![format!("{LEAD}: {cd}spidair --session {}", posix_double(&path))];
    }
    // Git Bash joins the `cd` and the command with `&&`; Windows PowerShell 5.1 has no `&&`, so its form uses `;`. Its
    // quotes are double quotes for plain paths and single quotes otherwise.
    let plain = plain_in_both(&path) && plain_in_both(&cwd);
    if plain && !elsewhere {
        return vec![format!("{LEAD}: spidair --session {}", double_quoted(&path))];
    }
    let (ps_dir, ps_path) = if plain {
        (double_quoted(&cwd), double_quoted(&path))
    } else {
        (powershell_single(&cwd), powershell_single(&path))
    };
    let (bash_cd, ps_cd) = if elsewhere {
        (format!("cd {} && ", posix_double(&cwd)), format!("cd {ps_dir}; "))
    } else {
        (String::new(), String::new())
    };
    vec![
        format!("{LEAD} (Git Bash): {bash_cd}spidair --session {}", posix_double(&path)),
        format!("{LEAD} (PowerShell): {ps_cd}spidair --session {ps_path}"),
    ]
}

/// `text` in double quotes with nothing escaped: the form that needs no escape when no character is special.
fn double_quoted(text: &str) -> String {
    format!("\"{text}\"")
}

/// `text` in POSIX double quotes (Git Bash, sh): `\`, `$`, `` ` `` and `"` are escaped with a backslash.
fn posix_double(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        if matches!(c, '\\' | '$' | '`' | '"') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// `text` in PowerShell single quotes, which take every character literally; a `'` is doubled.
fn powershell_single(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Whether `text` reads the same inside plain double quotes in Git Bash and in PowerShell: no `"`, `$` or `` ` ``, no
/// `\\` (Git Bash reads it as one `\`), and no trailing `\` (it would escape the closing quote in Git Bash).
fn plain_in_both(text: &str) -> bool {
    !text.contains(['"', '$', '`']) && !text.contains(r"\\") && !text.ends_with('\\')
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{cd_target, lines};

    fn one(path: &str, cwd: &str, process: Option<&str>, windows: bool) -> Vec<String> {
        lines(Path::new(path), Path::new(cwd), process.map(Path::new), windows)
    }

    #[test]
    fn a_session_whose_folder_is_gone_resumes_from_here_without_a_cd() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let here = dir.path().join("here");
        let gone = dir.path().join("removed");
        std::fs::create_dir(&here).unwrap_or_else(|e| panic!("{e}"));
        let target = cd_target(gone, Some(&here));
        assert_eq!(
            lines(Path::new("/s/a.jsonl"), &target, Some(&here), false),
            ["Resume this session: spidair --session \"/s/a.jsonl\""]
        );
        // A folder that is there still gets its `cd`.
        let there = dir.path().to_owned();
        assert_eq!(cd_target(there.clone(), Some(&here)), there);
    }

    #[test]
    fn a_unix_path_with_spaces_is_double_quoted_and_needs_no_cd_in_its_folder() {
        let got = one(
            "/home/me/.spidair/sessions/UNI PROJECTS/s.jsonl",
            "/home/me/UNI PROJECTS",
            Some("/home/me/UNI PROJECTS"),
            false,
        );
        assert_eq!(
            got,
            ["Resume this session: spidair --session \"/home/me/.spidair/sessions/UNI PROJECTS/s.jsonl\""]
        );
    }

    #[test]
    fn a_unix_session_in_another_folder_gets_a_cd_prefix() {
        let got = one("/s/a.jsonl", "/work/UNI PROJECTS", Some("/elsewhere"), false);
        assert_eq!(
            got,
            ["Resume this session: cd \"/work/UNI PROJECTS\" && spidair --session \"/s/a.jsonl\""]
        );
    }

    #[test]
    fn a_missing_process_folder_gets_the_cd_prefix_too() {
        let got = one("/s/a.jsonl", "/work", None, false);
        assert_eq!(
            got,
            ["Resume this session: cd \"/work\" && spidair --session \"/s/a.jsonl\""]
        );
    }

    #[test]
    fn unix_double_quotes_escape_the_characters_a_shell_expands() {
        let got = one("/s/a$b `x` \"q\" back\\slash.jsonl", "/w", Some("/w"), false);
        assert_eq!(
            got,
            ["Resume this session: spidair --session \"/s/a\\$b \\`x\\` \\\"q\\\" back\\\\slash.jsonl\""]
        );
    }

    #[test]
    fn a_plain_windows_path_is_one_double_quoted_line_for_both_shells() {
        let got = one(
            r"C:\Users\me\.spidair\sessions\UNI PROJECTS\s.jsonl",
            r"C:\Users\me\UNI PROJECTS",
            Some(r"C:\Users\me\UNI PROJECTS"),
            true,
        );
        assert_eq!(
            got,
            [r#"Resume this session: spidair --session "C:\Users\me\.spidair\sessions\UNI PROJECTS\s.jsonl""#]
        );
    }

    #[test]
    fn a_windows_session_elsewhere_prints_each_shell_its_own_cd_separator() {
        let got = one(r"C:\s\a.jsonl", r"C:\UNI PROJECTS", Some(r"C:\other"), true);
        assert_eq!(
            got,
            [
                r#"Resume this session (Git Bash): cd "C:\\UNI PROJECTS" && spidair --session "C:\\s\\a.jsonl""#,
                r#"Resume this session (PowerShell): cd "C:\UNI PROJECTS"; spidair --session "C:\s\a.jsonl""#,
            ]
        );
    }

    #[test]
    fn powershell_never_gets_and_and_and_bash_never_gets_semicolon_after_a_cd() {
        let got = one(r"C:\a$b\s.jsonl", r"C:\a$b", Some(r"C:\x"), true);
        assert!(got[0].contains(" && ") && !got[0].contains(';'), "{got:?}");
        assert!(got[1].contains("; ") && !got[1].contains("&&"), "{got:?}");
    }

    #[test]
    fn a_single_quote_in_a_windows_path_is_plain_in_double_quotes() {
        let got = one(r"C:\it's\s.jsonl", r"C:\it's", Some(r"C:\it's"), true);
        assert_eq!(got, [r#"Resume this session: spidair --session "C:\it's\s.jsonl""#]);
    }

    #[test]
    fn a_windows_path_with_a_dollar_prints_both_shell_forms() {
        let got = one(r"C:\a$b\s.jsonl", r"C:\a$b", Some(r"C:\a$b"), true);
        assert_eq!(
            got,
            [
                r#"Resume this session (Git Bash): spidair --session "C:\\a\$b\\s.jsonl""#,
                "Resume this session (PowerShell): spidair --session 'C:\\a$b\\s.jsonl'",
            ]
        );
    }

    #[test]
    fn a_windows_folder_elsewhere_with_a_dollar_gets_the_cd_in_both_forms() {
        let got = one(r"C:\a$b\s.jsonl", r"C:\a$b", Some(r"C:\x"), true);
        assert_eq!(
            got,
            [
                r#"Resume this session (Git Bash): cd "C:\\a\$b" && spidair --session "C:\\a\$b\\s.jsonl""#,
                "Resume this session (PowerShell): cd 'C:\\a$b'; spidair --session 'C:\\a$b\\s.jsonl'",
            ]
        );
    }

    #[test]
    fn a_doubled_single_quote_is_how_powershell_writes_one() {
        assert_eq!(super::powershell_single(r"C:\it's"), r"'C:\it''s'");
    }

    #[test]
    fn a_unc_path_or_a_trailing_backslash_takes_both_forms() {
        let unc = one(r"\\server\share\s.jsonl", r"C:\w", Some(r"C:\w"), true);
        assert_eq!(unc.len(), 2, "a UNC path takes both forms: {unc:?}");
        let trailing = one(r"C:\s.jsonl", r"C:\dir\", Some(r"C:\dir\"), true);
        assert_eq!(trailing.len(), 2, "a trailing backslash takes both forms: {trailing:?}");
    }
}
