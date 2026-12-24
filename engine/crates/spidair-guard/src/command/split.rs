//! Splits a shell command line into pipelines of simple commands.
//!
//! Quotes, escapes and comments are honoured; `;`, newlines, `&&`, `||`, `&`, `(` and `)` end a pipeline, `|`
//! ends a stage. Command substitutions (`$(...)`, backticks, `<(...)`) are cut out as bodies of their own and
//! replaced by [`DYNAMIC`], so a word built from one reads as dynamic. Heredoc bodies are cut out too. Each stage
//! is split into words with `shlex`; output redirections are taken out of the words, input targets stay in.
//! On Windows (bash from Git for Windows) a `\` outside quotes is a path separator, not an escape: the words keep it,
//! except before white space or a shell character (`\;`, `\ `), which it still escapes.

/// What a command substitution leaves in its stage: a word whose value is only known at run time.
const DYNAMIC: &str = "$__sub__";

/// One simple command of a pipeline.
#[derive(Debug, Default)]
pub(super) struct Stage {
    /// Dequoted words; output redirections removed, the target of `<` kept as a word.
    pub(super) words: Vec<String>,
    /// Targets of `<` redirections, as words too: they are paths a command reads, never text.
    pub(super) inputs: Vec<String>,
    /// Targets of `>` redirections.
    pub(super) outputs: Vec<String>,
    /// stdout goes to a file instead of the tool output.
    pub(super) hidden: bool,
    /// Bodies of the command substitutions in this stage.
    pub(super) subs: Vec<String>,
}

/// A parsed command line: pipelines of stages, and the heredoc bodies.
#[derive(Debug, Default)]
pub(super) struct Line {
    pub(super) pipelines: Vec<Vec<Stage>>,
    pub(super) heredocs: Vec<String>,
}

/// Parses a command line, on the platform this build runs on. `None` when the quoting is unbalanced (bash would reject
/// it too).
pub(super) fn parse(src: &str) -> Option<Line> {
    parse_for(src, cfg!(windows))
}

/// [`parse`] for the given platform: `windows` makes a `\` outside quotes a path separator (see the module docs).
pub(super) fn parse_for(src: &str, windows: bool) -> Option<Line> {
    let (text, heredocs) = strip_heredocs(src);
    let s: Vec<char> = text.chars().collect();
    let mut sc = Scanner {
        windows,
        ..Scanner::default()
    };
    sc.line.heredocs = heredocs;
    let mut i = 0;
    while i < s.len() {
        i = sc.step(&s, i)?;
    }
    sc.cut(true).filter(|()| sc.quote.is_none())?;
    Some(sc.line)
}

#[derive(Default)]
struct Scanner {
    /// `\` outside quotes is kept, not an escape (Windows).
    windows: bool,
    quote: Option<char>,
    cur: String,
    stage: Stage,
    pipe: Vec<Stage>,
    line: Line,
}

impl Scanner {
    /// Consumes the character(s) at `i`; returns the next index.
    fn step(&mut self, s: &[char], i: usize) -> Option<usize> {
        let (c, next) = (s[i], s.get(i + 1).copied());
        let (single, process) = (self.quote == Some('\''), self.quote.is_none() && matches!(c, '<' | '>'));
        if !single && c == '\\' {
            if self.windows && self.quote.is_none() && !escapes_shell_char(next) {
                // `\\` is one backslash to shlex, so the separator stays in the word.
                self.cur.push_str("\\\\");
                return Some(i + 1);
            }
            self.cur.extend([Some(c), next].into_iter().flatten());
            return Some(i + 2);
        }
        if !single && (c == '`' || (next == Some('(') && (c == '$' || process))) {
            let (body, end) = substitution(s, i)?;
            self.stage.subs.push(body);
            self.cur.push_str(DYNAMIC);
            return Some(end);
        }
        match self.quote {
            Some(q) => self.quote = Some(q).filter(|&q| q != c),
            None => return self.top(s, i),
        }
        self.cur.push(c);
        Some(i + 1)
    }

    /// A character outside quotes.
    fn top(&mut self, s: &[char], i: usize) -> Option<usize> {
        let (c, next, prev) = (s[i], s.get(i + 1).copied(), i.checked_sub(1).map(|k| s[k]));
        let redirect = matches!(prev, Some('<' | '>')) || next == Some('>');
        match c {
            '\'' | '"' => self.quote = Some(c),
            '#' if prev.is_none_or(char::is_whitespace) => {
                return Some(s[i..].iter().position(|&x| x == '\n').map_or(s.len(), |k| i + k));
            }
            ';' | '\n' | '(' | ')' => return self.cut(true).map(|()| i + 1),
            '&' | '|' if next == Some(c) => return self.cut(true).map(|()| i + 2),
            '|' => return self.cut(false).map(|()| i + 1 + usize::from(next == Some('&'))),
            '&' if !redirect => return self.cut(true).map(|()| i + 1),
            _ => {}
        }
        self.cur.push(c);
        Some(i + 1)
    }

    /// Ends the current stage, and the pipeline too when `pipeline`.
    fn cut(&mut self, pipeline: bool) -> Option<()> {
        let mut stage = std::mem::take(&mut self.stage);
        redirections(shlex::split(&std::mem::take(&mut self.cur))?, &mut stage);
        if !stage.words.is_empty() || !stage.subs.is_empty() {
            self.pipe.push(stage);
        }
        if pipeline && !self.pipe.is_empty() {
            self.line.pipelines.push(std::mem::take(&mut self.pipe));
        }
        Some(())
    }
}

/// The character after a `\` outside quotes that the `\` still escapes on Windows: white space and the characters a
/// shell reads as syntax (`\;` in `find -exec`, `\ ` in a word). Any other `\` is a path separator.
fn escapes_shell_char(next: Option<char>) -> bool {
    next.is_none_or(|c| c.is_whitespace() || ";|&<>()'\"$`".contains(c))
}

/// The body of the substitution starting at `i` and the index after it.
fn substitution(s: &[char], i: usize) -> Option<(String, usize)> {
    if s[i] == '`' {
        let end = i + 1 + s[i + 1..].iter().position(|&c| c == '`')?;
        return Some((s[i + 1..end].iter().collect(), end + 1));
    }
    let (mut depth, mut quote, mut k) = (0usize, None, i + 1);
    while let Some(&c) = s.get(k) {
        match (quote, c) {
            (Some(q), _) => quote = Some(q).filter(|&q| q != c),
            (None, '\'' | '"') => quote = Some(c),
            (None, '\\') => k += 1,
            (None, '(') => depth += 1,
            (None, ')') if depth == 1 => return Some((s[i + 2..k].iter().collect(), k + 1)),
            (None, ')') => depth -= 1,
            _ => {}
        }
        k += 1;
    }
    None
}

/// Moves output redirections out of the words: `>f`, `2>>f`, `&>f`, `> f`. `>&2` and `2>&1` are dropped.
fn redirections(pieces: Vec<String>, st: &mut Stage) {
    let mut it = pieces.into_iter();
    while let Some(w) = it.next() {
        let (fd, rest) = w.split_at(w.find(|c: char| !c.is_ascii_digit() && c != '&').unwrap_or(w.len()));
        let Some(op) = rest.chars().next().filter(|c| matches!(c, '<' | '>')) else {
            st.words.push(w);
            continue;
        };
        let body = rest.trim_start_matches(op);
        let dup = body.starts_with('&');
        let body = body.trim_start_matches(['&', '|', '-']);
        let target = if body.is_empty() {
            it.next().unwrap_or_default()
        } else {
            body.to_string()
        };
        let fd_dup = dup && target.chars().all(|c| c.is_ascii_digit() || c == '-');
        if op == '<' && rest.len() - rest.trim_start_matches('<').len() == 1 {
            st.inputs.push(target.clone());
            st.words.push(target);
        } else if op == '>' && !fd_dup {
            st.hidden |= matches!(fd, "" | "1" | "&");
            st.outputs.push(target);
        }
    }
}

/// Cuts heredoc bodies out of the text: the marker line stays, the body lines and the delimiter go. A `<<` inside a
/// quoted string or a `#` comment starts no heredoc: quote state carries across lines, so the lines after it stay
/// commands the guard must check.
fn strip_heredocs(src: &str) -> (String, Vec<String>) {
    let (mut out, mut bodies) = (String::new(), Vec::new());
    let mut lines = src.split_inclusive('\n');
    let mut quote = None;
    while let Some(line) = lines.next() {
        out.push_str(line);
        let (found, state) = markers(line, quote);
        quote = state;
        for (delim, tabs) in found {
            let end = |l: &&str| (if tabs { l.trim_start_matches('\t') } else { l }).trim_end() == delim;
            bodies.push(lines.by_ref().take_while(|l| !end(l)).collect());
        }
    }
    (out, bodies)
}

/// Heredoc delimiters started on this line, with whether `<<-` strips leading tabs, and the quote state at the end of
/// the line (a string may run on). A `<<` in a quoted string, after a backslash or in a `#` comment starts no heredoc.
/// Inside a command substitution the quote state starts fresh (bash expands one inside a double-quoted string), and a
/// substitution that closes on this line is looked into; one that runs on is scanned as fresh text, so a heredoc in it
/// is still found.
fn markers(line: &str, quote: Option<char>) -> (Vec<(String, bool)>, Option<char>) {
    let chars: Vec<char> = line.chars().collect();
    let mut scan = MarkerScan {
        chars: &chars,
        out: Vec::new(),
        quote,
    };
    let mut i = 0;
    while i < scan.chars.len() {
        i = scan.step(i);
    }
    (scan.out, scan.quote)
}

/// The scan behind [`markers`].
struct MarkerScan<'a> {
    chars: &'a [char],
    out: Vec<(String, bool)>,
    quote: Option<char>,
}

impl MarkerScan<'_> {
    /// Consumes the character(s) at `i`; returns the next index.
    fn step(&mut self, i: usize) -> usize {
        let (c, next) = (self.chars[i], self.chars.get(i + 1).copied());
        if self.starts_substitution(c, next) {
            return self.substitution(i);
        }
        if let Some(q) = self.quote {
            return self.quoted(i, c, q);
        }
        match c {
            '\\' => i + 2,
            '\'' | '"' => {
                self.quote = Some(c);
                i + 1
            }
            '#' if i == 0 || self.chars[i - 1].is_whitespace() => self.chars.len(),
            '<' if next == Some('<') => self.heredoc(i),
            _ => i + 1,
        }
    }

    /// One character inside a quoted string.
    fn quoted(&mut self, i: usize, c: char, q: char) -> usize {
        if c == '\\' && q == '"' {
            return i + 2;
        }
        if c == q {
            self.quote = None;
        }
        i + 1
    }

    /// `$(`, a backtick, or `<(` / `>(` outside a single-quoted string: a command substitution.
    fn starts_substitution(&self, c: char, next: Option<char>) -> bool {
        if self.quote == Some('\'') {
            return false;
        }
        let process = self.quote.is_none() && matches!(c, '<' | '>');
        c == '`' || (next == Some('(') && (c == '$' || process))
    }

    /// Looks into a substitution that closes on this line; one that runs on is read as fresh text.
    fn substitution(&mut self, i: usize) -> usize {
        if let Some((body, end)) = substitution(self.chars, i) {
            let (found, _) = markers(&body, None);
            self.out.extend(found);
            end
        } else {
            // Runs past this line: read the rest as its own fresh context.
            self.quote = None;
            i + 1
        }
    }

    /// A `<<` heredoc: its delimiter (quotes removed) and the index after it.
    fn heredoc(&mut self, i: usize) -> usize {
        let mut j = i + 2;
        // A herestring (`<<<`): its word is data, not a delimiter.
        if self.chars.get(j) == Some(&'<') {
            return j + 1;
        }
        let tabs = self.chars.get(j) == Some(&'-');
        if tabs {
            j += 1;
        }
        while matches!(self.chars.get(j), Some(' ' | '\t')) {
            j += 1;
        }
        let start = j;
        while self
            .chars
            .get(j)
            .is_some_and(|d| !d.is_whitespace() && !";|&<>()".contains(*d))
        {
            j += 1;
        }
        let delim: String = self.chars[start..j]
            .iter()
            .filter(|d| !matches!(d, '\'' | '"' | '\\'))
            .collect();
        if !delim.is_empty() {
            self.out.push((delim, tabs));
        }
        j
    }
}

#[cfg(test)]
mod tests {
    use super::parse_for;

    /// The words of the first stage of the first pipeline.
    fn words(src: &str, windows: bool) -> Vec<String> {
        parse_for(src, windows).unwrap().pipelines.remove(0).remove(0).words
    }

    #[test]
    fn a_backslash_before_a_shell_character_is_still_an_escape_on_windows() {
        assert_eq!(
            words(r"find . -exec ls {} \; -exec rm -rf {} \;", true),
            ["find", ".", "-exec", "ls", "{}", ";", "-exec", "rm", "-rf", "{}", ";"]
        );
        assert_eq!(words(r"cat a\ b", true), ["cat", "a b"]);
    }

    #[test]
    fn a_backslash_outside_quotes_is_a_separator_on_windows() {
        assert_eq!(words(r"cat C:\Users\x\.env", true), ["cat", r"C:\Users\x\.env"]);
    }

    #[test]
    fn a_backslash_outside_quotes_escapes_on_unix() {
        assert_eq!(words(r"cat C:\Users\x", false), ["cat", "C:Usersx"]);
    }

    #[test]
    fn a_quoted_windows_path_keeps_its_backslashes_on_windows() {
        assert_eq!(words(r#"cat "C:\Users\x""#, true), ["cat", r"C:\Users\x"]);
    }
}
