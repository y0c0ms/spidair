//! The bash classifier: a table of commands and their verdicts.

use spidair_plan::{Verdict, classify_bash};

/// Commands that are read-only.
const READ_ONLY: &[&str] = &[
    "ls -la",
    "cat README.md",
    "head -n 20 src/main.rs",
    "tail -f log.txt",
    "wc -l src/*.rs",
    "grep -rn TODO src",
    "rg --files | wc -l",
    "rg --pre-glob '*.md' needle",
    "find . -name '*.rs' -print",
    "pwd",
    "echo hello world",
    "stat Cargo.toml",
    "file bin/x",
    "which cargo",
    "sort -n nums.txt",
    "sort names.txt | uniq -c",
    "uniq names.txt",
    "cut -d, -f1 data.csv",
    "tr a-z A-Z < in",
    "diff a b",
    "cmp a b",
    "du -sh .",
    "df -h",
    "date +%F",
    "printenv HOME",
    "true",
    "false",
    "git status",
    "git diff --stat HEAD~1",
    "git log --oneline -5",
    "git show HEAD:README.md",
    "git branch -a",
    "git branch -vv",
    "git rev-parse --abbrev-ref HEAD",
    "git ls-files",
    "git -C sub status",
    "git --no-pager log -1",
    "ls -la && git status ; wc -l x | sort",
    "ls | grep foo",
    "cat a; echo done\nls",
    "echo \"a;b\"",
    "echo \"a > b\"",
    "rg \"->\" src",
    "grep \"x > y\" notes.txt",
    "echo \"a >(b)\"",
    "echo 'a > b'",
    "ls $(pwd)",
    "cat `which rg`",
    "echo \"$(date)\"",
    "curl https://example.com",
    "curl -sSL https://example.com -H 'Accept: text/plain'",
    "/bin/ls -l",
    "cd src",
    "cd",
    "cd src && ls",
    "cd /tmp; cat x",
    "ls missing 2>&1",
    "ls >&2",
    "ls 1>&2",
    "ls 2>&1 >/dev/null",
    "ls >/dev/null",
    "ls 2>/dev/null",
    "ls > /dev/null",
    "echo done 2>/dev/null",
    // Comments, as bash reads them.
    "# it's here\nls",
    "ls # it's here; rm x\npwd",
    "echo a#b; ls \\\n -l",
    // Text that only looks like an expansion.
    "rg 'foo$' src",
    "rg \"foo$\" src",
    "git log --format='%h {x,y}' -3",
    "git show HEAD@{1}",
    "find $HOME/src -name '*.rs'",
    "find ${HOME}/src -name '*.rs'",
    "cat ${FILE} $1",
    "echo $?",
    "ls $(echo $(pwd)) -l",
    "sort -- names.txt",
    "sort ./*.txt",
    "cat $FILE *.md",
    "ls {a,b}",
    "cat <<< word",
    "sort <(ls)",
    "curl --cookie a=b https://example.com",
    "",
    // Read by a real parser since engine/bash-parser.
    "grep 'a|b;c' notes.txt",
    "echo $'it\\'s'",
    "cat <<'E'\nit's\nE\nls",
    "(cd src && ls) | wc -l",
    "{ ls; pwd; }",
    "ls 2>/dev/null | head\npwd",
];

/// Commands that may change files or run code.
const MUTATING: &[&str] = &[
    "rm -rf target",
    "/bin/rm x",
    "mv a b",
    "cp a b",
    "mkdir -p out",
    "touch x",
    "echo hi > out.txt",
    "echo hi >> out.txt",
    "echo \"a\" > b",
    "ls \"a\" > x",
    "cat a | tee b",
    "sed -i 's/a/b/' f",
    "sed -n 1p f",
    "perl -i -pe 's/a/b/' f",
    "chmod +x run.sh",
    "ln -s a b",
    "dd if=/dev/zero of=x",
    "vim notes.md",
    "npm install",
    "cargo build",
    "pip install x",
    "git commit -m x",
    "git push",
    "git checkout main",
    "git -c core.pager=evil status",
    "git branch -D old",
    "git branch newbranch",
    "git branch --contains abc",
    "git diff --output=out.patch",
    "git",
    "find . -name '*.tmp' -delete",
    "find . -exec rm {} ;",
    "find . -fprint list.txt",
    "ls | xargs rm",
    "echo $(rm -rf x)",
    "echo `rm x`",
    "cat <(rm x)",
    "x=$(rm a)",
    "echo $(cat x > y)",
    "curl -o out.bin https://x",
    "curl -sO https://x",
    "curl -X POST https://x",
    "curl -d 'a=b' https://x",
    "wget https://x",
    "python script.py",
    "node -e 'x'",
    "sh -c 'ls'",
    "echo hi | sh",
    "bash run.sh",
    "./build.sh",
    "make",
    "ls && rm x",
    "true; mkdir x",
    "cat x\nrm y",
    "for f in *; do rm $f; done",
    "sort -o out.txt in.txt",
    "uniq in out",
    "date -s '2020-01-01'",
    "rg --pre sh x",
    "cat \"unclosed",
    "FOO=1 rm x",
    "env rm x",
    "$CMD x",
    "xargs -0 rm",
    "tee",
    "cd src && rm x",
    "ls > out.txt",
    "ls 2>err.log",
    "ls 2>&1 > out",
    "echo hi >>/dev/null",
    "ls >/dev/nullx",
    "ls >/dev/null/x",
    "ls >&2x",
    "ls >&-",
    "ls >/etc/passwd",
    "ls >\"/dev/null\"",
    // A quote that bash does not read as one hid the next command.
    "ls # it's here\ntouch x",
    "echo $'\\'' ; touch x #'",
    "cat <<E\necho '\nE\ntouch x #'",
    "echo a\\ #b ; touch x",
    "echo a\\\n#b ; touch x",
    // The words bash makes are not the ones in the text.
    "a=-delete; find victim $a",
    "find victim $a",
    "find victim \"$a\"",
    "echo -delete; find victim $_",
    "find victim $(echo -delete)",
    "find victim ${a}",
    "find victim $1",
    "find victim $@",
    "ls $1; rm x",
    "ls ${a}; rm x",
    "ls $(echo $(pwd)); rm x",
    "ls $(pwd; rm x)",
    "echo $(rm x",
    // Bash runs what these hold, or gives a program a file to write to.
    "echo $[x=1]",
    "ls >(cat)",
    "cat <<< a; rm x",
    "find victim `echo -delete`",
    "find victim -{delete,true}",
    "find *",
    "sort *.txt",
    "GIT_EXTERNAL_DIFF='touch x;:' git diff",
    "PATH=$PWD/b:$PATH; ls",
    "FOO=1 ls",
    "./ls",
    "/tmp/bin/ls",
    "x='$(touch y)'; echo ${x@P}",
    "echo ${x@P}",
    "echo ${x:=y}",
    // Options that write, by their other spellings.
    "sort --out=x in",
    "sort --compress-prog=./c in",
    "echo hi | uniq - x",
    "uniq src/*",
    "file -C -m m",
    "file --comp -m m",
    "curl --libcurl x https://x",
    "curl --etag-save x https://x",
    "curl -w '%output{x}hi' https://x",
    "rg --hostname-bin=./h a",
    "git branch --unset-up",
    "date --se='2020-01-01'",
    "git diff --ext-diff",
    "git log --ext",
    // Not surely read, or a form that can hide a command.
    "echo a\\ #; rm x",
    "coproc ls",
    "ls() { rm x; }; ls",
    "if true; then rm x; fi",
    "[[ -n $(rm x) ]]",
    "((x=1))",
    "cat <<E\n$(rm x)\nE",
    "(ls; rm x)",
    "{ ls; rm x; }",
    "ls | cat\necho\nrm x 2>/dev/null | cat",
    "a=(b)",
    "echo $((x=1))",
    "ls 3<>x",
    "ls >$HOME/x",
];

#[test]
fn read_only_commands_pass() {
    for cmd in READ_ONLY {
        assert_eq!(classify_bash(cmd), Verdict::ReadOnly, "expected read-only: {cmd:?}");
    }
}

#[test]
fn mutating_commands_are_refused_with_a_reason() {
    for cmd in MUTATING {
        match classify_bash(cmd) {
            Verdict::Mutating(reason) => assert!(!reason.is_empty(), "empty reason for {cmd:?}"),
            Verdict::ReadOnly => panic!("expected mutating: {cmd:?}"),
        }
    }
}

#[test]
fn reason_names_the_command() {
    assert_eq!(
        classify_bash("rm x"),
        Verdict::Mutating("`rm` may change files or run code".into())
    );
    assert_eq!(
        classify_bash("echo a > b"),
        Verdict::Mutating("output redirection (>) writes a file".into())
    );
    let Verdict::Mutating(reason) = classify_bash("FOO=1 ls") else {
        panic!("an assignment is refused");
    };
    assert!(reason.contains("write the value where it is used"), "{reason}");
    assert_eq!(
        classify_bash("git push"),
        Verdict::Mutating("git push may change the repository".into())
    );
}

#[test]
fn cd_is_read_only_and_redirects_are_checked_one_by_one() {
    assert_eq!(classify_bash("cd ../other && git status"), Verdict::ReadOnly);
    assert_eq!(classify_bash("ls >/dev/null 2>&1"), Verdict::ReadOnly);
    assert_eq!(
        classify_bash("ls >/dev/null 2>x"),
        Verdict::Mutating("output redirection (>) writes a file".into())
    );
}

#[test]
fn table_has_enough_cases() {
    assert!(READ_ONLY.len() + MUTATING.len() >= 40);
}
