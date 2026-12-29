//! What the reader makes of a command line, and what it refuses.

#![expect(clippy::unwrap_used, reason = "the helpers of these tests")]

use std::fmt::Write;

use spidair_bash::{
    Kind, MAX_LEN, Options, Piece, Script, SubstitutionKind, Target, Unreadable, Word, ansi_string, parse_with,
};

/// The text as bash on Unix reads it, on every platform (see [`Options::windows`] for the other reading).
fn parse(source: &str) -> Result<Script, Unreadable> {
    parse_with(source, Options { windows: false })
}

fn read(source: &str) -> Script {
    parse(source).unwrap_or_else(|unread| panic!("{source:?} is not read: {unread}"))
}

/// A word as a short text: `$x` for a variable, `$(..)` for a substitution, `'..'` around quoted text.
fn word(word: &Word) -> String {
    word.pieces
        .iter()
        .map(|piece| match piece {
            Piece::Text { text, quoted: false } => text.clone(),
            Piece::Text { text, quoted: true } => format!("'{text}'"),
            Piece::Variable { source, quoted, .. } => format!("{source}{}", if *quoted { "\"" } else { "" }),
            Piece::Expansion { source, .. } => source.clone(),
            Piece::Arithmetic { inner } => {
                format!("$(({}))", inner.iter().map(|s| script(&s.script)).collect::<String>())
            }
            Piece::Substitution(sub) => {
                let open = match sub.kind {
                    SubstitutionKind::Command => "$(",
                    SubstitutionKind::Input => "<(",
                    SubstitutionKind::Output => ">(",
                };
                format!("{open}{})", script(&sub.script))
            }
            Piece::Array(words) => format!("({})", words.iter().map(self::word).collect::<Vec<_>>().join(" ")),
        })
        .collect()
}

/// A script as one line: stages joined by ` | `, pipelines by ` ; `, with `[1.2]` for the groups, `&&` and `||` for what the
/// pipeline depends on, and `^` for each compound command it is in.
fn script(script: &Script) -> String {
    let pipelines = script.pipelines.iter().map(|pipeline| {
        let place = &pipeline.place;
        let groups: Vec<String> = place.groups.iter().map(ToString::to_string).collect();
        let mut out = "^".repeat(place.inside.len());
        if !groups.is_empty() {
            write!(out, "[{}]", groups.join(".")).unwrap();
        }
        out.push_str(if place.after_success { "&&" } else { "" });
        out.push_str(if place.after_failure { "||" } else { "" });
        let stages: Vec<String> = pipeline.stages.iter().map(stage).collect();
        out.push_str(&stages.join(" | "));
        out
    });
    pipelines.collect::<Vec<_>>().join(" ; ")
}

fn stage(stage: &spidair_bash::Stage) -> String {
    let mut out: Vec<String> = match stage.kind {
        Kind::Command => Vec::new(),
        Kind::Test => vec!["<[[>".to_owned()],
        Kind::Arithmetic => vec!["<((>".to_owned()],
        Kind::Compound(name) => vec![format!("<{name}>")],
    };
    out.extend(stage.words.iter().map(word));
    for redirect in &stage.redirects {
        let target = match &redirect.target {
            Target::Word(target) | Target::Text(target) => word(target),
            Target::Heredoc { body, quoted, inner } => {
                let mut out = format!("{body:?}{}", if *quoted { "q" } else { "" });
                for sub in inner {
                    write!(out, "+{}", script(&sub.script)).unwrap();
                }
                out
            }
            Target::Closed => String::new(),
        };
        out.push(format!(
            "{}{}{target}",
            redirect.descriptor.as_deref().unwrap_or(""),
            redirect.operator
        ));
    }
    out.extend(stage.loose.iter().map(|sub| format!("?{}", script(&sub.script))));
    out.join(" ")
}

fn table(cases: &[(&str, &str)]) {
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|(source, want)| {
            let got = parse(source).map_or_else(|unread| format!("unread: {unread}"), |read| script(&read));
            (got != *want).then(|| format!("{source:?}\n  want {want}\n  got  {got}"))
        })
        .collect();
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

#[test]
fn words_and_quotes() {
    table(&[
        ("", ""),
        ("  \n # only a comment", ""),
        ("ls -la", "ls -la"),
        ("a \"b c\"'d'e\\ f", "a 'b cd'e' 'f"),
        ("a \"\" ''", "a '' ''"),
        (
            "a $x ${x} \"$x y\" $1$2p \"$2p\" $? $$",
            "a $x ${x} $x\"' y' $1$2p $2\"'p' $? $$",
        ),
        ("a $C:$P/x >$W-$n.log", "a $C:$P/x >$W-$n.log"),
        ("a x$ \"x$\" '$x' \\$x", "a x$ 'x$' '$x' '$'x"),
        ("a $'it\\'s\\t\\x41\\q' $\"loc\"", "a 'it's\tA\\q' 'loc'"),
        ("a $'\\cx' $'\\0'", "a $'\\cx' $'\\0'"),
        ("a\\\nb c \\\n d", "ab c d"),
        ("a b#c #d\ne;#f", "a b#c ; e"),
        ("a b\\\nc#d ; e", "a bc#d ; e"),
        ("a {b,\"c d\"} {1..3} {} ~u *.[ch]", "a {b,'c d'} {1..3} {} ~u *.[ch]"),
        ("a ${x:-$(b)} ${x//y/z} ${x[1]}", "a ${x:-$(b)} ${x//y/z} ${x[1]}"),
        ("a $((1<<2)) $(( $(b) + 1 ))", "a $(()) $((b))"),
        ("a `b \\`c\\`` \"`d \\\"e\\\"`\"", "a $(b $(c)) $(d 'e')"),
        ("a - 2>&1", "a - 2>&1"),
        ("echo == $f", "echo == $f"),
        ("a; echo ==; b \"==\"\necho ==\nc", "a ; echo == ; b '==' ; echo == ; c"),
        ("$(echo ==)", "$(echo ==)"),
        ("x=1 y=$(b) c d=2", "x=1 y=$(b) c d=2"),
        (
            "x= ; y+=a; z[1]=b; f=(a \"b c\" $(d)\n#e\n)",
            "x= ; y+=a ; z[1]=b ; f=(a 'b c' $(d))",
        ),
        ("export A=1; declare -xp; unset x", "export A=1 ; declare -xp ; unset x"),
        ("[ -f \"$x\" -a ! -e ~/a ]", "[ -f $x\" -a ! -e ~/a ]"),
    ]);
}

#[test]
fn lists_groups_and_places() {
    table(&[
        ("a; b & c\nd", "a ; b ; c ; d"),
        ("a && b || c | d", "a ; &&b ; ||c | d"),
        ("a &&\n b |\n c", "a ; &&b | c"),
        ("a |& b", "a | b"),
        ("! a | b", "a | b"),
        ("(a; b) && c", "^[1]a ; ^[1]b ; <(> ; &&c"),
        ("a && (b; c)", "a ; ^[1]&&b ; ^[1]c ; &&<(>"),
        ("{ a; } > f", "^a ; <{> >f"),
        ("{ a; } | b", "^[1]a ; <{> | b"),
        ("time (a)", "^[1]a ; <(>"),
        ("time -p a", "time -p a"),
        (
            "if a; then b; elif c; then d; else e; fi",
            "^a ; ^b ; ^c ; ^d ; ^e ; <if>",
        ),
        ("while a; do b; done < in", "^a ; ^b ; <while> <in"),
        ("until a; do b; done", "^a ; ^b ; <until>"),
        ("for f in a \"$b\" *.c; do d; done", "^d ; <for> f a $b\" *.c"),
        ("for f\ndo d; done", "^d ; <for> f"),
        ("select f in a; do d; done", "^d ; <select> f a"),
        ("for ((i=$(a); i<3; i++)); do b; done", "^b ; <for> ?a"),
        ("case $x in a|$(p)) b;; (*) c;& d) ;; esac", "^b ; ^c ; <case> $x ?p"),
        (
            "f() { a; }; function g { b; }",
            "^^a ; ^<{> ; <function> f ; ^^b ; ^<{> ; <function> g",
        ),
        ("[[ $(a) == b* && -f \"$(c)\" ]] && d", "<[[> ?a ?c ; &&d"),
        ("(( x > $(a) )); ((y<<=1))", "<((> ?a ; <((>"),
        ("((a); b)", "^^[1.2]a ; ^[1]<(> ; ^[1]b ; <(>"),
        ("x $((a); (b))", "x $(^[1]a ; <(> ; ^[2]b ; <(>)"),
        ("for ((i=0; i<(1<<3); i++)); do b; done", "^b ; <for>"),
        ("a | while b; do (c); done", "^[2]b ; ^^[2.1]c ; ^[2]<(> ; a | <while>"),
    ]);
}

#[test]
fn redirections() {
    table(&[
        (
            "a>b 2>>c <d >|e &>f &>>g >&2 3<&- 4>&-",
            "a >b 2>>c <d >|e &>f &>>g >&2 3<&- 4>&-",
        ),
        ("> b", ">b"),
        ("2>b a c", "a c 2>b"),
        ("a >b c >d", "a c >b >d"),
        ("a 2 >b '>' c", "a 2 '>' c >b"),
        ("a \\>b", "a '>'b"),
        ("a -x2>f b12>f c", "a -x2 b12 c >f >f"),
        ("a -x$\"b\"c", "a -x'b'c"),
        ("a>&-b <&-c 2>&-", "a b c >&- <&- 2>&-"),
        ("a >$b-\"$c\"d h", "a h >$b-$c\"d"),
        ("a -x$\"y\"<<<e'f'g h", "a -x'y' h <<<e'f'g"),
        ("a <<< \"b $c\" d", "a d <<<'b '$c\""),
        ("a <(b) >(c)", "a <(b) >(c)"),
        // The parser takes the words of the next lines for words of this command.
        (
            "p | c -x\necho\ns -l 2>/dev/null | w",
            "p | c -x ; echo ; s -l 2>/dev/null | w",
        ),
    ]);
}

/// The escapes of `$'..'`, checked against `printf '%s' $'..'` of bash.
#[test]
fn ansi_strings() {
    for (inner, want) in [
        (r"a\'b", Some("a'b")),
        (r"\x41\x4G", Some("A\u{4}G")),
        (r"\u00e9\U0001F600", Some("é😀")),
        (r"\1011\7", Some("A1\u{7}")),
        (r"\177", Some("\u{7f}")),
        (
            r"\n\t\r\a\b\e\E\f\v\\\?",
            Some("\n\t\r\u{7}\u{8}\u{1b}\u{1b}\u{c}\u{b}\\?"),
        ),
        (r"\q", Some(r"\q")),
        // The end of the text, a byte that is no character, a control character, and nothing behind the `\`.
        (r"\0", None),
        (r"\200", None),
        (r"\x80", None),
        (r"\ca", None),
        ("\\", None),
    ] {
        assert_eq!(ansi_string(inner).as_deref(), want, "{inner:?}");
    }
}

/// The shortest texts that told a broken reader from this one (from mutants of its code), each checked against what bash prints.
#[test]
fn small_texts_that_a_wrong_reader_reads_otherwise() {
    table(&[
        ("\\ E", "unread: a character that is not understood"),
        ("<<<b", "<<<b"),
        ("a 2<<<b", "unread: a text that is no complete bash command"),
        ("> b", ">b"),
        (">\nE", "unread: a character that is not understood"),
        ("2<<<a", "2<<<a"),
        ("$ \"\"", "$ ''"),
        // Bash calls the second one a wrong arithmetic. To find a command too many is the safe side.
        ("((2));((<(a)))", "<((> ; ^^[1.2]<(a) ; ^[1]<(> ; <(>"),
        (" \"${x-$('\"')}\"", "${x-$('\"')}"),
        ("for x in a #\ndo b; done", "^b ; <for> x a"),
        ("for x #\ndo b; done", "^b ; <for> x"),
        ("case a in #\nesac", "<case> a"),
        ("case a in b) c;; # d\nesac", "^c ; <case> a"),
        ("f ==>f", "f == >f"),
        ("a == b", "a == b"),
        ("1 ==$[]]", "unread: a `$` in a word that is not understood"),
        ("é<<\n\n", "unread: a here-document without a delimiter"),
        ("a $_", "a $_"),
        ("\\\n#", ""),
        ("\\\\ #b", "'\\'"),
        ("a$", "a$"),
        ("a $$", "a $$"),
        ("\"a\\\nb\"", "'ab'"),
        ("\"\\\\\"", "'\\'"),
        ("\"\\a\"", "'\\a'"),
        ("$\"\"", "''"),
        ("$\"a\"$\"b\"", "'ab'"),
        ("a $ \"\"", "a $ ''"),
        ("a=$\"b\"", "a='b'"),
        ("\"$ b\"", "'$ b'"),
        ("\"\\ $\"", "unread: a sign of the shell that is not understood"),
        ("${?} ${*} ${1}", "${?} ${*} ${1}"),
        ("${x} ${_1} ${12}", "${x} ${_1} ${12}"),
        ("${ }", "${ }"),
        ("y=\\ }", "unread: an assignment that is not understood"),
        ("((''))", "<((>"),
        ("(('a)'))", "unread: a `'` in an expansion that is not understood"),
        ("a ${x-<(}", "unread: an expression that is not understood"),
        ("(($?))", "<((>"),
        ("\"${x-$('\"')}\"", "${x-$('\"')}"),
        ("\"${x-$(b)'c'}\"", "${x-$(b)'c'}"),
        (
            "\"${x-'$(b)'}\"",
            "unread: a `'` in an expansion that is not understood",
        ),
    ]);
}

/// More of them: commands and here-documents.
#[test]
fn small_scripts_that_a_wrong_reader_reads_otherwise() {
    table(&[
        ("$'\\'", "unread: a `$'...'` that is not understood"),
        ("a <<(b)", "unread: a here-document without a delimiter"),
        ("`a`", "$(a)"),
        (
            "a <<E\n${\nE",
            "unread: a here-document whose expansions are not understood",
        ),
        (
            "a <<E\n${x-$(b)} $[1+$(c)] $\nE",
            "a <<\"${x-$(b)} $[1+$(c)] $\\n\"+b+c",
        ),
        ("a | { b; }", "^[1]b ; a | <{>"),
        ("(a) | b", "^[2.1]a ; <(> | b"),
        ("time }", "unread: a word of the shell where a command should be"),
        ("a }\\$", "a }'$'"),
        ("((2)); ((a)); (b)", "<((> ; <((> ; ^[1]b ; <(>"),
        ("[[\n\"<(\" ]]", "<[[>"),
        ("[[ \"$(a)\" ]]", "<[[> ?a"),
        ("[ ( -f x ) ]", "unread: a word that is not understood"),
        ("a >b -p(c)", "unread: a text that is no complete bash command"),
        ("time (a)", "^[1]a ; <(>"),
        (">b time (a)", "unread: a `(` after a command"),
        (">b -p(a)", "unread: a `(` after a command"),
        ("time -p (a)", "unread: a text that is no complete bash command"),
        ("\u{1}", "unread: a control character in a word"),
        ("declare -x a=$(b)", "declare -x a=$(b)"),
        ("export a", "export a"),
        ("unset a", "unset a"),
        ("a  -  >b", "a - >b"),
        ("a -2>b", "a -2 >b"),
        ("! a", "a"),
        (
            "a <<E; for x in b\n1\nE\ndo c; done",
            "unread: a here-document that starts in the middle of a word",
        ),
        ("a <<E\n1\\\nE\nE", "a <<\"1\\\\\\nE\\n\""),
        ("a <<'E'\n1\\\nE\nE", "a <<\"1\\\\\\n\"q ; E"),
        ("\\#a", "'#'a"),
        ("a\\\n\\\n#b", "unread: a `#` that is not understood"),
        ("$C:$P b", "$C:$P b"),
    ]);
}

#[test]
fn here_documents() {
    let middle = "unread: a here-document that starts in the middle of a word";
    let expansions = "a <<E\n${x:-$(b \")\" c)} it's \"$((1+$(d)))\" $y `e \\`f\\`` \\$(g)\nE";
    table(&[
        // A `\` takes the one character behind it, wherever it stands.
        (
            "a <<E\nlong text \\$(b) \\\\ $(c)\nE",
            "a <<\"long text \\\\$(b) \\\\\\\\ $(c)\\n\"+c",
        ),
        ("a <<E\nb\nE\nc", r#"a <<"b\n" ; c"#),
        ("a <<E", "unread: a here-document without its lines"),
        ("a <<'E' b; c\nd $(e)\nE", r#"a b <<"d $(e)\n"q ; c"#),
        (
            "a <<E | b && c\n$(d) \\$(e) `f`\nE",
            r#"a <<"$(d) \\$(e) `f`\n"+d+f | b ; &&c"#,
        ),
        (
            "a <<A <<-B 2>&1 | c\n1\nA\n\t2\n\tB\nd",
            r#"a <<"1\n" <<-"\t2\n" 2>&1 | c ; d"#,
        ),
        ("a <<\"E F\"\nb\nE F\nc", r#"a <<"b\n"q ; c"#),
        ("a <<E\\F\nb\nEF\nc", r#"a <<"b\n"q ; c"#),
        ("a <<E\nE \n\\\nE\nE\nc", r#"a <<"E \n\\\nE\n" ; c"#),
        ("a \"$(b <<'E'\nit's\nE\n)\" c", r#"a $(b <<"it's\n"q) c"#),
        ("a $((1<<2)) <<E\nb\nE", r#"a $(()) <<"b\n""#),
        ("x `a <<E\nb\nE\n`", r#"x $(a <<"b\n")"#),
        ("{ a <<E; } | b\nc\nE", r#"^[1]a <<"c\n" ; <{> | b"#),
        (
            expansions,
            r#"a <<"${x:-$(b \")\" c)} it's \"$((1+$(d)))\" $y `e \\`f\\`` \\$(g)\n"+b ')' c+d+e $(f)"#,
        ),
        ("a <<E\n`b \\\"c d\\\"`\nE", r#"a <<"`b \\\"c d\\\"`\n"+b '"'c d'"'"#),
        ("a <<E $(b\nc)\nE\n)", middle),
        ("x $(a <<E)\nb\nE", middle),
        ("a <<E\nb", "unread: a here-document that never ends"),
        (
            "a <<$X\nb\n$X",
            "unread: a here-document whose delimiter is an expansion",
        ),
        ("echo \"<<E\"\na", "echo '<<E' ; a"),
        ("cat <<<x; a", "cat <<<x ; a"),
    ]);
}

#[test]
fn what_is_not_surely_read_is_refused() {
    for source in [
        "a 'b",
        "a \"b",
        "a $(b",
        "a `b",
        "a )",
        "(a",
        "if a; then b",
        "fi",
        "a; }",
        "coproc x { a; }",
        "{a,b} c; }",
        "{ a; }b",
        "[a ]",
        "a {b}>f",
        "time { a; }",
        "a\\",
        "a \\ #; b",
        "a b\\\n#c ; d",
        "a \\;\\\n# it's $(b) ' c",
        "time -- { a; }",
        // Bash runs `b` in all but the last two of these, and the parser sees a string.
        "a \"${x:-'}\";b #'}\"",
        "a \"${x='}\";b #'}\"",
        "a \"${y}${x:+'}\";b #'}\"",
        "a \"${x:-${y:-'}}\";b #'}}\"",
        "a $((${x:-'}));b #'}))",
        "a \"${x#'}\";b #'}\"",
        "a \"${x:-it's}\"",
        "a\rb \r\n",
        "a\u{0}b",
        "a \u{10FFFD}",
        "echo !(a|b)",
        "a (b)",
        "a <<E\n$(b\nE",
        &"$(".repeat(5000),
        &format!("{}a{}", "(".repeat(300), ")".repeat(300)),
        &"a ".repeat(600_000),
    ] {
        let shown: String = source.chars().take(40).collect();
        assert!(
            parse(source).is_err(),
            "{shown:?} is read as {:?}",
            parse(source).map(|read| script(&read))
        );
    }
}

#[test]
fn a_word_says_what_is_certain_about_it() {
    let words = |source: &str| read(source).pipelines.remove(0).stages.remove(0).words;
    let literals: Vec<Option<String>> = words("a \"b c\" '*' ~ x~ y=~ $y \"$y\" * {a,b} {} \\*")
        .iter()
        .map(Word::literal)
        .collect();
    let text = |text: &str| Some(text.to_owned());
    assert_eq!(
        literals,
        [
            text("a"),
            text("b c"),
            text("*"),
            None,
            text("x~"),
            None,
            None,
            None,
            None,
            None,
            None,
            text("*")
        ]
    );
    let lists: Vec<bool> = words("a {a,b} {1..3} {} @{1} '{a,b}' $x")
        .iter()
        .map(Word::has_brace_list)
        .collect();
    assert_eq!(lists, [false, true, true, false, false, false, false]);
}

#[test]
fn a_backslash_stays_in_a_path_on_windows() {
    let words = |windows: bool| {
        let read = parse_with(r#"cat C:\Users\x\.env a\ b \; "C:\y""#, Options { windows }).unwrap();
        let words = &read.pipelines[0].stages[0].words;
        words.iter().map(|word| word.literal().unwrap()).collect::<Vec<_>>()
    };
    assert_eq!(words(true), ["cat", r"C:\Users\x\.env", "a b", ";", r"C:\y"]);
    assert_eq!(words(false), ["cat", "C:Usersx.env", "a b", ";", r"C:\y"]);
}

/// The pieces of a word, each with its kind: a text (`t`, quoted `q`), a variable (`v`), any other expansion (`e`).
#[test]
fn a_variable_is_no_other_expansion() {
    let pieces = |source: &str| -> Vec<String> {
        let word = read(source).pipelines.remove(0).stages.remove(0).words.pop().unwrap();
        let shown = word.pieces.into_iter().map(|piece| match piece {
            Piece::Text { text, quoted } => format!("{}:{text}", if quoted { "q" } else { "t" }),
            Piece::Variable { name, source, .. } => format!("v:{name}:{source}"),
            Piece::Expansion { source, .. } => format!("e:{source}"),
            other => format!("{other:?}"),
        });
        shown.collect()
    };
    let cases: &[(&str, &[&str])] = &[
        ("a ${x}", &["v:x:${x}"]),
        ("a ${_1b}", &["v:_1b:${_1b}"]),
        ("a ${_}", &["v:_:${_}"]),
        ("a ${?}", &["v:?:${?}"]),
        ("a ${1}", &["v:1:${1}"]),
        ("a ${12}", &["e:${12}"]),
        ("a ${#x}", &["e:${#x}"]),
        ("a ${x-y}", &["e:${x-y}"]),
        ("a $$", &["v:$:$$"]),
        (" $$", &["v:$:$$"]),
        ("a b$$c", &["t:b", "v:$:$$", "t:c"]),
        ("a $x$y", &["v:x:$x", "v:y:$y"]),
        ("a $C:$P", &["v:C:$C", "t::", "v:P:$P"]),
        ("a b$", &["t:b$"]),
        ("a \"b\"c", &["q:b", "t:c"]),
        ("a $1b", &["v:1:$1", "t:b"]),
    ];
    for (source, want) in cases {
        assert_eq!(pieces(source), *want, "{source:?}");
    }
}

#[test]
fn a_command_knows_the_commands_that_run_for_it() {
    let count = |source: &str| {
        let stage = read(source).pipelines.remove(0).stages.remove(0);
        let own: usize = stage
            .redirects
            .iter()
            .map(|redirect| redirect.substitutions().len())
            .sum();
        (stage.substitutions().len(), own)
    };
    assert_eq!(count("a $(b) \"$(c)\" `d`"), (3, 0));
    assert_eq!(count("a >$(b) 2>$(c)"), (2, 2));
    assert_eq!(count("a <<<$(b) 2>&-"), (1, 1));
    assert_eq!(count("a <<E\n$(b) $(c)\nE"), (2, 2));
    assert_eq!(count("[[ $(a) == b ]]"), (1, 0));
    assert_eq!(count("a b >c"), (0, 0));
}

/// What a pipe brings goes to the compound command behind it, not to the first one.
#[test]
fn a_pipe_feeds_what_is_behind_it() {
    let fed = |source: &str| -> Vec<(String, bool)> {
        let pipelines = read(source).pipelines.into_iter();
        let names = pipelines.map(|pipeline| (stage(&pipeline.stages[0]), pipeline.place.fed));
        names.filter(|(name, _)| !name.starts_with('<')).collect()
    };
    let shown = |source: &str| {
        let fed = fed(source).into_iter().filter(|(_, fed)| *fed);
        fed.map(|(name, _)| name).collect::<Vec<_>>().join(" ")
    };
    assert_eq!(shown("{ a; } | { b; c; } | (d)"), "b c d");
    assert_eq!(shown("{ a; }; (b)"), "");
    assert_eq!(shown("a | { b; (c); }"), "b c");
    assert_eq!(shown("{ a; { b; } | c; }"), "");
}

#[test]
fn the_limits_are_where_they_are_said() {
    let long = |len: usize| parse(&format!("#{}", "a".repeat(len - 1))).map(|read| read.pipelines.len());
    assert_eq!(long(MAX_LEN), Ok(0));
    assert_eq!(long(MAX_LEN + 1).unwrap_err().what, "a very long text");
    let nested = |depth: usize| parse(&format!("{}a{}", "{ ".repeat(depth), "; }".repeat(depth)));
    let deepest = (1..80).take_while(|&depth| nested(depth).is_ok()).count();
    assert_eq!(deepest, 62);
    assert_eq!(nested(deepest + 1).unwrap_err().what, "commands nested too deeply");
}

/// Not one level of the text may take a piece of the stack: a text that ends the guard ends the whole program.
/// The stack has a size of its own here: a call for each level took about 200 bytes of it, so these levels need more than it has.
#[test]
fn a_long_chain_and_a_deep_nesting_do_not_use_up_the_stack() {
    let small = std::thread::Builder::new().stack_size(1 << 20);
    small.spawn(long_and_deep_texts_are_read).unwrap().join().unwrap();
}

fn long_and_deep_texts_are_read() {
    const LEVELS: usize = 8000;
    let chain = |operator: &str| parse(&format!("{}x", format!("a {operator} ").repeat(LEVELS)));
    for operator in ["&&", "||", ";", "|", "&&\n"] {
        let stages = chain(operator).map(|read| read.pipelines.iter().map(|pipeline| pipeline.stages.len()).sum());
        assert_eq!(stages, Ok(LEVELS + 1), "{operator}");
    }
    let last = |source: &str| parse(source).unwrap().pipelines.pop().unwrap().place;
    assert!(last("a || b && c").after_success && last("a && b || c").after_failure);
    assert!(!last("a && b; c").after_success && !last("a && b\nc").after_success);
    let deep = |open: &str, close: &str| parse(&format!("echo {}1{}", open.repeat(LEVELS), close.repeat(LEVELS)));
    for (open, close) in [
        ("$((", "))"),
        ("${a:-", "}"),
        ("$(", ")"),
        ("\"${a:-", "}\""),
        ("<(", ")"),
    ] {
        assert!(deep(open, close).is_err(), "{open}");
    }
    let sum = format!("{}1", "1+".repeat(LEVELS));
    for text in [
        format!("echo $(({sum}))"),
        format!("(({sum}))"),
        format!("echo $(({}1{}))", "(".repeat(LEVELS), ")".repeat(LEVELS)),
    ] {
        assert_eq!(parse(&text).unwrap_err().what, "an expression nested too deeply");
    }
    for word in ["! ", "time ", "( ", "{ ", "if ", "[[ ( "] {
        assert!(
            parse(&format!("{}x", word.repeat(LEVELS))).is_err() || word == "time ",
            "{word}"
        );
    }
}

/// The scanner of the parser looked up each of these in a table that ends at U+00FF.
#[test]
fn a_character_with_a_high_number_does_not_end_the_program() {
    for icon in [
        '\u{E9}',
        '\u{4E2D}',
        '\u{1F389}',
        '\u{50000}',
        '\u{F05A9}',
        '\u{10FE24}',
    ] {
        for text in [
            format!("a {{{icon} b"),
            format!("a {{{icon}"),
            format!("a {{1..{icon}}} b"),
            format!("a \"{{{icon}\" b"),
        ] {
            let read = parse(&text).unwrap_or_else(|unread| panic!("{text}: {unread}"));
            assert!(script(&read).contains(icon), "{text}: the character is kept");
        }
        let text = format!("cat <<E\nformat = {{{icon} }}\nE\necho {icon}{{{icon}");
        assert_eq!(parse(&text).map(|read| read.pipelines.len()), Ok(2), "{text}");
    }
    // To bash it is no letter: this is no assignment.
    assert_eq!(parse("\u{E9}=1 a").unwrap().pipelines[0].stages[0].words.len(), 2);
}

/// Signs that the parser stumbles over and that are text to bash (see `signs.rs`): the commands around them are the same as without.
#[test]
fn signs_that_are_text_part_no_commands() {
    table(&[
        ("a rs$; b", "a rs$ ; b"),
        ("(a | b rs$); c", "^[1]a | b rs$ ; <(> ; c"),
        ("a ==; b == c; d", "a == ; b == c ; d"),
        ("{ a ==; b; }", "^a == ; ^b ; <{>"),
        ("[ a > b ]", "[ a ] >b"),
        ("[ a \\< b ] && c", "[ a '<' b ] ; &&c"),
        ("a -20#; b", "a -20# ; b"),
        ("a | b -1\n# c (\nd", "a | b -1 ; d"),
        ("a | b -1 # c (\nd 'e'", "a | b -1 ; d 'e'"),
        ("a | b | c -20\n# d (\ne && f", "a | b | c -20 ; e ; &&f"),
    ]);
    let sources = |source: &str| {
        let read = parse(source).unwrap_or_else(|unread| panic!("{source}: {unread}"));
        let words = read
            .pipelines
            .into_iter()
            .flat_map(|pipeline| pipeline.stages)
            .flat_map(|stage| stage.words);
        let pieces = words.flat_map(|word| word.pieces).filter_map(|piece| match piece {
            Piece::Expansion { source, .. } => Some(source),
            _ => None,
        });
        pieces.collect::<Vec<_>>()
    };
    assert_eq!(
        sources("a ${x%]} \"${x:-a;b|c}\"; b"),
        ["${x%]}", "${x:-a;b|c}"],
        "with its signs"
    );
    let empty = parse("a $( ) b$; c").unwrap();
    assert_eq!(empty.pipelines.len(), 2);
    let inner = empty.pipelines[0].stages[0].substitutions();
    assert_eq!(inner[0].script, Script::default(), "no command in it");
    let body = parse("a <<E\nb$ ==\nE\nc d$; e")
        .unwrap()
        .pipelines
        .remove(0)
        .stages
        .remove(0)
        .redirects
        .remove(0)
        .target;
    assert!(matches!(body, Target::Heredoc { body, .. } if body == "b$ ==\n"));
}

/// Bash ends `${...}` at the first `}`, whatever `{` is in it, and the `$$` of `$${` is a variable. The parser pairs the braces, and the
/// commands up to the next `}` were hidden.
#[test]
fn an_expansion_hides_no_command() {
    for text in [
        "a ${x%{1..2} ; b ; c }",
        "a ${x%%{*} | b # }",
        "a ${x#{} ; b # }",
        "a \"${x%{*}\" ; b ; c \"}\"",
        "f ]]$${x%;b;}",
        "a==b}$${x%;b;}$ 12",
        "[[ ${x%{*} == y ]] ; b ; c }",
        "a ${y:-${x%{*}} ; b ; c }",
    ] {
        let names = |read: &Script| -> Vec<String> {
            let stages = read.pipelines.iter().flat_map(|pipeline| &pipeline.stages);
            stages.filter_map(|stage| stage.words.first()?.literal()).collect()
        };
        let found = parse(text).map(|read| names(&read));
        assert!(
            found
                .as_ref()
                .map_or(true, |names| names.iter().any(|name| name == "b")),
            "{text}: {found:?}"
        );
    }
    table(&[
        ("a ${x%{*}; b", "a ${x%{*} ; b"),
        ("a \"${x#*{}\" ; b", "a ${x#*{} ; b"),
        ("a $$${x%y}; b", "a $$${x%y} ; b"),
        ("a \\$${x%y}; b", "a '$'${x%y} ; b"),
    ]);
}
