//! Platform reads of the llama-swap scan: the running processes' argv (Linux `/proc`, a PowerShell listing on Windows,
//! empty elsewhere) and creating a private file.

/// PowerShell script that prints the command line of every process that has one, as a JSON array (`-InputObject`, not
/// a pipe: piping unrolls the array in Windows PowerShell 5.1). A single line prints as a bare JSON string.
#[cfg(windows)]
const PROCESS_LISTING_SCRIPT: &str = "ConvertTo-Json -InputObject @(Get-CimInstance Win32_Process | \
     Where-Object { $_.CommandLine } | ForEach-Object { $_.CommandLine }) -Compress";

/// Argument vectors of the running processes. Unreadable processes are skipped.
#[cfg(target_os = "linux")]
pub(super) fn process_argvs() -> Vec<Vec<String>> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter_map(|e| std::fs::read(e.path().join("cmdline")).ok())
        .map(|raw| {
            raw.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<String>>()
        })
        .filter(|argv| !argv.is_empty())
        .collect()
}

/// The longest the PowerShell listing may take. A WMI query can stall on a busy machine (a CI runner took over 60 s,
/// 2026-12-20); past this the listing is killed and the scan sees no processes, as for any failed listing.
#[cfg(windows)]
const PROCESS_LISTING_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Argument vectors of the running processes: every command line listed by PowerShell (`Win32_Process`). A failed
/// spawn, a non-zero exit, unreadable output or a listing slower than `PROCESS_LISTING_LIMIT` gives an empty list.
#[cfg(windows)]
pub(super) fn process_argvs() -> Vec<Vec<String>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    let powershell = std::path::PathBuf::from(root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let mut command = std::process::Command::new(powershell);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command", PROCESS_LISTING_SCRIPT])
        .creation_flags(CREATE_NO_WINDOW);
    match stdout_within(command, PROCESS_LISTING_LIMIT) {
        Some(bytes) => std::str::from_utf8(&bytes).map_or_else(|_| Vec::new(), parse_command_line_listing),
        None => Vec::new(),
    }
}

/// Runs `command` and returns its stdout when it exits successfully within `limit`; past the limit the child is
/// killed, with every process it started. A failed spawn, a non-zero exit or the limit gives `None`. Stdout is read on its own thread, so a full pipe
/// cannot block the child while the wait polls.
#[cfg(any(windows, test))]
pub(super) fn stdout_within(mut command: std::process::Command, limit: std::time::Duration) -> Option<Vec<u8>> {
    use std::io::Read as _;
    use std::process::Stdio;

    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                // The whole tree, read while the child lives: a process it started would run on for its full time.
                spidair_proctree::kill(&spidair_proctree::tree_pids(child.id()));
                let _ = child.wait();
                break None;
            }
        }
    };
    // Past the limit the reader is not waited for: a process that left the tree (its parent already gone) can hold the
    // pipe open, and joining would wait for it. The detached thread ends at the pipe's EOF.
    status.filter(std::process::ExitStatus::success)?;
    reader.join().ok()
}

/// Argument vectors of the running processes: not read on this system.
#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn process_argvs() -> Vec<Vec<String>> {
    Vec::new()
}

/// Parses the PowerShell listing: a JSON array of command-line strings, or a bare string when there is exactly one.
/// Anything else (garbage, `null`, non-string items) contributes nothing; lines that split to no argv are dropped.
#[cfg(any(windows, test))]
fn parse_command_line_listing(json: &str) -> Vec<Vec<String>> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json.trim_start_matches('\u{feff}')) else {
        return Vec::new();
    };
    let lines: Vec<String> = match value {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        serde_json::Value::String(line) => vec![line],
        _ => Vec::new(),
    };
    lines
        .iter()
        .map(|line| split_command_line(line))
        .filter(|argv| !argv.is_empty())
        .collect()
}

/// Splits one command line into argv with the `CommandLineToArgvW` rules: spaces and tabs separate arguments outside
/// quotes; `2n` backslashes before a quote give `n` backslashes and toggle quoting, `2n+1` give `n` and a literal
/// quote; other backslashes are literal; `""` inside quotes is a literal quote; a quoted empty string is an argument.
#[cfg(any(windows, test))]
fn split_command_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut in_quotes = false;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                let start = i;
                while i < chars.len() && chars[i] == '\\' {
                    i += 1;
                }
                let count = i - start;
                in_arg = true;
                // Before a quote the backslashes pair up; an odd one escapes the quote. An even count leaves the
                // quote to the next loop turn, which toggles quoting. Elsewhere every backslash is literal.
                let quote_follows = chars.get(i) == Some(&'"');
                let escaped = quote_follows && count % 2 == 1;
                current.extend(std::iter::repeat_n('\\', if quote_follows { count / 2 } else { count }));
                if escaped {
                    current.push('"');
                    i += 1;
                }
                continue;
            }
            '"' => {
                in_arg = true;
                if in_quotes && chars.get(i + 1) == Some(&'"') {
                    current.push('"');
                    i += 2;
                    continue;
                }
                in_quotes = !in_quotes;
            }
            ' ' | '\t' if !in_quotes => {
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            }
            c => {
                in_arg = true;
                current.push(c);
            }
        }
        i += 1;
    }
    if in_arg {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::{parse_command_line_listing, split_command_line};

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn plain_command_line_splits_on_spaces() {
        assert_eq!(
            split_command_line("llama-swap --listen 127.0.0.1:8080"),
            words(&["llama-swap", "--listen", "127.0.0.1:8080"])
        );
        assert_eq!(split_command_line("  a\tb  "), words(&["a", "b"]));
        assert_eq!(split_command_line("   "), Vec::<String>::new());
        assert_eq!(split_command_line(""), Vec::<String>::new());
    }

    #[test]
    fn quoted_path_with_spaces_is_one_argument() {
        assert_eq!(
            split_command_line(r#""C:\Program Files\llama\llama-swap.exe" --listen 127.0.0.1:8080"#),
            words(&[r"C:\Program Files\llama\llama-swap.exe", "--listen", "127.0.0.1:8080"])
        );
    }

    #[test]
    fn escaped_quotes_inside_an_argument() {
        // Outside quotes `\"` is a literal quote; inside quotes it is one too.
        assert_eq!(split_command_line(r#"x \"a\""#), words(&["x", "\"a\""]));
        assert_eq!(split_command_line(r#"x "say \"hi\"""#), words(&["x", "say \"hi\""]));
        // `""` inside quotes is a literal quote too.
        assert_eq!(split_command_line(r#"x "a""b" c"#), words(&["x", r#"a"b"#, "c"]));
    }

    #[test]
    fn backslashes_before_a_quote_are_halved_and_may_escape_it() {
        // 2 backslashes + quote: one backslash, and the quote opens quoting (the space stays inside).
        assert_eq!(split_command_line(r#"a\\"b c""#), words(&["a\\b c"]));
        // 3 backslashes + quote: one backslash and a literal quote.
        assert_eq!(split_command_line(r#"a\\\"b"#), words(&[r#"a\"b"#]));
        // 2 backslashes + quote closes a quoted run: `"dir\\"` is `dir\`.
        assert_eq!(split_command_line(r#""dir\\" next"#), words(&["dir\\", "next"]));
        // Backslashes not before a quote are literal.
        assert_eq!(split_command_line(r"C:\bin\x"), words(&[r"C:\bin\x"]));
    }

    #[test]
    fn quoted_empty_string_is_an_argument() {
        assert_eq!(split_command_line(r#"tool "" end"#), words(&["tool", "", "end"]));
        assert_eq!(split_command_line(r#""""#), words(&[""]));
    }

    #[test]
    fn listing_array_of_command_lines() {
        let json = r#"["C:\\Program Files\\llama\\llama-swap.exe --listen 127.0.0.1:8080",
            "\"C:\\Program Files\\llama\\llama-swap.exe\" --listen 127.0.0.1:9090",
            "x \\\"a\\\"", "llama-swap -config \"c d.yaml\""]"#;
        assert_eq!(
            parse_command_line_listing(json),
            vec![
                words(&[
                    r"C:\Program",
                    r"Files\llama\llama-swap.exe",
                    "--listen",
                    "127.0.0.1:8080"
                ]),
                words(&[r"C:\Program Files\llama\llama-swap.exe", "--listen", "127.0.0.1:9090"]),
                words(&["x", r#""a""#]),
                words(&["llama-swap", "-config", "c d.yaml"]),
            ]
        );
    }

    #[test]
    fn listing_single_item_as_bare_string() {
        let json = r#""llama-swap --listen 127.0.0.1:8080""#;
        assert_eq!(
            parse_command_line_listing(json),
            vec![words(&["llama-swap", "--listen", "127.0.0.1:8080"])]
        );
    }

    #[test]
    fn listing_empty_array_is_empty() {
        assert_eq!(parse_command_line_listing("[]"), Vec::<Vec<String>>::new());
        assert_eq!(parse_command_line_listing("[]\r\n"), Vec::<Vec<String>>::new());
    }

    #[test]
    fn listing_null_garbage_and_wrong_shapes_are_empty() {
        assert_eq!(parse_command_line_listing("null"), Vec::<Vec<String>>::new());
        assert_eq!(parse_command_line_listing(""), Vec::<Vec<String>>::new());
        assert_eq!(parse_command_line_listing("not json at all"), Vec::<Vec<String>>::new());
        assert_eq!(parse_command_line_listing("{\"a\":1}"), Vec::<Vec<String>>::new());
        assert_eq!(parse_command_line_listing("42"), Vec::<Vec<String>>::new());
        assert_eq!(parse_command_line_listing("[null, 3, {}]"), Vec::<Vec<String>>::new());
    }

    #[test]
    fn listing_skips_non_strings_and_blank_lines() {
        assert_eq!(
            parse_command_line_listing(r#"[null, "  ", "llama-swap -listen :1"]"#),
            vec![words(&["llama-swap", "-listen", ":1"])]
        );
    }

    #[test]
    fn listing_tolerates_a_byte_order_mark_and_surrounding_whitespace() {
        assert_eq!(
            parse_command_line_listing("\u{feff}[\"a b\"]\r\n"),
            vec![words(&["a", "b"])]
        );
    }
}

#[cfg(test)]
mod trailing_backslash_tests {
    use super::*;

    #[test]
    fn a_trailing_backslash_is_a_character_of_the_last_word() {
        assert_eq!(split_command_line("a\\"), vec!["a\\".to_string()]);
    }

    #[test]
    fn an_escaped_quote_does_not_open_a_quoted_run() {
        assert_eq!(
            split_command_line("a\\\"b c"),
            vec!["a\"b".to_string(), "c".to_string()]
        );
    }
}

#[cfg(all(test, unix))]
mod limit_tests {
    use super::stdout_within;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn a_listing_that_stalls_is_killed_at_the_limit_with_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids");
        let mut command = Command::new("sh");
        // The shell waits on a child that holds the pipe, as a stalled PowerShell's children would.
        command.args(["-c", "sleep 30 & echo $$ $! > \"$0\"; wait"]).arg(&pids);
        let start = Instant::now();
        assert_eq!(stdout_within(command, Duration::from_secs(2)), None);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the stalled child was not waited out: {:?}",
            start.elapsed()
        );
        let pids = std::fs::read_to_string(&pids).expect("the shell wrote the pids");
        let pids: Vec<&str> = pids.split_whitespace().collect();
        assert_eq!(pids.len(), 2, "{pids:?}");
        // `kill -0` succeeds for a running process and for one not yet reaped: the orphan's new parent gets a moment.
        let alive = |pid: &str| {
            Command::new("sh")
                .args(["-c", "kill -0 \"$0\" 2>/dev/null", pid])
                .status()
                .unwrap()
                .success()
        };
        for pid in pids {
            let gone = (0..200).any(|_| {
                std::thread::sleep(Duration::from_millis(10));
                !alive(pid)
            });
            assert!(gone, "process {pid} of the stalled listing is still there");
        }
    }

    #[test]
    fn a_listing_within_the_limit_returns_its_output() {
        let mut command = Command::new("sh");
        command.args(["-c", "printf '[\"a\"]'"]);
        assert_eq!(
            stdout_within(command, Duration::from_secs(10)).as_deref(),
            Some(&b"[\"a\"]"[..])
        );
    }

    #[test]
    fn a_failed_listing_gives_nothing() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo partial; exit 3"]);
        assert_eq!(stdout_within(command, Duration::from_secs(10)), None);
    }
}
