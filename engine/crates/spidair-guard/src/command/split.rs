//! A bash command line as the rules read it: the words of each command as text, made from what [`spidair_bash`] reads.
//!
//! A word keeps its variables as they are written (`$HOME/x`), and [`DYNAMIC`] stands for a part whose value is known only at
//! run time. Quotes and escapes are gone.

use std::ops::Range;

use spidair_bash::{Kind, Options, Piece, Redirect, Script, Substitution, SubstitutionKind, Target, Unreadable, Word};

/// What a command substitution leaves in its word: a value only known at run time.
pub(super) const DYNAMIC: &str = "$__sub__";
/// What `<(...)` and `>(...)` leave in their word: the name of a pipe.
pub(super) const PIPED: &str = "$__pipe__";
/// Compound commands whose commands run, as far as a rule may take it.
const RUNNING: [&str; 4] = ["{", "(", "for", "select"];
/// Files that show what is written to them.
const SHOWN: [&str; 5] = ["/dev/stdout", "/dev/stderr", "/dev/tty", "/dev/fd/1", "/dev/fd/2"];

/// One command of a pipeline.
#[derive(Debug, Clone, Default)]
pub(super) struct Stage {
    /// The words; the target of a `<` is one too, any other redirection is not.
    pub(super) words: Vec<String>,
    /// Targets of `<` redirections, and the items of an array: they are paths a command reads, never text.
    pub(super) inputs: Vec<String>,
    /// Targets of `>` redirections.
    pub(super) outputs: Vec<String>,
    /// What the command reads from stdin, as far as the text says it: the texts of `<<<` and the bodies of `<<`.
    pub(super) stdin: Vec<String>,
    /// stdout goes to a file instead of the tool output.
    pub(super) hidden: bool,
    /// The command substitutions in this stage, the ones in its here-documents included.
    pub(super) subs: Vec<Line>,
    /// The words of the arrays it sets: `A=(git reset --hard)` is a command once `"${A[@]}"` runs it.
    pub(super) arrays: Vec<Vec<String>>,
    /// It holds other commands (`if`, a loop, a group), which stand in the line as pipelines of their own.
    pub(super) compound: bool,
}

/// Where a pipeline stands: what a `cd` before it means for it.
#[derive(Debug, Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts, each asked by another rule"
)]
pub(super) struct Place {
    /// The processes of its own that it is in, outermost first, each with a number of its own: a `cd` inside one ends with it.
    pub(super) groups: Vec<usize>,
    /// Another command writes to its stdin: it is in a compound command behind a pipe, or in a `>(...)`.
    pub(super) fed: bool,
    /// It runs only when the pipeline before it succeeded (`&&`).
    pub(super) after_success: bool,
    /// No condition or function holds it. (A loop does count as running.)
    pub(super) surely: bool,
    /// It is in a compound command: it may run more than once.
    pub(super) again: bool,
}

/// A command line: pipelines of stages.
#[derive(Debug, Clone, Default)]
pub(super) struct Line {
    pub(super) pipelines: Vec<Vec<Stage>>,
    /// One place per pipeline.
    pub(super) places: Vec<Place>,
    /// The functions it defines: the name, and the pipelines that are the body.
    pub(super) functions: Vec<(String, Range<usize>)>,
}

impl Line {
    pub(super) fn stages(&self) -> impl Iterator<Item = &Stage> {
        self.pipelines.iter().flatten()
    }

    /// The body of a function, `body`, called with `args`.
    pub(super) fn called(&self, body: &Range<usize>, args: &[String]) -> Self {
        let mut pipelines = self.pipelines[body.clone()].to_vec();
        for stage in pipelines.iter_mut().flatten() {
            stage.with_arguments(args);
        }
        Self {
            pipelines,
            places: self.places[body.clone()].to_vec(),
            functions: Vec::new(),
        }
    }
}

/// Reads a command line, on the platform this build runs on. `Err`: bash would refuse it, or it is not sure how bash reads it.
pub(super) fn parse(src: &str) -> Result<Line, Unreadable> {
    parse_for(src, cfg!(windows))
}

/// [`parse`] for the given platform: `windows` makes a `\` outside quotes a path separator (see [`Options`]).
pub(super) fn parse_for(src: &str, windows: bool) -> Result<Line, Unreadable> {
    spidair_bash::parse_with(src, Options { windows }).map(|script| line(&script))
}

fn line(script: &Script) -> Line {
    let mut out = Line::default();
    // Where the pipelines of the script start in `out`: a compound command follows the ones inside it.
    let mut starts = Vec::new();
    for (at, pipeline) in script.pipelines.iter().enumerate() {
        starts.push(out.pipelines.len());
        if let [only] = &pipeline.stages[..]
            && only.kind == Kind::Compound("function")
            && let Some(name) = only.words.first()
        {
            let deeper = |other: &&spidair_bash::Pipeline| other.place.inside.len() > pipeline.place.inside.len();
            let count = script.pipelines[..at].iter().rev().take_while(deeper).count();
            out.functions.push((text(name), starts[at - count]..starts[at]));
        }
        let stages: Vec<Stage> = pipeline.stages.iter().map(stage).collect();
        // A compound command that says nothing more than its commands do.
        if let [only] = &stages[..]
            && only.compound
            && only.is_empty()
        {
            continue;
        }
        let place = &pipeline.place;
        out.pipelines.push(stages);
        out.places.push(Place {
            groups: place.groups.clone(),
            fed: place.fed,
            after_success: place.after_success,
            surely: place.inside.iter().all(|name| RUNNING.contains(name))
                && !place.after_success
                && !place.after_failure,
            again: !place.inside.is_empty(),
        });
    }
    out
}

impl Stage {
    /// Puts the arguments of a function's call in: `"$@"` and `$*` are all of them, `$1` is the first.
    fn with_arguments(&mut self, args: &[String]) {
        let one = |word: &String| {
            let mut word = word.clone();
            for (at, arg) in args.iter().enumerate().take(9) {
                let number = at + 1;
                word = word
                    .replace(&format!("${{{number}}}"), arg)
                    .replace(&format!("${number}"), arg);
            }
            word.replace("$@", &args.join(" ")).replace("$*", &args.join(" "))
        };
        let all = |words: &[String]| -> Vec<String> {
            let mut out = Vec::new();
            for word in words {
                match word.as_str() {
                    "$@" | "$*" | "${@}" | "${*}" => out.extend_from_slice(args),
                    "${@:2}" => out.extend(args.iter().skip(1).cloned()),
                    _ => out.push(one(word)),
                }
            }
            out
        };
        for words in [&mut self.words, &mut self.inputs, &mut self.outputs, &mut self.stdin] {
            *words = all(words);
        }
        for line in &mut self.subs {
            line.pipelines
                .iter_mut()
                .flatten()
                .for_each(|stage| stage.with_arguments(args));
        }
    }

    fn is_empty(&self) -> bool {
        let texts = [&self.words, &self.inputs, &self.outputs, &self.stdin];
        self.subs.is_empty() && texts.iter().all(|list| list.is_empty())
    }
}

fn substitution(from: &Substitution) -> Line {
    let mut out = line(&from.script);
    let fed = from.kind == SubstitutionKind::Output;
    out.places.iter_mut().for_each(|place| place.fed |= fed);
    out
}

fn stage(from: &spidair_bash::Stage) -> Stage {
    let mut out = Stage {
        subs: from.substitutions().iter().map(|sub| substitution(sub)).collect(),
        ..Stage::default()
    };
    match from.kind {
        Kind::Command | Kind::Arithmetic => {}
        Kind::Test => out.words.push("[[".to_owned()),
        Kind::Compound(name) => {
            out.compound = true;
            if !from.words.is_empty() && name != "function" {
                out.words.push(name.to_owned());
            }
        }
    }
    if from.kind != Kind::Compound("function") {
        out.words.extend(from.words.iter().map(text));
    }
    for word in &from.words {
        for piece in &word.pieces {
            if let Piece::Array(items) = piece {
                let items: Vec<String> = items.iter().map(text).collect();
                out.inputs.extend(items.iter().cloned());
                out.arrays.push(items);
            }
        }
    }
    for redirect in &from.redirects {
        out.redirect(redirect);
    }
    out
}

impl Stage {
    fn redirect(&mut self, redirect: &Redirect) {
        let operator = redirect.operator.as_str();
        match &redirect.target {
            Target::Closed => {}
            Target::Text(word) => self.stdin.push(text(word)),
            Target::Heredoc { body, .. } => self.stdin.push(body.clone()),
            Target::Word(word) => {
                let target = text(word);
                let descriptor = !target.is_empty() && target.chars().all(|c| c.is_ascii_digit() || c == '-');
                if operator.ends_with('&') && descriptor {
                    return;
                }
                if operator.starts_with('<') {
                    self.inputs.push(target.clone());
                    self.words.push(target);
                } else {
                    let stdout = matches!(redirect.descriptor.as_deref(), None | Some("1"));
                    self.hidden |= stdout && !SHOWN.contains(&target.as_str());
                    self.outputs.push(target);
                }
            }
        }
    }
}

/// A word as text (see the module docs).
fn text(word: &Word) -> String {
    let mut out = String::new();
    for piece in &word.pieces {
        match piece {
            Piece::Text { text, .. } => out.push_str(text),
            Piece::Variable { source, .. } => out.push_str(source),
            Piece::Expansion { source, inner, .. } if inner.is_empty() => out.push_str(source),
            Piece::Substitution(sub) if sub.kind != SubstitutionKind::Command => out.push_str(PIPED),
            Piece::Expansion { .. } | Piece::Arithmetic { .. } | Piece::Substitution(_) | Piece::Array(_) => {
                out.push_str(DYNAMIC);
            }
        }
    }
    out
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

    /// A compound command is a pipeline of its own only when it says more than its commands do; then its first word is its
    /// name, so that `for git in reset` is no `git`.
    #[test]
    fn a_compound_command_is_never_read_as_a_simple_one() {
        let read = |src: &str| -> Vec<Vec<String>> {
            let pipelines = parse_for(src, false).unwrap().pipelines.into_iter();
            pipelines.map(|mut pipe| pipe.remove(0).words).collect()
        };
        assert_eq!(read("{ a; }"), [["a"]]);
        assert_eq!(read("if a; then b; fi"), [["a"], ["b"]]);
        assert_eq!(
            read("for git in reset; do a; done"),
            [vec!["a"], vec!["for", "git", "reset"]]
        );
        assert_eq!(read("{ a; } >f"), [vec!["a"], vec![]]);
        assert_eq!(read("git() { a; }"), [["a"]]);
    }

    #[test]
    fn an_expansion_is_unknown_only_when_a_command_makes_it() {
        assert_eq!(words("a ${x:-b}", false), ["a", "${x:-b}"]);
        assert_eq!(words("a ${x:-$(b)}", false), ["a", super::DYNAMIC]);
    }
}
