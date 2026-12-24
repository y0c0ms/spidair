//! The read-only shell classifier: each case the approval modes depend on.
use spidair_approve::is_read_only;

#[test]
fn read_only_commands() {
    for cmd in [
        "ls",
        "ls -la src",
        "cat README.md",
        "head -n 5 a.txt",
        "tail -f log",
        "grep -rn TODO src",
        "rg --files",
        "find . -name '*.rs'",
        "wc -l a b",
        "sort a | uniq -c",
        "cut -d: -f1 /etc/passwd",
        "tr a-z A-Z",
        "echo hello",
        "printf '%s\\n' x",
        "pwd",
        "which cargo",
        "stat a",
        "file a",
        "du -sh .",
        "df -h",
        "tree -L 2",
        "git status",
        "git status --short",
        "git diff HEAD~1",
        "git log --oneline -5",
        "git show HEAD",
        "git rev-parse --show-toplevel",
        "git ls-files",
        "git blame src/a.rs",
        "git branch",
        "git branch -a",
        "git branch --show-current",
        "cat a | wc -l",
        "ls && pwd",
        "ls || echo none",
        "ls; pwd",
        "ls & pwd",
        "ls\npwd",
        "find . -name x -print",
        "sort -r a",
        "uniq a",
        "file -b a",
    ] {
        assert!(is_read_only(cmd), "should be read-only: {cmd}");
    }
}

#[test]
fn git_write_flags_without_a_branch_name() {
    for cmd in [
        "git branch --delete",
        "git branch --move",
        "git branch --copy",
        "git branch --edit-description",
        "git tag -d v1",
    ] {
        assert!(!is_read_only(cmd), "should be mutating: {cmd}");
    }
}

/// Each of these wrote, or ran another program, in a shell.
#[test]
fn commands_that_write_by_a_less_known_spelling() {
    for cmd in [
        "sort -ro out in",
        "sort -uo out in",
        "sort --outp=out in",
        "sort --o=out in",
        "cat in | uniq - out",
        "file -Cm magic",
        "git branch --set-upstream-to=other",
        "git branch --unset-upstream",
        "rg --hyperlink-format=default --hostname-bin=./h.sh --color=always a a",
        "sort {-o,out} in",
        "sort $'-ofile' in",
        "sort ${X:--ofile} in",
        "find v -name victim -{print,delete}",
        "find v $'-delete'",
        "find v ${X:--delete}",
    ] {
        assert!(!is_read_only(cmd), "should be mutating: {cmd}");
    }
}

#[test]
fn mutating_commands() {
    for cmd in [
        "rm x",
        "mv a b",
        "cp a b",
        "mkdir d",
        "touch f",
        "chmod +x a",
        "cargo build",
        "cargo test",
        "npm install",
        "python3 -c 'print(1)'",
        "sed -i s/a/b/ f",
        "git commit -m x",
        "git push",
        "git add .",
        "git checkout main",
        "git branch -d x",
        "git branch -D x",
        "git branch -m a b",
        "git branch -c a b",
        "git branch newbranch",
        "git branch -vd x",
        "git diff --output=out.patch",
        "git log --output x",
        "git -C dir status",
        "git -c core.pager=x log",
        "git",
        "git --version",
        "ls > out",
        "ls >> out",
        "cat < in",
        "ls 2>&1",
        "echo $(rm x)",
        "echo `rm x`",
        "ls | rm -rf x",
        "ls && rm x",
        "ls; rm x",
        "ls & rm x",
        "ls || rm x",
        "find . -delete",
        "find . -exec rm {} ;",
        "find . -execdir rm {} ;",
        "find . -ok rm {} ;",
        "find . -fprint out",
        "find . -fls out",
        "sort -o out a",
        "sort --output=out a",
        "sort --compress-program=sh a",
        "uniq in out",
        "tree -o out.txt",
        "tree -R",
        "file -C -m magic",
        "rg --pre sh x",
        "rg --pre=sh x",
        "sudo cat /etc/shadow",
        "sudo ls",
        "xargs rm",
        "env rm x",
        "env ls",
        "eval ls",
        "sh -c 'ls'",
        "bash -c ls",
        "(rm x)",
        "{ rm x; }",
        "FOO=1 ls",
        "$CMD",
        "\"rm\" x",
        "ls 'unclosed",
        "",
        "   ",
        "/bin/ls",
        "cat a >out",
        "ls \u{60}pwd\u{60}",
    ] {
        assert!(!is_read_only(cmd), "should be mutating or unknown: {cmd}");
    }
}
