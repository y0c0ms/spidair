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
/// The ones that many programs have a function or a method of their own for. With one of [`SHELL_SIGNS`] in the program they are
/// what they are taken for.
const COMMON_NAMES: [&str; 3] = ["run", "call", "exec"];
const SHELL_SIGNS: [&str; 3] = ["shell=True", "shell: true", "child_process"];
/// The last name of a call that deletes the folder its first argument names. The ones of Node do it when they are told so.
const REMOVERS: [&str; 3] = ["rmtree", "rmSync", "rm_rf"];
/// The last name of a call that opens the file its first argument names.
const OPENERS: [&str; 6] = ["open", "readFileSync", "readFile", "Path", "file_get_contents", "read"];

/// How an interpreter writes comments and strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "independent facts of a language")]
pub(super) struct Language {
    /// `#` starts a comment.
    hash: bool,
    /// `//` and `/*` start one.
    slashes: bool,
    /// `/.../` is a regular expression, where a value is expected.
    regexes: bool,
    /// A string in backticks is run by a shell.
    backticks_run: bool,
}

/// Words that a regular expression can follow: `split /'/, $x`, `return /'/`.
const BEFORE_REGEX: [&str; 10] = [
    "split", "grep", "if", "unless", "and", "or", "not", "when", "return", "case",
];

/// The language of the interpreter `head`; `None`: it is none.
pub(super) fn language(head: &str) -> Option<Language> {
    let name = head.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let (hash, slashes, regexes, backticks_run) = match name {
        "python" | "py" => (true, false, false, false),
        "node" | "nodejs" | "deno" => (false, true, true, false),
        "perl" | "ruby" => (true, false, true, true),
        "php" => (true, true, false, true),
        _ => return None,
    };
    Some(Language {
        hash,
        slashes,
        regexes,
        backticks_run,
    })
}

/// A command that a program runs.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Run {
    /// A command line for a shell.
    Text(String),
    /// A text that may be one: what `run` and `exec` get is as often no command (`run("a check (slow)", f)`, `/x/.exec("(a")`), and
    /// a backtick may stand in a regular expression.
    Perhaps(String),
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
    // Over the text itself, so that it ends whatever a step does.
    for (at, c) in code.char_indices() {
        if at >= scan.at {
            scan.at = at;
            scan.step(c);
        }
    }
    while let Some(open) = scan.open.pop() {
        scan.close(open);
    }
    scan.out
}

struct Scan<'a> {
    code: &'a str,
    /// The cursor. A step that takes more than its character moves it on to where the reading goes on.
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
            '/' if self.language.regexes && self.starts_regex() => {
                self.at += literal(&rest[1..], "/", false).map_or(0, |(_, len)| len + 2);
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
            }
            ')' | ']' | '}' => {
                if let Some(open) = self.open.pop() {
                    self.close(open);
                }
            }
            ',' => {
                if let Some(open) = self.open.last_mut() {
                    open.commas += 1;
                }
            }
            _ => {}
        }
    }

    /// Whether the `/` at the cursor starts a regular expression: a division has a value in front of it.
    fn starts_regex(&self) -> bool {
        let before = self.code[..self.at].trim_end();
        let last = before.chars().next_back();
        last.is_none_or(|c| "(,=:[!&|?{};+~".contains(c)) || BEFORE_REGEX.contains(&callee(before).as_str())
    }

    /// A string literal at the cursor. A quote with no end on its line is none: an apostrophe in a regular expression, say.
    fn string(&mut self, quote: char) {
        let rest = &self.code[self.at..];
        let triple: String = std::iter::repeat_n(quote, 3).collect();
        let long = quote != '`' && rest.starts_with(&triple);
        let mark = if long { triple.as_str() } else { &rest[..1] };
        let Some((mut text, len)) = literal(&rest[mark.len()..], mark, long || quote == '`') else {
            return;
        };
        if self.language.hash && self.code[..self.at].ends_with(['f', 'F']) {
            text = without_fields(&text);
        }
        self.at += 2 * mark.len() + len;
        if quote == '`' && self.language.backticks_run {
            self.out.runs.push(Run::Perhaps(text));
        } else {
            self.found(text);
        }
    }

    fn found(&mut self, text: String) {
        let runs = |open: &Open| open.callee.as_deref().is_some_and(|name| RUNNERS.contains(&name));
        // A path that is made of parts is not known here.
        let known = !text.contains('$');
        let deletes = |open: &Open| {
            let named = open.callee.as_deref().is_some_and(|name| REMOVERS.contains(&name));
            known && named && open.commas == 0
        };
        let is_removal = match &self.open[..] {
            [.., call] if deletes(call) => self.removes_folders(),
            // `rmtree(os.path.expanduser('~/x'))`.
            [.., call, within] => deletes(call) && within.callee.as_deref() == Some("expanduser"),
            _ => false,
        };
        if is_removal {
            self.out
                .runs
                .push(Run::Words(["rm", "-rf", &text].map(str::to_owned).to_vec()));
            return;
        }
        match &mut self.open[..] {
            [.., call] if runs(call) && call.commas == 0 && call.first.is_none() => call.first = Some(text),
            [.., call, within] if runs(call) && within.list => call.items.push(text),
            [.., call] if call.commas == 0 && call.callee.as_deref().is_some_and(|name| OPENERS.contains(&name)) => {
                self.out.opens.push(text);
            }
            _ => self.out.texts.push(text),
        }
    }

    /// Whether the calls of [`REMOVERS`] in this program delete folders: `rmSync` deletes one file without its option.
    fn removes_folders(&self) -> bool {
        !self.language.slashes || self.code.contains("recursive")
    }

    /// A bracket closes: a call that runs something has its words now.
    fn close(&mut self, open: Open) {
        let common = open.callee.is_some_and(|name| COMMON_NAMES.contains(&name.as_str()));
        let sure = !common || SHELL_SIGNS.iter().any(|sign| self.code.contains(sign));
        let run = match (open.first, open.items) {
            (None, items) if items.is_empty() => return,
            (Some(text), items) if items.is_empty() && !sure => Run::Perhaps(text),
            (Some(text), items) if items.is_empty() => Run::Text(text),
            (first, items) => Run::Words(first.into_iter().chain(items).collect()),
        };
        self.out.runs.push(run);
    }
}

/// The text of `f"..."` with its fields (`{x.replace('a', 'b')}`) as values that are known only at run time.
fn without_fields(text: &str) -> String {
    let (mut out, mut depth) = (String::new(), 0_usize);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' if depth == 0 && chars.next_if_eq(&c).is_some() => out.push(c),
            '{' => {
                if depth == 0 {
                    out.push_str(super::split::DYNAMIC);
                }
                depth += 1;
            }
            '}' => depth = depth.saturating_sub(1),
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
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
            ("ruby", "puts `git reset`", Run::Perhaps("git reset".to_owned())),
            ("python", "run('git reset')", Run::Perhaps("git reset".to_owned())),
            ("python", "run('git reset', shell=True)", text("git reset")),
            (
                "node",
                "import cp from 'child_process'; cp.exec('git reset')",
                text("git reset"),
            ),
            (
                "python",
                "os.system(f'git mv {a} {b.replace(\"x\", \"{y}\")} {{}}')",
                text("git mv $__sub__ $__sub__ {}"),
            ),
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
            ("node", "// don't\nexecSync('git reset')"),
            ("node", "/* it's\n ' */ execSync('git reset')"),
            ("python", "x = \"\"\"it's\n\"quoted\" \"\"\"\nos.system('git reset')"),
            ("node", "a.replace(/'/g, 1)\nexecSync('git reset')"),
            ("node", "a.replace(/['\\/]/g, 1 / 2); execSync('git reset')"),
            ("node", "a.split(/abcdefghijklmnop/);execSync('git reset')"),
            ("node", "x = a / 2; execSync('git reset'); y = b / 3"),
            ("python", "def f(a, /): return os.system('git reset') # a/b"),
            ("perl", "split(/'/, $x); system('git reset')"),
            ("perl", "@a = split /'/, $x; system('git reset')"),
            ("perl", "$x =~ /'/ and system('git reset')"),
            ("ruby", "x.split(/'/); system('git reset')"),
            ("perl", "print <<T;\nit's\nT\nsystem('git reset');"),
        ] {
            assert_eq!(read_as(head, code).runs, [text("git reset")], "{code}");
        }
        for (head, code) in [
            ("python", "# os.system('git reset')"),
            ("node", "// say 'x' and execSync('git reset')"),
            ("php", "// say 'x' and execSync('git reset')"),
        ] {
            assert_eq!(read_as(head, code), Program::default(), "{code}");
        }
        assert_eq!(
            read_as("node", "this.#x('a')").texts,
            ["a"],
            "no comment in this language"
        );
    }

    /// The whole program, so that nothing is found twice or in the wrong place.
    #[test]
    fn a_long_string_and_a_short_one_end_where_they_end() {
        let runs = |line: &str| Program {
            runs: vec![text(line)],
            ..Program::default()
        };
        for (head, code, line) in [
            (
                "python",
                "os.system(\"\"\"git reset\n--hard\"\"\")",
                "git reset\n--hard",
            ),
            ("python", "os.system('''git 'x' reset''')", "git 'x' reset"),
            ("node", "execSync(`git\nreset`)", "git\nreset"),
        ] {
            assert_eq!(read_as(head, code), runs(line), "{code}");
        }
        let ruby = Program {
            runs: vec![Run::Perhaps("git\nreset".to_owned())],
            ..Program::default()
        };
        assert_eq!(read_as("ruby", "`git\nreset`"), ruby);
        let quoted = read_as("ruby", "puts 'git reset'");
        assert_eq!(quoted.texts, ["git reset"], "only backticks run");
        assert_eq!(quoted.runs, []);
    }

    #[test]
    fn opened_files_and_other_texts_are_told_apart() {
        let program = read_as("python", "print(open('.env', 'r').read(), {'a': 'b'})");
        assert_eq!(program.opens, [".env"]);
        assert_eq!(program.texts, ["r", "a", "b"]);
        assert_eq!(program.runs, []);
        assert_eq!(read_as("python", "system('a', env={'b': 'c'})").runs, [text("a")]);
        assert_eq!(read_as("python", "run(x, 'b')").texts, ["b"], "not the command");
        let closed = read_as("python", "run(x); names = ['git', 'reset']");
        assert_eq!(closed.runs, [], "the call is over");
        assert_eq!(closed.texts, ["git", "reset"]);
        assert_eq!(read_as("python", "print('a{b}')").texts, ["a{b}"], "no f-string");
        assert_eq!(read_as("python", "print(f'a{b}')").texts, ["a$__sub__"]);
        assert!(language("bash").is_none());
    }
}
