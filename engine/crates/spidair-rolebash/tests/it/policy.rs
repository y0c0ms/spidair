//! The role-bash decision: a 1:1 port of the Node `policy.test.ts`. Every case keeps its input and expected rule.

use spidair_rolebash::{Verdict, decide_bash, is_restricted_role, lex, refusal_message, role_of};

/// The command passes.
fn allowed(command: &str) {
    assert_eq!(decide_bash(command), Verdict::Allowed, "{command}");
}

/// The command is refused by `rule`.
fn refused(command: &str, rule: &str) {
    match decide_bash(command) {
        Verdict::Allowed => panic!("{command} should be refused"),
        Verdict::Refused { rule: got, detail } => assert_eq!(got, rule, "{command}: {detail}"),
    }
}

#[test]
fn allowed_git_checks_and_read_only_commands() {
    for c in [
        "git status",
        "git diff --stat",
        "git log --oneline -5",
        "git show HEAD",
        "git fetch origin",
        "git merge origin/lead-bash",
        "git rebase origin/main",
        "git cherry-pick abc123",
        "git worktree add ~/src/dev/x -b x origin/main",
        "git rev-parse --abbrev-ref HEAD",
        "git merge-base HEAD origin/main",
        "git add -A",
        "git commit -m 'merge lead branch'",
        "git stash list",
        "git branch --show-current",
        "git branch -d feature-x",
        "tools/gate.sh fast",
        "engine/tools/gate.sh full",
        "npm test",
        "npm run preflight",
        "node --test extensions/role-bash/policy.test.ts",
        "node --test --test-name-pattern=role extensions/role-bash/policy.test.ts",
        "cargo nextest run -p spidair-session",
        "cargo clippy -p x --all-targets -- -D warnings",
        "cargo +stable test",
        "cargo deny check",
        "ls -la",
        "cat README.md",
        "head -n 5 a.txt",
        "tail -n 5 a.txt",
        "wc -l a.txt",
        "grep -rn foo extensions",
        "rg foo extensions",
        "find . -name '*.ts'",
        "du -sh .",
        "df -h",
        "cd ~/src/dev/lead-bash",
        "echo hello",
        "pwd",
        "date",
        "date -u",
    ] {
        allowed(c);
    }
}

#[test]
fn git_global_options_c_and_big_c_are_skipped_when_finding_the_subcommand() {
    allowed("git -C ~/src/dev/lead-bash status");
    allowed("git -c user.name=lead commit -m msg");
    allowed("git --no-pager log -1");
    allowed("git --no-pager -c user.name=lead commit -m msg");
    allowed("git log -i --grep=x -- a.txt");
    allowed("git rebase --continue");
    allowed("git --git-dir=x status");
    refused("git -C ~/x", "git");
    refused("git --version", "git");
    refused(r#"git -c core.pager='sh -c "rm -rf x"' log"#, "git-config");
    refused("git -c core.sshCommand=evil fetch", "git-config");
    refused("git -c alias.x=!rm log", "git-config");
}

#[test]
fn git_subcommands_outside_the_list_are_refused() {
    for c in [
        "git reset --hard",
        "git checkout main",
        "git clean -fd",
        "git clone x",
        "git config user.name x",
        "git gc",
    ] {
        refused(c, "git");
    }
}

#[test]
fn compound_lines_every_command_must_pass_and_or_pipe_background_newline() {
    allowed("git status && git diff");
    allowed("git status; echo done");
    allowed("echo hi | grep h");
    allowed("git status & echo bg");
    refused("git status && rm -rf x", "program");
    refused("git status; rm x", "program");
    refused("git status || rm x", "program");
    refused("echo a | rm", "program");
    refused("git status & rm x", "program");
    refused("git status\nrm x", "program");
    refused("git status\n\nrm x", "program");
}

#[test]
fn quotes_keep_separators_and_operators_literal() {
    allowed(r#"echo "a; rm x""#);
    allowed("echo 'a && rm x'");
    allowed("git log --format='%h | %s'");
    allowed(r#"echo "a\"b; c""#);
    refused(r#"echo "unterminated"#, "syntax");
    refused("echo 'unterminated", "syntax");
    refused("echo \\", "syntax");
}

#[test]
fn command_substitution_is_refused_also_inside_double_quotes() {
    refused("echo $(rm x)", "substitution");
    refused("echo `rm x`", "substitution");
    refused(r#"echo "$(rm x)""#, "substitution");
    refused("git log $(cat list)", "substitution");
    allowed("echo '$(not run)'");
    allowed("echo '`not run`'");
}

#[test]
fn heredocs_subshells_groups_and_brace_expansion_are_refused() {
    refused("cat <<EOF\nx\nEOF", "heredoc");
    refused("cat <<< x", "heredoc");
    refused("(rm x)", "subshell");
    refused("echo {a,b}", "brace");
    refused("{ rm x; }", "brace");
    allowed("find . -name x -print");
    refused("find . -name x -exec echo {} \\;", "find");
}

#[test]
fn env_prefixes_and_assignments_are_refused() {
    refused("FOO=1 git status", "assignment");
    refused("FOO=1", "assignment");
    refused("PATH=/x git status", "assignment");
}

#[test]
fn redirections_and_to_a_file_are_refused_allowed_to_tmp_and_dev_null() {
    refused("echo x > f", "redirect");
    refused("echo x >> f", "redirect");
    refused("echo x > ../f", "redirect");
    refused("echo x >/tmp/../etc/x", "redirect");
    refused("echo x > $HOME/f", "redirect");
    refused("echo x > /tmp/$X", "redirect");
    refused("echo x > *.txt", "redirect");
    refused("echo x >| f", "redirect");
    refused("echo x &> f", "redirect");
    refused("git status >", "redirect");
    refused("echo x >", "redirect");
    allowed("echo x > /tmp/a.txt");
    allowed("echo x >> /tmp/a.txt");
    allowed("git log > /tmp/log.txt");
    allowed("echo x > /dev/null");
    allowed("git status >/dev/null 2>&1");
    allowed("git status 2>&1");
    allowed("git status 2>/dev/null");
    allowed("git status &>/dev/null");
    allowed("cat < input.txt");
}

#[test]
fn tee_into_a_file_is_refused_tee_is_not_an_allowed_program() {
    refused("tee out.txt", "tee");
    refused("echo x | tee f", "tee");
    refused("echo x | tee -a /tmp/x", "tee");
}

#[test]
fn git_push_to_main_or_master_is_refused_in_every_refspec_form() {
    for c in [
        "git push origin main",
        "git push origin master",
        "git push origin HEAD:main",
        "git push origin +main",
        "git push origin :main",
        "git push origin refs/heads/main",
        "git push origin '*:main'",
        "git push origin main:feature",
        "git push origin HEAD:refs/heads/master",
        "git push -f origin +refs/heads/main:refs/heads/main",
        "git -C x push origin main",
        "git push origin feat HEAD:main",
    ] {
        refused(c, "push-main");
    }
}

#[test]
fn git_push_all_mirror_tags_and_a_bare_push_are_refused() {
    refused("git push --all origin", "push-all");
    refused("git push --mirror origin", "push-all");
    refused("git push --tags origin", "push-all");
    refused("git push", "push-no-refspec");
    refused("git push origin", "push-no-refspec");
    refused("git push origin HEAD", "push-head");
    refused("git push origin '*'", "push-main");
    refused("git push origin 'refs/heads/*:refs/heads/*'", "push-main");
}

/// Each of these moved `main` of a scratch remote, or mirrored everything to it.
#[test]
fn git_push_to_main_by_another_spelling_is_refused() {
    refused("git push origin @", "push-head");
    refused("git push origin '@{-1}'", "push-head");
    refused("git push -o x origin", "push-option");
    refused("git push --push-option=x origin", "push-option");
    refused("git push -o x --mirr origin", "push-option");
    refused("git push --al origin", "push-option");
    refused("git push origin :", "push-main");
    refused("git push origin +:", "push-main");
    allowed("git push -fu origin feature/x");
    allowed("git push --force-with-lease=feature/x origin feature/x");
}

/// Two comments with an apostrophe hid the line between them.
#[test]
fn a_comment_hides_no_command() {
    refused("git status # it's fine\ntouch x # don't", "program");
    refused("git status # it's fine\ngit reset --hard # don't", "git");
    allowed("git status # it's fine");
    allowed("# it's fine\ngit status");
    allowed("echo a#b");
    refused("echo a#b; touch x", "program");
}

#[test]
fn git_push_to_a_feature_branch_is_allowed() {
    allowed("git push origin lead-bash");
    allowed("git push origin HEAD:lead-bash");
    allowed("git push -u origin lead-bash");
    allowed("git push --force-with-lease origin feature/x");
    allowed("git push origin refs/heads/feature-x");
    allowed("git push origin 'HEAD:refs/heads/feat'");
    allowed("git push origin :old-feature");
}

#[test]
fn git_branch_deleting_renaming_or_forcing_main_or_master_is_refused() {
    refused("git branch -D main", "branch-main");
    refused("git branch -d master", "branch-main");
    refused("git branch -m main old", "branch-main");
    refused("git branch -f main HEAD~1", "branch-main");
    refused("git branch --delete main", "branch-main");
    allowed("git branch -D feature-x");
    allowed("git branch main-notes");
    allowed("git branch");
}

#[test]
fn git_output_writes_only_to_tmp_or_dev_null() {
    refused("git diff --output=/home/x/out.patch", "git");
    refused("git diff --output /home/x/out.patch", "git");
    refused("git diff --outp=/home/x/out.patch", "git");
    refused("git rebase --e", "git");
    refused("ls >& /home/x/out", "redirect");
    refused("ls >&out", "redirect");
    refused("ls > /tmp/x*", "redirect");
    allowed("ls 2>&1");
    allowed("git diff --output=/tmp/out.patch");
    allowed("git diff --output /dev/null");
}

#[test]
fn find_delete_exec_execdir_ok_okdir_fprint_are_refused_name_is_allowed() {
    refused("find . -delete", "find");
    refused("find . -name x -exec rm {} +", "find");
    refused("find . -execdir sh {} ;", "find");
    refused("find . -ok rm {} ;", "find");
    refused("find . -okdir rm {} ;", "find");
    refused("find . -fprint /tmp/x", "find");
    allowed("find . -name x");
    allowed("find . -name '*.ts' -type f");
}

#[test]
fn eb_allowed_only_when_the_wrapped_command_is_itself_allowed_validated_recursively() {
    allowed("eb git status");
    allowed("eb cargo nextest run -p spidair-session");
    allowed("eb tools/gate.sh fast");
    allowed("eb npm test");
    allowed("~/scr/eb npm run preflight");
    allowed("eb status");
    refused("eb rm -rf x", "program");
    refused("eb rm x", "program");
    refused("eb sh -c 'rm x'", "program");
    refused("eb git push origin main", "push-main");
    refused("eb cargo build", "cargo");
    refused("eb git reset --hard", "git");
    refused("eb", "eb");
    refused("eb --help", "eb");
    refused("~/scr/eb rm x", "program");
    refused("eb eb rm x", "program");
    refused("eb git status > f", "redirect");
}

#[test]
fn cargo_only_nextest_clippy_check_test_deny_metadata_tree() {
    for c in [
        "cargo nextest run",
        "cargo clippy",
        "cargo check",
        "cargo test",
        "cargo deny check",
        "cargo metadata",
        "cargo tree",
    ] {
        allowed(c);
    }
    refused("cargo build", "cargo");
    refused("cargo run", "cargo");
    refused("cargo install x", "cargo");
    refused("cargo --config x test", "cargo");
    refused("cargo test --config build.rustc-wrapper=x", "cargo");
    refused("cargo", "cargo");
}

#[test]
fn npm_and_node_only_npm_test_npm_run_preflight_node_test() {
    refused("npm install", "program");
    refused("npm run build", "program");
    refused("npm exec x", "program");
    refused("node -e 'process.exit(0)'", "program");
    refused("node script.mjs", "program");
    refused("node --test --import ./evil.mjs", "node-test");
    allowed("node --test");
    allowed("node --test extensions/a.test.ts extensions/b.test.ts");
}

#[test]
fn programs_outside_the_list_are_refused_including_absolute_paths_and_shells() {
    for c in [
        "rm x",
        "mv a b",
        "cp a b",
        "sed -i s/a/b/ f",
        "bash x.sh",
        "/bin/ls",
        "python3 x.py",
        "curl x",
        "touch f",
        "mkdir d",
        "sh -c x",
        "xargs rm",
    ] {
        refused(c, "program");
    }
    refused("tools/gate.sh/../../x", "program");
    refused("engine/tools/gate.sh2", "program");
}

#[test]
fn rg_pre_and_date_s_are_refused() {
    refused("rg --pre sh foo", "rg");
    refused("rg --pre=sh foo", "rg");
    refused("date -s '2000-01-01'", "date");
    refused("date --set 2000", "date");
    allowed("rg foo");
}

#[test]
fn node_test_options_that_can_run_a_program_or_write_a_file_are_refused() {
    refused("node --test --test-reporter-destination=/home/x/r.txt", "node-test");
}

#[test]
fn expansion_in_the_program_name_or_in_git_arguments_is_refused() {
    refused("$GIT status", "program");
    refused("git push origin $BRANCH", "git");
    refused(r#"git push origin "$BRANCH""#, "git");
    refused("g*t status", "program");
    refused("git push origin feat*", "push-main");
}

#[test]
fn parse_an_empty_line_and_a_redirect_with_no_command_are_refused() {
    refused("", "program");
    refused("   ", "program");
    refused("> /tmp/x", "program");
}

#[test]
fn lex_words_quotes_and_redirects_come_out_as_the_shell_reads_them() {
    let Ok(segments) = lex("git log --format='%h x' 2>/dev/null") else {
        panic!("lex refused a well-formed line");
    };
    let [seg] = segments.as_slice() else {
        panic!("expected one simple command, got {}", segments.len());
    };
    let words: Vec<&str> = seg.words.iter().map(|w| w.value.as_str()).collect();
    assert_eq!(words, ["git", "log", "--format=%h x"]);
    // The fd number before an operator is not a word: 2> is the > operator.
    let redirects: Vec<(&str, &str)> = seg
        .redirects
        .iter()
        .map(|r| (r.op.as_str(), r.target.value.as_str()))
        .collect();
    assert_eq!(redirects, [(">", "/dev/null")]);
}

#[test]
fn role_the_tag_in_the_child_system_prompt_names_the_agent_the_main_session_has_none() {
    assert_eq!(
        role_of(Some("<active_agent name=\"spidair-lead\"/>\n\nYou lead one area.")),
        Some("spidair-lead")
    );
    assert_eq!(
        role_of(Some("<active_agent name=\"spidair-manager\"/>\n\nYou are the manager.")),
        Some("spidair-manager")
    );
    assert_eq!(
        role_of(Some("<active_agent name=\"spidair-worker\"/>")),
        Some("spidair-worker")
    );
    assert_eq!(role_of(Some("You are Claude Code, a coding assistant.")), None);
    assert_eq!(role_of(None), None);
    // Node's roleOf(42) (a non-string prompt) has no Rust form: the argument is Option<&str>, so there is no 42 to pass.
    assert_eq!(role_of(Some("")), None);
    assert!(is_restricted_role("spidair-lead"));
    assert!(is_restricted_role("spidair-manager"));
    assert!(!is_restricted_role("spidair-worker"));
    assert!(!is_restricted_role("unknown"));
}

#[test]
fn refusal_text_names_the_role_and_the_rule_and_tells_the_lead_to_delegate_edits() {
    let Verdict::Refused { rule, detail } = decide_bash("echo x > f") else {
        panic!("echo x > f should be refused");
    };
    let text = refusal_message("spidair-lead", &rule, &detail);
    assert_eq!(
        text,
        "bash is restricted for role spidair-lead: redirect: '> f' writes outside /tmp and /dev/null. Lead bash is restricted to git, checks and read-only commands; delegate file edits to a worker."
    );
    assert!(text.contains("delegate file edits to a worker"));
    assert!(text.contains("redirect"));
}

/// Finding 3 of the code read: each of these created or deleted its target when bash ran it.
#[test]
fn an_allowed_program_runs_no_other_one() {
    refused("git rebase --exec 'touch P' HEAD~1", "git");
    refused("git rebase --exe='touch P' HEAD~1", "git");
    refused("git rebase -x 'touch P' HEAD~1", "git");
    refused("git rebase -i HEAD~1", "git");
    refused("git fetch --upload-pack='touch P;git-upload-pack' ../r HEAD", "git");
    refused("git fetch --upl='touch P;git-upload-pack' ../r HEAD", "git");
    refused("git push --exe='touch P;git-receive-pack' ../r feat", "push-option");
    refused(
        "git -c trailer.x.cmd='touch P' commit --allow-empty -m m --trailer x=y",
        "git-config",
    );
    refused(
        "git -c protocol.ext.allow=always fetch 'ext::sh -c touch% P'",
        "git-config",
    );
    refused("git fetch 'ext::sh -c touch% P'", "git");
    refused("echo -delete; find victim $_", "expansion");
    refused("echo '$(touch P)'; echo \"${_@P}\"", "expansion");
    refused("cargo clippy --fix --allow-dirty", "cargo");
    refused("node --test --test-reporter=/tmp/x.mjs", "node-test");
    refused("node --test --test-reporter ./x.mjs", "node-test");
    allowed("git rebase origin/main");
    allowed("git commit -m 'fix: a::b --exec'");
    allowed("git fetch --prune origin");
    allowed("node --test --test-reporter=spec a.test.ts");
    allowed("node --test --test-reporter tap a.test.ts");
    refused("find victim ${_}", "expansion");
    refused("echo ${x:=y}", "expansion");
    refused("echo ${!x}", "expansion");
    refused("echo ${x:-${_}}", "expansion");
    allowed("git -c user.email=\"${EMAIL:-w@x.example}\" commit -m a");
    allowed("ls $HOME/src \"$PWD\" $TMPDIR/x");
    allowed("cargo test; echo \"rc=$? ${PIPESTATUS[0]}\"");
}

/// The line is read by the same parser as the command guard's.
#[test]
fn the_line_is_read_as_bash_reads_it() {
    refused("echo \\ #; rm x", "syntax");
    refused("echo $'a\\'b'; rm x #'", "program");
    refused("ls | cat\necho\nrm x 2>/dev/null | cat", "program");
    refused("for f in a; do rm $f; done", "program");
    refused("if true; then ls; fi", "program");
    refused("f() { ls; }", "brace");
    refused("[[ -f x ]]", "program");
    refused("((x=1))", "subshell");
    refused("ls <(rm x)", "substitution");
    refused("ls $((1+1))", "substitution");
    refused("a=(b c)", "assignment");
    allowed("echo $'it\\'s'");
    allowed("grep 'a|b;c' x");
    allowed("ls 2>&-");
}
