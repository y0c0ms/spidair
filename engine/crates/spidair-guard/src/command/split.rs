//! Splits a shell command line into pipelines of simple commands.
//!
//! Quotes, escapes and comments are honoured; `;`, newlines, `&&`, `||`, `&`, `(` and `)` end a pipeline, `|`
//! ends a stage. Command substitutions (`$(...)`, backticks, `<(...)`) are cut out as bodies of their own and
//! replaced by [`DYNAMIC`], so a word built from one reads as dynamic. Heredoc bodies are cut out too; the substitutions
//! of a body whose delimiter is not quoted are kept, because the shell runs them. Arithmetic (`$((1<<2))`) holds no
//! command and no heredoc, only substitutions. Each stage is split into words with `shlex`; a redirection is recognised
//! before that, while the quotes are known, and its target is taken out of the words (an input's target stays in).
//! On Windows (bash from Git for Windows) a `\` outside quotes is a path separator, not an escape: the words keep it,
//! except before white space or a shell character (`\;`, `\ `), which it still escapes.

/// What a command substitution leaves in its stage: a word whose value is only known at run time.
pub(super) const DYNAMIC: &str = "$__sub__";
/// Starts the word that stands for a redirection operator between the scanner and the word splitter. A private-use
/// character: a command that holds one is not parsed.
const OPERATOR: char = '\u{E000}';
/// Starts a heredoc body that was found inside a substitution. The substitution is a command line of its own, read later, so
/// the body goes with it: right behind its marker, each character moved by [`HIDDEN`] so that no scan sees a quote or a
/// parenthesis in it. The next character says whether the delimiter was quoted.
const CARRIED: char = '\u{E001}';
/// How far a carried character is moved: into the private-use planes.
const HIDDEN: u32 = 0xF_0000;
/// Substitutions inside substitutions followed at most; a deeper text is not parsed.
const MAX_NESTED: usize = 64;

/// Whether the `#` at `i` starts a comment: it starts a word, after white space or an operator (`ls;# it's done`).
fn starts_comment(s: &[char], i: usize) -> bool {
    let before = i.checked_sub(1).map(|k| s[k]);
    before.is_none_or(|c| c.is_whitespace() || ";|&()".contains(c))
}

/// One simple command of a pipeline.
#[derive(Debug, Default)]
pub(super) struct Stage {
    /// Dequoted words; output redirections removed, the target of `<` kept as a word.
    pub(super) words: Vec<String>,
    /// Targets of `<` redirections, as words too: they are paths a command reads, never text.
    pub(super) inputs: Vec<String>,
    /// Targets of `>` redirections.
    pub(super) outputs: Vec<String>,
    /// Texts of `<<<` here-strings: what the command reads from stdin.
    pub(super) strings: Vec<String>,
    /// stdout goes to a file instead of the tool output.
    pub(super) hidden: bool,
    /// Bodies of the command substitutions in this stage.
    pub(super) subs: Vec<String>,
}

/// Where a pipeline stands: what a `cd` before it means for it.
#[derive(Debug, Default, Clone)]
pub(super) struct Place {
    /// The parentheses it is in, outermost first, each with a number of its own: a `cd` inside one ends with it.
    pub(super) groups: Vec<usize>,
    /// It runs only when the pipeline before it succeeded (`&&`).
    pub(super) after_success: bool,
    /// It runs only when the pipeline before it failed (`||`).
    pub(super) after_failure: bool,
}

/// A parsed command line: pipelines of stages, and the heredoc bodies.
#[derive(Debug, Default)]
pub(super) struct Line {
    pub(super) pipelines: Vec<Vec<Stage>>,
    /// One place per pipeline.
    pub(super) places: Vec<Place>,
    pub(super) heredocs: Vec<String>,
    /// The substitutions in the heredoc bodies whose delimiter is not quoted: the shell runs them, whoever reads the body.
    pub(super) heredoc_subs: Vec<String>,
}

/// Parses a command line, on the platform this build runs on. `None` when the quoting is unbalanced (bash would reject
/// it too), or when a heredoc never ends (everything after it would be unchecked).
pub(super) fn parse(src: &str) -> Option<Line> {
    parse_for(src, cfg!(windows))
}

/// [`parse`] for the given platform: `windows` makes a `\` outside quotes a path separator (see the module docs).
pub(super) fn parse_for(src: &str, windows: bool) -> Option<Line> {
    if src.contains(OPERATOR) {
        return None;
    }
    let (s, bodies) = strip_heredocs(src)?;
    let mut sc = Scanner {
        windows,
        ..Scanner::default()
    };
    for (body, quoted) in bodies {
        if !quoted {
            let chars: Vec<char> = body.chars().collect();
            sc.line.heredoc_subs.extend(substitutions(&chars));
        }
        sc.line.heredocs.push(body);
    }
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
    /// The place of the pipeline being read.
    place: Place,
    /// How many parentheses were opened: the number of the next one.
    opened: usize,
    line: Line,
}

impl Scanner {
    /// Consumes the character(s) at `i`; returns the next index.
    fn step(&mut self, s: &[char], i: usize) -> Option<usize> {
        let (c, next) = (s[i], s.get(i + 1).copied());
        let single = self.quote == Some('\'');
        if !single && c == '\\' {
            if self.windows && self.quote.is_none() && !escapes_shell_char(next) {
                // `\\` is one backslash to shlex, so the separator stays in the word.
                self.cur.push_str("\\\\");
                return Some(i + 1);
            }
            self.cur.extend([Some(c), next].into_iter().flatten());
            return Some(i + 2);
        }
        if starts_substitution(c, next, self.quote) {
            let (body, end) = substitution(s, i)?;
            self.stage.subs.extend(commands_of(body));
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
        let (c, next) = (s[i], s.get(i + 1).copied());
        match c {
            '$' if next == Some('\'') => {
                let (text, end) = ansi_string(s, i + 2)?;
                // Handed to shlex as a plain single-quoted string.
                self.cur.push('\'');
                self.cur.push_str(&text.replace('\'', "'\\''"));
                self.cur.push('\'');
                return Some(end);
            }
            '\'' | '"' => self.quote = Some(c),
            '#' if starts_comment(s, i) => {
                return Some(s[i..].iter().position(|&x| x == '\n').map_or(s.len(), |k| i + k));
            }
            '(' => {
                if let Some(end) = arithmetic_end(s, i) {
                    let subs = substitutions(&s[i..end]);
                    self.stage.subs.extend(subs);
                    return self.cut(true).map(|()| end);
                }
                self.cut(true)?;
                self.opened += 1;
                self.place.groups.push(self.opened);
                return Some(i + 1);
            }
            ')' => {
                self.cut(true)?;
                self.place.groups.pop();
                return Some(i + 1);
            }
            ';' | '\n' => return self.cut(true).map(|()| i + 1),
            '&' if next == Some('&') => {
                self.cut(true)?;
                self.place.after_success = true;
                return Some(i + 2);
            }
            '|' if next == Some('|') => {
                self.cut(true)?;
                self.place.after_failure = true;
                return Some(i + 2);
            }
            '|' => return self.cut(false).map(|()| i + 1 + usize::from(next == Some('&'))),
            '&' if next != Some('>') => return self.cut(true).map(|()| i + 1),
            // The `&` of `&>f`: a word of its own, as a descriptor is (see `redirection`).
            '&' => self.cur.push(' '),
            '<' | '>' => return Some(self.redirection(s, i)),
            _ => {}
        }
        self.cur.push(c);
        Some(i + 1)
    }

    /// A redirection operator outside quotes: a word of its own (see [`OPERATOR`]), with the descriptor in front of it.
    fn redirection(&mut self, s: &[char], i: usize) -> usize {
        let ops: &[&str] = if s[i] == '<' {
            &["<<<", "<&", "<>", "<"]
        } else {
            &[">>", ">&", ">|", ">"]
        };
        let is = |op: &&&str| op.chars().enumerate().all(|(k, c)| s.get(i + k) == Some(&c));
        let op = ops.iter().find(is).copied().unwrap_or("<");
        // `2>f` and `&>f`: the digits (or the `&`) are the operator's only when they are a word of their own.
        let word = self.cur.rfind(char::is_whitespace).map_or(0, |at| at + 1);
        let fd = &self.cur[word..];
        let fd = if fd.chars().all(|c| c.is_ascii_digit() || c == '&') {
            self.cur.split_off(word)
        } else {
            String::new()
        };
        self.cur.extend([' ', OPERATOR]);
        self.cur.push_str(&fd);
        self.cur.push_str(op);
        self.cur.push(' ');
        i + op.len()
    }

    /// Ends the current stage, and the pipeline too when `pipeline`.
    fn cut(&mut self, pipeline: bool) -> Option<()> {
        let mut stage = std::mem::take(&mut self.stage);
        redirections(shlex::split(&std::mem::take(&mut self.cur))?, &mut stage);
        if !stage.words.is_empty() || !stage.subs.is_empty() || !stage.outputs.is_empty() {
            self.pipe.push(stage);
        }
        if pipeline && !self.pipe.is_empty() {
            self.line.pipelines.push(std::mem::take(&mut self.pipe));
            self.line.places.push(self.place.clone());
            (self.place.after_success, self.place.after_failure) = (false, false);
        }
        Some(())
    }
}

/// The character after a `\` outside quotes that the `\` still escapes on Windows: white space and the characters a
/// shell reads as syntax (`\;` in `find -exec`, `\ ` in a word). Any other `\` is a path separator.
fn escapes_shell_char(next: Option<char>) -> bool {
    next.is_none_or(|c| c.is_whitespace() || ";|&<>()'\"$`".contains(c))
}

/// `$(`, a backtick, or `<(` / `>(` outside a single-quoted string: a command substitution.
fn starts_substitution(c: char, next: Option<char>, quote: Option<char>) -> bool {
    let process = quote.is_none() && matches!(c, '<' | '>');
    quote != Some('\'') && (c == '`' || (next == Some('(') && (c == '$' || process)))
}

/// The body of the substitution starting at `i` and the index after it. Quotes start fresh in it, and a substitution
/// inside it is passed over whole.
fn substitution(s: &[char], i: usize) -> Option<(String, usize)> {
    substitution_in(s, i, MAX_NESTED)
}

/// [`substitution`], with at most `left` more inside it.
fn substitution_in(s: &[char], i: usize, left: usize) -> Option<(String, usize)> {
    if s[i] == '`' {
        let mut body = String::new();
        let mut k = i + 1;
        while let Some(&c) = s.get(k) {
            match c {
                '`' => return Some((body, k + 1)),
                // Between backticks a `\` escapes only these.
                '\\' if matches!(s.get(k + 1), Some('`' | '\\' | '$')) => {
                    k += 1;
                    body.push(s[k]);
                }
                c => body.push(c),
            }
            k += 1;
        }
        return None;
    }
    let end = closing(s, i + 2, left)?;
    Some((s[i + 2..end].iter().collect(), end + 1))
}

/// The index of the `)` that closes the parenthesis `from` is in, past quotes, comments and at most `left` substitutions
/// inside each other.
fn closing(s: &[char], from: usize, left: usize) -> Option<usize> {
    let left = left.checked_sub(1)?;
    let (mut depth, mut quote, mut k) = (0usize, None, from);
    while let Some(&c) = s.get(k) {
        let next = s.get(k + 1).copied();
        if quote != Some('\'') && c == '\\' {
            k += 2;
            continue;
        }
        if starts_substitution(c, next, quote) {
            k = substitution_in(s, k, left)?.1;
            continue;
        }
        match (quote, c) {
            (Some(q), _) => quote = Some(q).filter(|&q| q != c),
            (None, '$') if next == Some('\'') => {
                k = ansi_string(s, k + 2)?.1;
                continue;
            }
            (None, '\'' | '"') => quote = Some(c),
            (None, '#') if starts_comment(s, k) => {
                k += s[k..].iter().position(|&x| x == '\n')?;
                continue;
            }
            (None, '(') => depth += 1,
            (None, ')') if depth == 0 => return Some(k),
            (None, ')') => depth -= 1,
            _ => {}
        }
        k += 1;
    }
    None
}

/// The index after the arithmetic `((...))` whose first `(` is at `i`. `None` for a subshell in a subshell, whose inner
/// parenthesis does not close right before the outer one.
fn arithmetic_end(s: &[char], i: usize) -> Option<usize> {
    // Of a run of parentheses only the first can start it: the rest are inside it.
    let run = i.checked_sub(1).map(|k| s[k]) == Some('(');
    if run || s.get(i + 1) != Some(&'(') {
        return None;
    }
    let inner = closing(s, i + 2, MAX_NESTED)?;
    (s.get(inner + 1) == Some(&')')).then_some(inner + 2)
}

/// The command lines the body of a substitution holds: itself, or for arithmetic only the substitutions in it.
fn commands_of(body: String) -> Vec<String> {
    // The parentheses of `$(( ))` that the caller took off.
    let whole: Vec<char> = format!("({body})").chars().collect();
    if arithmetic_end(&whole, 0) == Some(whole.len()) {
        substitutions(&whole)
    } else {
        vec![body]
    }
}

/// The substitutions of a text in which only they and `\` are special: arithmetic, or a heredoc body. One that never
/// closes is left out.
fn substitutions(s: &[char]) -> Vec<String> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < s.len() {
        // Read as inside double quotes: `<(` is text there.
        if s[i] != '\\'
            && starts_substitution(s[i], s.get(i + 1).copied(), Some('"'))
            && let Some((body, end)) = substitution(s, i)
        {
            out.extend(commands_of(body));
            i = end;
            continue;
        }
        i += 1 + usize::from(s[i] == '\\');
    }
    out
}

/// The text of an ANSI-C string (`$'...'`) whose first character is at `i`, and the index after its closing quote.
fn ansi_string(s: &[char], mut i: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    loop {
        let c = *s.get(i)?;
        i += 1;
        if c == '\'' {
            return Some((out, i));
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        let escape = *s.get(i)?;
        i += 1;
        // The digits of a numeric escape: how many at most, and their base.
        let (most, base) = match escape {
            'x' => (2, 16),
            'u' => (4, 16),
            'U' => (8, 16),
            '0'..='7' => (3, 8),
            _ => (0, 0),
        };
        if most > 0 {
            let from = if base == 8 { i - 1 } else { i };
            let digits: String = s[from..].iter().take(most).take_while(|c| c.is_digit(base)).collect();
            i = from + digits.len();
            out.extend(u32::from_str_radix(&digits, base).ok().and_then(char::from_u32));
            continue;
        }
        match escape {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '\\' | '\'' | '"' | '?' => out.push(escape),
            other => out.extend(['\\', other]),
        }
    }
}

/// Moves the redirections out of the words (see [`OPERATOR`]): `>f`, `2>>f`, `&>f`, `> f`, `<f`, `<<< text`. `>&2`,
/// `2>&1` are dropped. A heredoc's marker is gone by then (see [`strip_heredocs`]).
fn redirections(pieces: Vec<String>, st: &mut Stage) {
    let mut it = pieces.into_iter();
    while let Some(w) = it.next() {
        let Some(operator) = w.strip_prefix(OPERATOR) else {
            st.words.push(w);
            continue;
        };
        let (fd, op) = operator.split_at(operator.find(['<', '>']).unwrap_or(0));
        let target = it.next().unwrap_or_default();
        let fd_dup = op.ends_with('&') && target.chars().all(|c| c.is_ascii_digit() || c == '-');
        match op {
            _ if fd_dup => {}
            "<" | "<>" | "<&" => {
                st.inputs.push(target.clone());
                st.words.push(target);
            }
            "<<<" => st.strings.push(target),
            _ => {
                st.hidden |= matches!(fd, "" | "1" | "&");
                st.outputs.push(target);
            }
        }
    }
}

/// A heredoc found on a line: its delimiter, whether `<<-` strips leading tabs, and whether the delimiter is quoted (the
/// shell then expands nothing in the body).
struct Heredoc {
    delimiter: String,
    tabs: bool,
    quoted: bool,
    /// It is inside a substitution.
    nested: bool,
}

/// One level of quoting: the text itself, or a substitution or a group in it, where the quotes start fresh.
#[derive(Default)]
struct Level {
    quote: Option<char>,
    /// The character that ends a substitution; `None` for the text itself and for a plain group.
    closes: Option<char>,
}

/// Heredoc bodies, each with whether its delimiter was quoted.
type Bodies = Vec<(String, bool)>;

/// Cuts heredoc bodies out of the text: the markers, the body lines and the delimiters go, the rest of the lines stays. The quoting is followed
/// over the whole text, into substitutions and out of them, so a `<<` in a quoted string, a comment or arithmetic starts no
/// heredoc, and one after a substitution of many lines does. `None` when a body never ends: bash takes the rest of the
/// script for it, and no rule would read that rest.
fn strip_heredocs(src: &str) -> Option<(Vec<char>, Bodies)> {
    let s: Vec<char> = src.chars().collect();
    let (mut out, mut bodies) = (Vec::with_capacity(s.len()), Vec::new());
    let mut scan = MarkerScan {
        s: &s,
        levels: vec![Level::default()],
        open: Vec::new(),
    };
    let mut i = 0;
    while i < s.len() {
        if s[i] == CARRIED && scan.levels.len() == 1 {
            let (body, after) = uncarried(&s, i);
            bodies.push(body);
            i = after;
            continue;
        }
        if s[i] != '\n' || scan.open.is_empty() {
            let found = scan.open.len();
            let end = scan.step(i).min(s.len());
            // The marker goes: its body is kept apart, and nothing else reads it.
            if scan.open.len() == found {
                out.extend(&s[i..end]);
            }
            i = end;
            continue;
        }
        out.push('\n');
        i += 1;
        for heredoc in scan.open.drain(..) {
            let (body, after) = heredoc_body(&s, i, &heredoc)?;
            i = after;
            if heredoc.nested {
                out.extend(carried(&body, heredoc.quoted));
            } else {
                bodies.push((body, heredoc.quoted));
            }
        }
    }
    // A marker on the last line: no body at all.
    scan.open.is_empty().then_some((out, bodies))
}

/// A heredoc body as [`CARRIED`] text.
fn carried(body: &str, quoted: bool) -> impl Iterator<Item = char> {
    let hide = |c: char| char::from_u32(u32::from(c) + HIDDEN).unwrap_or(char::from_u32(HIDDEN).unwrap_or(c));
    let body: Vec<char> = body.chars().map(hide).collect();
    [CARRIED, if quoted { 'q' } else { 'p' }]
        .into_iter()
        .chain(body)
        .chain(['\n'])
}

/// The body that [`carried`] wrote at `i`, and the index after it.
fn uncarried(s: &[char], i: usize) -> ((String, bool), usize) {
    let hidden = s[i + 1..].iter().skip(1).take_while(|c| u32::from(**c) >= HIDDEN);
    let body: String = hidden.filter_map(|c| char::from_u32(u32::from(*c) - HIDDEN)).collect();
    let after = (i + 2 + body.chars().count()).min(s.len());
    ((body, s.get(i + 1) == Some(&'q')), after)
}

/// The scan behind [`strip_heredocs`].
struct MarkerScan<'a> {
    s: &'a [char],
    levels: Vec<Level>,
    /// The heredocs whose bodies start at the next line.
    open: Vec<Heredoc>,
}

impl MarkerScan<'_> {
    fn level(&self) -> (Option<char>, Option<char>) {
        self.levels
            .last()
            .map_or((None, None), |level| (level.quote, level.closes))
    }

    fn set_quote(&mut self, quote: Option<char>) {
        if let Some(level) = self.levels.last_mut() {
            level.quote = quote;
        }
    }

    fn enter(&mut self, closes: char) {
        self.levels.push(Level {
            quote: None,
            closes: Some(closes),
        });
    }

    /// Consumes the character(s) at `i`; returns the next index.
    fn step(&mut self, i: usize) -> usize {
        let (c, next) = (self.s[i], self.s.get(i + 1).copied());
        let (quote, closes) = self.level();
        if quote != Some('\'') && c == '\\' {
            return i + 2;
        }
        if quote.is_none() && closes == Some(c) {
            self.levels.pop();
            return i + 1;
        }
        if starts_substitution(c, next, quote) {
            return self.substitution(i);
        }
        match quote {
            Some(q) if q == c => self.set_quote(None),
            Some(_) => {}
            None => return self.plain(i, c, next),
        }
        i + 1
    }

    /// Goes into the substitution at `i`, or past it when it is arithmetic.
    fn substitution(&mut self, i: usize) -> usize {
        let c = self.s[i];
        if c == '`' {
            self.enter('`');
            return i + 1;
        }
        let arithmetic = (c == '$').then(|| arithmetic_end(self.s, i + 1)).flatten();
        arithmetic.unwrap_or_else(|| {
            self.enter(')');
            i + 2
        })
    }

    /// A character outside quotes.
    fn plain(&mut self, i: usize, c: char, next: Option<char>) -> usize {
        let s = self.s;
        match c {
            '$' if next == Some('\'') => return ansi_string(s, i + 2).map_or(s.len(), |(_, after)| after),
            '\'' | '"' => self.set_quote(Some(c)),
            '#' if starts_comment(s, i) => {
                return s[i..].iter().position(|&x| x == '\n').map_or(s.len(), |k| i + k);
            }
            '(' => {
                if let Some(after) = arithmetic_end(s, i) {
                    return after;
                }
                // Only inside a substitution does its `)` matter: the next one is not the substitution's.
                if self.levels.len() > 1 {
                    self.enter(')');
                }
            }
            '<' if next == Some('<') => {
                let (heredoc, after) = heredoc_marker(s, i);
                let nested = self.levels.len() > 1;
                self.open.extend(heredoc.map(|heredoc| Heredoc { nested, ..heredoc }));
                return after;
            }
            _ => {}
        }
        i + 1
    }
}

/// The heredoc of the `<<` at `i` and the index after its delimiter. `None` without one: a here-string (`<<<`), whose word is
/// data, or an error of the text.
fn heredoc_marker(s: &[char], i: usize) -> (Option<Heredoc>, usize) {
    let mut j = i + 2;
    let tabs = s.get(j) == Some(&'-');
    j += usize::from(tabs);
    while matches!(s.get(j), Some(' ' | '\t')) {
        j += 1;
    }
    let start = j;
    while s.get(j).is_some_and(|d| !d.is_whitespace() && !";|&<>()".contains(*d)) {
        j += 1;
    }
    let written = &s[start..j];
    let is_quote = |d: &char| matches!(d, '\'' | '"' | '\\');
    let heredoc = Heredoc {
        delimiter: written.iter().filter(|d| !is_quote(d)).collect(),
        tabs,
        quoted: written.iter().any(is_quote),
        nested: false,
    };
    ((!written.is_empty()).then_some(heredoc), j)
}

/// The body of `heredoc` from the line at `from` on, and the index after its delimiter line. `None` when it never ends.
fn heredoc_body(s: &[char], from: usize, heredoc: &Heredoc) -> Option<(String, usize)> {
    let mut at = from;
    while at < s.len() {
        let end = s[at..].iter().position(|&c| c == '\n').map_or(s.len(), |k| at + k);
        let line: String = s[at..end].iter().collect();
        let text = if heredoc.tabs {
            line.trim_start_matches('\t')
        } else {
            &line
        };
        let next = (end + 1).min(s.len());
        if text.trim_end() == heredoc.delimiter {
            return Some((s[from..at].iter().collect(), next));
        }
        at = next;
    }
    None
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
