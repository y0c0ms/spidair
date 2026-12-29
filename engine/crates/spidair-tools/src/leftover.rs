//! What a command means with the programs it leaves running. `server &` is a program for the time of the session: it ends with
//! spidair, as it ends with a terminal. Some commands say that they mean something else.

use spidair_bash::{Kind, Piece, Stage, Word};

/// Why a program was left running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Purpose {
    /// For the session (`server &`).
    Session,
    /// To go on after it, as from a terminal (`nohup server &`).
    Detached,
    /// Opened for the user (`xdg-open report.pdf`, `start report.docx`): it may hold work that is not saved.
    Opened,
}

/// The commands that take a program out of the terminal it was started in.
const DETACHERS: [&str; 3] = ["nohup", "setsid", "disown"];
/// The commands that open a file or a program for the user.
const OPENERS: [&str; 5] = ["xdg-open", "open", "start", "explorer", "cygstart"];
/// The names `PowerShell` has for that.
const PS_OPENERS: [&str; 5] = ["start-process", "saps", "start", "invoke-item", "ii"];
/// Commands that run the one after them.
const WRAPPERS: [&str; 5] = ["command", "env", "exec", "nice", "time"];
/// How deep a script in a script (`bash -c '...'`) is read.
const MAX_DEPTH: usize = 3;

/// What `command` means. One that cannot be read means nothing special.
pub(crate) fn purpose(command: &str) -> Purpose {
    in_script(command, 0)
}

fn in_script(command: &str, depth: usize) -> Purpose {
    let Ok(script) = spidair_bash::parse(command) else {
        return Purpose::Session;
    };
    let stages = script.pipelines.iter().flat_map(|pipeline| &pipeline.stages);
    stages
        .filter(|stage| stage.kind == Kind::Command)
        .map(|stage| in_stage(stage, depth))
        .max()
        .unwrap_or(Purpose::Session)
}

fn in_stage(stage: &Stage, depth: usize) -> Purpose {
    // Of a word that is known only at run time the start: `PATH=$PATH:x` is an assignment. It names no command here.
    let known = |word: &Word| match word.pieces.first() {
        _ if word.literal().is_some() => word.literal().unwrap_or_default(),
        Some(Piece::Text { text, .. }) if text.contains('=') => text.clone(),
        _ => String::new(),
    };
    let words: Vec<String> = stage.words.iter().map(known).collect();
    let runs = |word: &&String| !word.starts_with('-') && !word.contains('=') && !WRAPPERS.contains(&word.as_str());
    let Some(at) = words.iter().position(|word| runs(&word)) else {
        return Purpose::Session;
    };
    let name = program(&words[at]);
    let args = &words[at + 1..];
    match name.as_str() {
        name if OPENERS.contains(&name) => Purpose::Opened,
        "gio" if args.first().is_some_and(|arg| arg == "open") => Purpose::Opened,
        name if DETACHERS.contains(&name) => Purpose::Detached,
        "cmd" if starts(args, &["start"]) => Purpose::Opened,
        "powershell" | "pwsh" if starts(args, &PS_OPENERS) => Purpose::Opened,
        "sh" | "bash" if depth < MAX_DEPTH => args
            .iter()
            .skip_while(|arg| *arg != "-c")
            .nth(1)
            .map_or(Purpose::Session, |script| in_script(script, depth + 1)),
        _ => Purpose::Session,
    }
}

/// The name of the program `word` starts, without its folder and `.exe`.
fn program(word: &str) -> String {
    let name = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    name.strip_suffix(".exe").map_or(name.clone(), str::to_owned)
}

/// Whether a statement of the script that `args` holds for `cmd` or `PowerShell` begins with one of `names`.
fn starts(args: &[String], names: &[&str]) -> bool {
    let is_option = |arg: &&String| arg.starts_with(['/', '-']);
    let script: Vec<&str> = args.iter().skip_while(is_option).map(String::as_str).collect();
    script
        .join(" ")
        .to_ascii_lowercase()
        .split([';', '&', '|', '(', ')', '{', '}', '\n'])
        .filter_map(|statement| statement.split([' ', '"', '\'', '@']).find(|word| !word.is_empty()))
        .any(|word| names.contains(&word))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_says_what_the_program_it_leaves_is_for() {
        for (command, want) in [
            ("sleep 300 &", Purpose::Session),
            ("(npm start >/dev/null 2>&1 &)", Purpose::Session),
            ("cd web && python3 -m http.server & echo nohup", Purpose::Session),
            ("$START server &", Purpose::Session),
            ("nohup$X server &", Purpose::Session),
            ("A=1", Purpose::Session),
            ("echo 'no end", Purpose::Session),
            ("nohup ./server > log 2>&1 &", Purpose::Detached),
            ("cd web; (PORT=1 exec setsid -f server)", Purpose::Detached),
            ("/usr/bin/nohup server &", Purpose::Detached),
            ("env A=1 nohup server &", Purpose::Detached),
            ("PATH=.:$PATH A=\"$B\" nohup server &", Purpose::Detached),
            ("server & disown", Purpose::Detached),
            ("bash -c 'cd x; nohup server &'", Purpose::Detached),
            ("bash script.sh nohup", Purpose::Session),
            ("xdg-open report.pdf", Purpose::Opened),
            ("nohup server & xdg-open http://localhost:1", Purpose::Opened),
            ("gio open x.png", Purpose::Opened),
            ("gio info x.png", Purpose::Session),
            ("start report.docx", Purpose::Opened),
            ("explorer.exe .", Purpose::Opened),
            ("cmd //c start \"\" report.docx", Purpose::Opened),
            ("cmd.exe /c 'cd x & start report.docx'", Purpose::Opened),
            ("cmd //c npm start", Purpose::Session),
            (
                "powershell -NoProfile -Command \"cd x; Start-Process notepad\"",
                Purpose::Opened,
            ),
            ("powershell -NoProfile -Command \"npm start\"", Purpose::Session),
        ] {
            assert_eq!(purpose(command), want, "{command}");
        }
    }

    /// Scripts in scripts are read as deep as they are written by hand, and not without end.
    #[test]
    fn a_script_in_a_script_is_read_three_deep() {
        let nested = |depth: usize| {
            (0..depth).fold("nohup server &".to_owned(), |script, _| {
                format!("bash -c '{}'", script.replace('\'', r"'\''"))
            })
        };
        assert_eq!(purpose(&nested(3)), Purpose::Detached);
        assert_eq!(purpose(&nested(4)), Purpose::Session);
    }
}
