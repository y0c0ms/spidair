//! What the reader makes of a command line, and what it refuses.

#![expect(clippy::unwrap_used, reason = "the helpers of these tests")]

use std::fmt::Write;

use spidair_bash::{Kind, Options, Piece, Script, SubstitutionKind, Target, Word, parse, parse_with};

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

#[test]
fn here_documents() {
    let middle = "unread: a here-document that starts in the middle of a word";
    let expansions = "a <<E\n${x:-$(b \")\" c)} it's \"$((1+$(d)))\" $y `e \\`f\\`` \\$(g)\nE";
    table(&[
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
        "[ a > b ]",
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
