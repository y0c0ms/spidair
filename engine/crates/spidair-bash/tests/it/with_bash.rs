//! The reader against bash itself. `bash --pretty-print` parses a script and prints it again without running anything: the reader
//! must find the same commands in the print as in the original, and must refuse what bash refuses. The scripts are made of the
//! pieces that readers of bash get wrong: quotes, comments, here-documents, substitutions and operators, in any order.
#![cfg(unix)]
#![expect(clippy::unwrap_used, clippy::expect_used, reason = "the helpers of these tests")]

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};

use proptest::prelude::*;
use spidair_bash::{Piece, Script, Target, Word, parse};

/// What bash prints for `source`; `None` when it refuses it.
fn printed(source: &str) -> Option<String> {
    let mut bash = Command::new("bash")
        .args(["--norc", "--noprofile", "--pretty-print", "/dev/stdin"])
        .env_clear()
        .env("LC_ALL", "C.UTF-8")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("bash starts");
    let mut stdin = bash.stdin.take().expect("its stdin");
    stdin.write_all(source.as_bytes()).expect("written");
    drop(stdin);
    let out = bash.wait_with_output().expect("bash ends");
    let clean = out.status.success() && out.stderr.is_empty();
    clean.then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The commands of a script in one text, without what the print changes: `|&` becomes `2>&1 |`, and `1>f` `>f`.
fn commands(script: &Script) -> String {
    let mut out = String::new();
    for pipeline in &script.pipelines {
        write!(out, "{:?}", pipeline.place).unwrap();
        for stage in &pipeline.stages {
            write!(out, "\n  {:?}", stage.kind).unwrap();
            stage
                .words
                .iter()
                .for_each(|one| write!(out, " {}", word(one)).unwrap());
            for redirect in stage.redirects.iter().filter(|r| r.operator != ">&") {
                let target = match &redirect.target {
                    Target::Word(target) | Target::Text(target) => word(target),
                    Target::Heredoc { body, quoted, .. } => format!("{body:?}{quoted}"),
                    Target::Closed => "-".to_owned(),
                };
                write!(out, " {}{target}", redirect.operator).unwrap();
            }
            for sub in stage.substitutions() {
                write!(out, " ({})", commands(&sub.script)).unwrap();
            }
        }
        out.push('\n');
    }
    out
}

fn word(word: &Word) -> String {
    let texts = word.pieces.iter().map(|piece| match piece {
        Piece::Text { text, quoted } => format!("{quoted}{text:?}"),
        Piece::Variable { source, .. } => source.clone(),
        Piece::Array(words) => words.iter().map(self::word).collect(),
        _ => "#".to_owned(),
    });
    texts.collect::<Vec<_>>().join("+")
}

const PIECES: &[&str] = &[
    "a", "b", "rm", "-f", "x=1", "$x", "${x}", "\"$x\"", "'", "\"", "\\", "\\\\", "\\'", "\\\"", "`", "$(", ")", "(",
    "$((", "))", "#", " #", "\\ #", " ", " ", " ", " ", "\t", "\n", "\n", "\\\n", ";", ";;", "&", "&&", "||", "|",
    "|&", ">", ">f", "2>f", "&>f", "<f", "<<<", " <<E", " <<'E'", " <<-E", "\nE\n", "\n\tE\n", "$'", "$\"", "{", "}",
    "{ a; }", "if ", "; then ", "; fi", "[[ ", " ]]", "<(", "~", "*",
];

/// The pieces of expansions, in which a `'` is a quote or text.
const EXPANSIONS: &[&str] = &[
    "\"${x:-",
    "\"${x#",
    "${x:-",
    "${x/a/",
    "}",
    "}\"",
    "\"${x:-'}\"",
    "'}\"",
    "x+=1 ",
    "x[0]=1 ",
    // Signs that are read in a second try (see `signs.rs`).
    "a$",
    "$",
    "==",
    " == ",
    "[ ",
    " ]",
    "\\<",
    "5#",
    "${x%]}",
    "${x:-a;b}",
    "${x/(/)}",
    "$( )",
    // Braces that pair with nothing.
    "$$",
    "${x%{",
    "${x#{}",
    "{1..2}",
    ";a;}",
];

proptest! {
    #![proptest_config(ProptestConfig { cases: 400, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_reader_finds_what_bash_finds(at in prop::collection::vec(0..PIECES.len() + EXPANSIONS.len(), 1..14)) {
        let piece = |at: usize| PIECES.get(at).unwrap_or_else(|| &EXPANSIONS[at - PIECES.len()]);
        let source: String = at.into_iter().map(|at| *piece(at)).collect();
        // What is not read is asked about: only what is read can be wrong.
        if let Ok(mine) = parse(&source) {
            let Some(print) = printed(&source) else {
                return Err(TestCaseError::fail(format!("bash refuses {source:?}, the reader finds\n{}", commands(&mine))));
            };
            if let Ok(again) = parse(&print) {
                prop_assert_eq!(commands(&mine), commands(&again), "{:?} is printed as {:?}", source, print);
            }
        }
    }
}

/// The everyday forms are read, not asked about.
#[test]
fn everyday_commands_are_read_as_bash_reads_them() {
    for source in [
        "cd ~/src && git status -sb | head -5; echo \"rc=$?\"",
        "git commit -m \"$(cat <<'EOF'\nfix: it's done\n\n- a \"b\"\nEOF\n)\" && git push -q origin \"$b\" 2>&1 | tail -3",
        "python3 - <<'E' 2>&1 | tail\nimport os\nprint('it', \"$x\")\nE\nls",
        "for f in a b; do n=$(wc -l < \"$f\"); [ \"$n\" -gt 3 ] && echo \"$n $f\"; done | sort -n",
        "while read -r p; do kill \"$p\" 2>/dev/null || true; done < <(pgrep -x a)",
        "s(){ sed -n \"$2p\" \"$1\"; }; s a.rs 1,20",
        "ssh h 'cat > x.sh <<E\necho \"hi\"\nE\nbash x.sh'",
        "case \"$1\" in a|b) echo $((1+2));; *) exit 1;; esac",
        "awk -F'\\t' '{print $1\" \"$2}' f | sort | uniq -c",
        "for f in $(git ls-files | grep rs$); do n=$(grep -c ^x$ \"$f\"); echo $n; done; ls | grep a$; ls",
        "git log | head -20\n# what's next\ngit status | cut -c1-9\n# and (then\nls",
        "echo == a; ls; echo ==; cat <<'E'\nprint(\"it's ==\")\nE\necho ==> b; (echo == c ==; ls)",
        "i=${l#socket:[}; i=${i%]}; echo \"${i%)}\" ${i//]/} ${x:-a;b} ${x:-http://h/?a=b&c=d}; ls",
        "while read d; do [ \"$d\" \\< \"2026\" ] && echo \"$d\"; done < f; if [ \\( a = b \\) -o c = d ]; then ls; fi",
        "echo issue -20#, 5#b; ls",
        "F=~/x; cat \"$F\"/*.md > /tmp/a-$F-$(date +%s).log; # it's all",
    ] {
        let mine = parse(source).unwrap_or_else(|unread| panic!("{source:?} is not read: {unread}"));
        let print = printed(source).unwrap_or_else(|| panic!("bash refuses {source:?}"));
        let again = parse(&print).unwrap_or_else(|unread| panic!("{print:?} is not read: {unread}"));
        assert_eq!(commands(&mine), commands(&again), "{source:?}");
    }
}
