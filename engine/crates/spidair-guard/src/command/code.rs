//! What a program for an interpreter (`python -c`, `node -e`, a script in a here-document) says in its string literals: the
//! commands it runs, the files it opens, and every text. The code is scanned, not parsed: strings, comments and brackets.

/// The last name of a call that runs its argument as a command (`os.system`, `subprocess.run`, `child_process.execSync`).
const RUNNERS: [&str; 17] = [
    "system",
    "popen",
    "exec",
    "execSync",
    "execFile",
    "execFileSync",
    "spawn",
    "spawnSync",
    "Popen",
    "run",
    "call",
    "check_call",
    "check_output",
    "getoutput",
    "getstatusoutput",
    "shell_exec",
    "passthru",
];
/// The last name of a call that opens the file its first argument names.
const OPENERS: [&str; 6] = ["open", "readFileSync", "readFile", "Path", "file_get_contents", "read"];

/// How an interpreter writes comments and strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Language {
    /// `#` starts a comment.
    hash: bool,
    /// `//` and `/*` start one.
    slashes: bool,
    /// A string in backticks is run by a shell.
    backticks_run: bool,
}

/// The language of the interpreter `head`; `None`: it is none.
pub(super) fn language(head: &str) -> Option<Language> {
    let name = head.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let (hash, slashes, backticks_run) = match name {
        "python" | "py" => (true, false, false),
        "node" | "nodejs" | "deno" => (false, true, false),
        "perl" | "ruby" => (true, false, true),
        "php" => (true, true, true),
        _ => return None,
    };
    Some(Language {
        hash,
        slashes,
        backticks_run,
    })
}

/// A command that a program runs.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Run {
    /// A command line for a shell.
    Text(String),
    /// The words of one command.
    Words(Vec<String>),
}

/// The string literals of a program.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Program {
    pub(super) runs: Vec<Run>,
    /// The files it opens.
    pub(super) opens: Vec<String>,
    /// Every other literal.
    pub(super) texts: Vec<String>,
}

/// An open bracket.
struct Open {
    /// What is called, for a `(` behind a name.
    callee: Option<String>,
    /// It is a list (`[`).
    list: bool,
    /// Commas passed in it.
    commas: usize,
    /// The literals of a call that runs a command: the first argument, and the items of a list.
    first: Option<String>,
    items: Vec<String>,
}

/// Reads `code`.
pub(super) fn read(code: &str, language: Language) -> Program {
    let mut scan = Scan {
        code,
        at: 0,
        language,
        open: Vec::new(),
        out: Program::default(),
    };
    while let Some(c) = scan.code[scan.at..].chars().next() {
        scan.step(c);
    }
    while let Some(open) = scan.open.pop() {
        scan.close(open);
    }
    scan.out
}

struct Scan<'a> {
    code: &'a str,
    at: usize,
    language: Language,
    open: Vec<Open>,
    out: Program,
}

impl Scan<'_> {
    fn step(&mut self, c: char) {
        let rest = &self.code[self.at..];
        let line = rest.find('\n').unwrap_or(rest.len());
        match c {
            '#' if self.language.hash => self.at += line,
            '/' if self.language.slashes && rest.starts_with("//") => self.at += line,
            '/' if self.language.slashes && rest.starts_with("/*") => {
                self.at += rest.find("*/").map_or(rest.len(), |end| end + 2);
            }
            '/' if self.language.slashes && self.starts_regex() => {
                self.at += literal(&rest[1..], "/", false).map_or(1, |(_, len)| len + 2);
            }
            '\'' | '"' | '`' => self.string(c),
            '(' | '[' | '{' => {
                self.open.push(Open {
                    callee: (c == '(').then(|| callee(&self.code[..self.at])),
                    list: c == '[',
                    commas: 0,
                    first: None,
                    items: Vec::new(),
                });
                self.at += 1;
            }
            ')' | ']' | '}' => {
                if let Some(open) = self.open.pop() {
                    self.close(open);
                }
                self.at += 1;
            }
            ',' => {
                if let Some(open) = self.open.last_mut() {
                    open.commas += 1;
                }
                self.at += 1;
            }
            c => self.at += c.len_utf8(),
        }
    }

    /// Whether the `/` at the cursor starts a regular expression: a division has a value in front of it.
    fn starts_regex(&self) -> bool {
        let before = self.code[..self.at].trim_end().chars().next_back();
        before.is_none_or(|c| "(,=:[!&|?{};+".contains(c))
    }

    /// A string literal at the cursor. A quote with no end on its line is none: an apostrophe in a regular expression, say.
    fn string(&mut self, quote: char) {
        let rest = &self.code[self.at..];
        let triple: String = std::iter::repeat_n(quote, 3).collect();
        let long = quote != '`' && rest.starts_with(&triple);
        let mark = if long { triple.as_str() } else { &rest[..1] };
        let Some((text, len)) = literal(&rest[mark.len()..], mark, long || quote == '`') else {
            self.at += 1;
            return;
        };
        self.at += 2 * mark.len() + len;
        if quote == '`' && self.language.backticks_run {
            self.out.runs.push(Run::Text(text));
        } else {
            self.found(text);
        }
    }

    fn found(&mut self, text: String) {
        let runs = |open: &Open| open.callee.as_deref().is_some_and(|name| RUNNERS.contains(&name));
        match &mut self.open[..] {
            [.., call] if runs(call) && call.commas == 0 && call.first.is_none() => call.first = Some(text),
            [.., call, within] if runs(call) && within.list => call.items.push(text),
            [.., call] if call.commas == 0 && call.callee.as_deref().is_some_and(|name| OPENERS.contains(&name)) => {
                self.out.opens.push(text);
            }
            _ => self.out.texts.push(text),
        }
    }

    /// A bracket closes: a call that runs something has its words now.
    fn close(&mut self, open: Open) {
        let run = match (open.first, open.items) {
            (None, items) if items.is_empty() => return,
            (Some(text), items) if items.is_empty() => Run::Text(text),
            (first, items) => Run::Words(first.into_iter().chain(items).collect()),
        };
        self.out.runs.push(run);
    }
}

/// The last name in front of a `(`: `system` in `os.system(`.
fn callee(before: &str) -> String {
    let before = before.trim_end();
    let start = before
        .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
        .map_or(0, |at| at + before[at..].chars().next().map_or(1, char::len_utf8));
    before[start..].to_owned()
}

/// The text up to `mark` without its escapes, and the length of it as written. `lines`: it may run over lines.
fn literal(rest: &str, mark: &str, lines: bool) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((at, c)) = chars.next() {
        if rest[at..].starts_with(mark) {
            return Some((out, at));
        }
        match c {
            '\n' if !lines => return None,
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '\n' => {}
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_as(head: &str, code: &str) -> Program {
        read(code, language(head).unwrap())
    }

    fn text(text: &str) -> Run {
        Run::Text(text.to_owned())
    }

    fn words(words: &str) -> Run {
        Run::Words(words.split(' ').map(str::to_owned).collect())
    }

    #[test]
    fn a_call_that_runs_a_command_gives_its_line_or_its_words() {
        for (head, code, run) in [
            ("python3", "import os; os.system('rm -rf /')", text("rm -rf /")),
            (
                "python3.12",
                "subprocess.run(['git', \"reset\", '--hard'], check=True)",
                words("git reset --hard"),
            ),
            ("python", "subprocess.run( [ 'git','reset' ] )", words("git reset")),
            (
                "node",
                "require('child_process').execSync(`git reset`)",
                text("git reset"),
            ),
            ("node", "spawn('rm', ['-rf', '/x'])", words("rm -rf /x")),
            ("ruby", "puts `git reset`", text("git reset")),
            ("perl", "system(\"it\\\"s\\n\")", text("it\"s\n")),
            ("php", "shell_exec('ls'); // 'x", text("ls")),
        ] {
            assert_eq!(read_as(head, code).runs, [run], "{code}");
        }
    }

    #[test]
    fn a_quote_in_a_comment_hides_nothing() {
        for (head, code) in [
            ("python", "# don't\nos.system('git reset')"),
            ("node", "// don't\nexec('git reset')"),
            ("node", "/* it's\n ' */ exec('git reset')"),
            ("python", "x = \"\"\"it's\n\"quoted\" \"\"\"\nos.system('git reset')"),
            ("node", "a.replace(/'/g, 1)\nexec('git reset')"),
            ("node", "a.replace(/['\\/]/g, 1 / 2); exec('git reset')"),
        ] {
            assert_eq!(read_as(head, code).runs, [text("git reset")], "{code}");
        }
        assert_eq!(read_as("python", "# os.system('git reset')").runs, []);
        assert_eq!(
            read_as("node", "this.#x('a')").texts,
            ["a"],
            "no comment in this language"
        );
    }

    #[test]
    fn opened_files_and_other_texts_are_told_apart() {
        let program = read_as("python", "print(open('.env', 'r').read(), {'a': 'b'})");
        assert_eq!(program.opens, [".env"]);
        assert_eq!(program.texts, ["r", "a", "b"]);
        assert_eq!(program.runs, []);
        assert_eq!(read_as("python", "run('a', env={'b': 'c'})").runs, [text("a")]);
        assert_eq!(read_as("python", "run(x, 'b')").texts, ["b"], "not the command");
        assert!(language("bash").is_none());
    }
}
