//! What the tab's git calls do to the repository and where they go: locks, `core.fsmonitor`, a password question, a
//! slow hook, branch and tag names, the remote of a push, the repository of a push after a commit.

use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::act::{self, Act};
use super::tests::{ch, cloned_repo, git, key, render_at, repo, session_only, settle, view_of, write};
use super::*;
use crate::panel::side::SideView;

fn out(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .expect("git runs");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A shell script at `path` that git can run.
#[cfg(unix)]
fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

#[cfg(unix)]
#[test]
fn the_push_after_a_commit_goes_to_the_repository_that_was_committed() {
    let (first_origin, first) = cloned_repo();
    let (second_origin, second) = cloned_repo();
    write(second.path(), "a.txt", "not yet for others\n");
    git(second.path(), &["commit", "-q", "-am", "kept here"]);
    script(&first.path().join(".git/hooks/pre-commit"), "sleep 2");
    write(first.path(), "a.txt", "one\n");
    git(first.path(), &["add", "-A"]);
    let mut view = view_of(first.path());
    view.on_key(ch('c'));
    view.message.on_paste("the first one's commit");
    view.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL));
    // The tab moves to the second repository while the hook runs.
    view.set_sources(session_only(second.path().to_path_buf()));
    view.refresh();
    settle(&mut view);
    let pushed = |origin: &Path| out(origin, &["log", "-1", "--format=%s", "main"]);
    assert_eq!(pushed(first_origin.path()), "the first one's commit");
    assert_eq!(
        pushed(second_origin.path()),
        "init",
        "nothing of the second was published"
    );
    assert_eq!(view.commit, None, "the second's last commit is not the one that landed");
}

#[cfg(unix)]
#[test]
fn a_write_that_runs_out_of_time_leaves_no_lock() {
    let dir = repo();
    // `git add` holds the lock while the filter runs.
    git(dir.path(), &["config", "filter.slow.clean", "sleep 6; cat"]);
    write(dir.path(), ".gitattributes", "a.txt filter=slow\n");
    write(dir.path(), "a.txt", "changed\n");
    let late = status::git(dir.path(), &["add", "a.txt"], Duration::from_secs(2)).expect_err("too slow");
    assert!(late.contains("timed out"), "{late}");
    assert!(!dir.path().join(".git/index.lock").exists(), "git removed its lock");
}

#[cfg(unix)]
#[test]
fn a_write_that_runs_out_of_time_ends_its_hook() {
    let dir = repo();
    script(
        &dir.path().join(".git/hooks/pre-commit"),
        "sleep 6 && touch hook-finished",
    );
    write(dir.path(), "a.txt", "changed\n");
    git(dir.path(), &["add", "-A"]);
    let late = status::git(dir.path(), &["commit", "-m", "x"], Duration::from_secs(2)).expect_err("too slow");
    assert!(late.contains("timed out"), "{late}");
    thread::sleep(Duration::from_secs(5));
    assert!(!dir.path().join("hook-finished").exists(), "the hook was ended too");
}

#[cfg(unix)]
#[test]
fn reads_do_not_run_the_program_of_core_fsmonitor() {
    let dir = repo();
    let marker = dir.path().join(".git/ran");
    let program = dir.path().join(".git/monitor");
    script(&program, &format!("touch '{}'", marker.display()));
    git(dir.path(), &["config", "core.fsmonitor", &program.to_string_lossy()]);
    git(dir.path(), &["status", "--short"]);
    assert!(marker.exists(), "git itself runs it");
    std::fs::remove_file(&marker).expect("remove");
    let _ = crate::git_status::read(dir.path());
    status::read(dir.path()).expect("a status");
    assert!(!marker.exists(), "no read of the app runs it");
}

#[test]
fn reads_leave_the_index_of_a_touched_file_alone() {
    let dir = repo();
    // A new time with the same content: `git status` and `git diff` would rewrite the index under `index.lock`.
    let file = std::fs::File::options()
        .write(true)
        .open(dir.path().join("a.txt"))
        .expect("open");
    file.set_modified(std::time::SystemTime::now() - Duration::from_hours(1))
        .expect("touch");
    let index = || std::fs::read(dir.path().join(".git/index")).expect("index");
    let before = index();
    status::read(dir.path()).expect("a status");
    for args in [["status", "--porcelain"].as_slice(), &["diff"]] {
        status::git(dir.path(), args, status::TIMEOUT).expect("read");
        assert_eq!(index(), before, "{args:?} rewrote the index");
    }
}

#[test]
fn a_remote_that_wants_a_password_fails_at_once_and_does_not_ask_on_the_terminal() {
    use std::io::{Read, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/repo.git", server.local_addr().expect("address"));
    thread::spawn(move || {
        for mut stream in server.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"\r\nContent-Length: 0\r\n\
                  Connection: close\r\n\r\n",
            );
        }
    });
    let dir = repo();
    // No helper and no askpass program of the machine's: what is left to ask on is the terminal.
    git(dir.path(), &["config", "credential.helper", ""]);
    git(dir.path(), &["config", "core.askPass", ""]);
    let refused = status::git(dir.path(), &["ls-remote", &url], Duration::from_secs(30)).expect_err("no login");
    assert!(refused.contains("terminal prompts disabled"), "{refused}");
}

#[test]
fn a_git_failure_is_said_and_does_not_read_as_no_repository() {
    let dir = repo();
    let sources = session_only(dir.path().to_path_buf());
    let top = status::toplevel(dir.path()).expect("git answers");
    assert!(top.is_some());
    assert_eq!(
        status::toplevel(&dir.path().join(".git")),
        Ok(None),
        "no work tree there"
    );
    let outside = tempfile::tempdir().expect("tempdir");
    assert_eq!(status::toplevel(outside.path()), Ok(None));
    assert_eq!(
        repos::resolve(&session_only(outside.path().join("deleted")), None),
        Ok(None)
    );

    let mut view = view_of(dir.path());
    let config = dir.path().join(".git/config");
    let good = std::fs::read_to_string(&config).expect("config");
    write(dir.path(), ".git/config", "[core\n");
    assert!(repos::resolve(&sources, None).is_err());
    view.refresh();
    settle(&mut view);
    assert_eq!(view.outside, None, "not offered `git init`");
    let error = view.error.clone().expect("the reason");
    assert!(error.contains("config"), "{error}");

    // The next good read takes the red row away.
    write(dir.path(), ".git/config", &good);
    view.refresh();
    // Nothing else changed, and the screen is still drawn again for the row that goes.
    let mut redraw = false;
    let deadline = Instant::now() + Duration::from_secs(20);
    while view.in_flight() {
        assert!(Instant::now() < deadline, "the read did not finish");
        redraw |= view.tick(Instant::now(), true);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(redraw);
    assert_eq!(view.error, None);
}

#[test]
fn a_branch_that_shares_its_name_with_a_tag_can_be_used() {
    let dir = repo();
    git(dir.path(), &["tag", "foo"]);
    git(dir.path(), &["switch", "-q", "-c", "foo"]);
    write(dir.path(), "new.txt", "new\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "on foo"]);
    let read = branches::read(dir.path()).expect("branches");
    let names: Vec<&str> = read.local.iter().map(|branch| branch.name.as_str()).collect();
    assert_eq!(names, ["foo", "main"]);
    assert_eq!(status::read(dir.path()).expect("status").branch, "foo");
    // The long name only where the tag is in the way.
    assert_eq!(branches::revision(dir.path(), "foo"), "refs/heads/foo");
    assert_eq!(branches::revision(dir.path(), "main"), "main");
    git(dir.path(), &["tag", "only-a-tag"]);
    assert_eq!(branches::revision(dir.path(), "only-a-tag"), "only-a-tag");

    act::run(dir.path(), &Act::Switch("main".to_owned())).expect("away");
    write(dir.path(), "a.txt", "main\n");
    git(dir.path(), &["commit", "-q", "-am", "on main"]);
    let compared = compare::read(dir.path(), "foo", "main").expect("compare");
    assert_eq!(compared.ahead.len(), 1, "the branch, not the tag: {compared:?}");
    let query = graph::Query {
        filter: graph::Filter::All,
        count: 10,
        skip: 0,
        lit: Some("foo".to_owned()),
    };
    let commits = graph::read(dir.path(), &query, &[]).expect("graph");
    assert!(commits.iter().any(|commit| commit.lit && commit.subject == "on foo"));

    act::run(dir.path(), &Act::Merge("foo".to_owned())).expect("merge");
    assert!(
        dir.path().join("new.txt").exists(),
        "the branch was merged, not the tag"
    );
    assert_eq!(out(dir.path(), &["log", "-1", "--format=%s"]), "Merge branch 'foo'");

    act::run(dir.path(), &Act::Switch("foo".to_owned())).expect("switch");
    act::run(dir.path(), &Act::Rebase("main".to_owned())).expect("rebase");
}

#[test]
fn a_rebase_and_a_push_take_the_branch_and_not_the_tag_of_its_name() {
    let (origin, dir) = cloned_repo();
    // The tag stays on the first commit; the branch goes on.
    git(dir.path(), &["tag", "foo"]);
    git(dir.path(), &["switch", "-q", "-c", "foo"]);
    write(dir.path(), "new.txt", "new\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "on foo"]);
    git(dir.path(), &["switch", "-q", "main"]);
    act::run(dir.path(), &Act::Rebase("foo".to_owned())).expect("rebase");
    assert_eq!(out(dir.path(), &["log", "-1", "--format=%s"]), "on foo");
    let push = Act::PushBranch {
        remote: "origin".to_owned(),
        branch: "foo".to_owned(),
        set_upstream: false,
    };
    act::run(dir.path(), &push).expect("git refuses a name that is two things");
    assert_eq!(
        out(origin.path(), &["log", "-1", "--format=%s", "refs/heads/foo"]),
        "on foo"
    );
    assert_eq!(out(origin.path(), &["tag"]), "", "the tag stays here");
}

#[test]
fn a_push_from_the_menu_goes_to_the_branch_remote_and_keeps_its_upstream() {
    let (_origin, dir) = cloned_repo();
    let fork = tempfile::tempdir().expect("tempdir");
    git(fork.path(), &["init", "-q", "--bare"]);
    git(dir.path(), &["remote", "add", "fork", &fork.path().to_string_lossy()]);
    git(dir.path(), &["push", "-q", "fork", "main"]);
    git(dir.path(), &["branch", "solo"]);
    let mut view = view_of(dir.path());
    let asked = |view: &mut GitView, branch: &str| {
        view.run_action(branch_ops::Action::Push(branch.to_owned()));
        let confirm = view.confirm.take().expect("asked first");
        (confirm.question.clone(), confirm.options[0].act.clone())
    };
    let push = |remote: &str, branch: &str, set_upstream: bool| Act::PushBranch {
        remote: remote.to_owned(),
        branch: branch.to_owned(),
        set_upstream,
    };
    let (question, write_act) = asked(&mut view, "main");
    assert_eq!(question, "push main to origin");
    assert_eq!(write_act, push("origin", "main", false));
    assert_eq!(asked(&mut view, "solo").1, push("origin", "solo", true));
    act::run(dir.path(), &push("fork", "main", false)).expect("push");
    assert_eq!(
        out(dir.path(), &["rev-parse", "--abbrev-ref", "main@{upstream}"]),
        "origin/main"
    );
    act::run(dir.path(), &push("fork", "solo", true)).expect("push");
    assert_eq!(
        out(dir.path(), &["rev-parse", "--abbrev-ref", "solo@{upstream}"]),
        "fork/solo"
    );

    // The push box of a branch without an upstream names the same remote.
    git(dir.path(), &["switch", "-q", "-c", "new"]);
    git(dir.path(), &["config", "remote.pushDefault", "fork"]);
    view.refresh();
    settle(&mut view);
    assert_eq!(view.branches.as_ref().expect("branches").push_remote("new"), "fork");
    view.on_key(ch('P'));
    let boxed = view.boxed.as_ref().expect("the push box");
    assert!(format!("{boxed:?}").contains("fork/new"), "{boxed:?}");
}

#[test]
fn a_push_without_a_configured_remote_takes_origin_else_the_first() {
    let remote = |name: &str| branches::Remote {
        name: name.to_owned(),
        branches: Vec::new(),
    };
    let mut all = branches::Branches {
        local: branches::parse_branches("here\t\t\t.\t.\n"),
        remotes: vec![remote("fork"), remote("origin")],
    };
    assert_eq!(all.local[0].push_remote, None, "`.` is this repository");
    assert_eq!(all.local[0].upstream_remote.as_deref(), Some("."));
    assert_eq!(all.push_remote("here"), "origin");
    all.remotes.pop();
    assert_eq!(all.push_remote("here"), "fork");
    all.remotes.clear();
    assert_eq!(all.push_remote("here"), "origin");
    // Each branch has its own.
    all.local = branches::parse_branches("here\t\t\tmine\t\nthere\t\t\ttheirs\t\n");
    assert_eq!(
        (all.push_remote("here"), all.push_remote("there")),
        ("mine".to_owned(), "theirs".to_owned())
    );
}

#[cfg(unix)]
#[test]
fn a_stash_that_fails_part_way_says_where_the_work_is() {
    use std::os::unix::fs::PermissionsExt;
    let dir = repo();
    git(dir.path(), &["branch", "other"]);
    write(dir.path(), "locked/u.txt", "u\n");
    write(dir.path(), "a.txt", "work\n");
    let locked = dir.path().join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    let failed = act::run(dir.path(), &Act::StashSwitch("other".to_owned()));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let failed = failed.expect_err("the stash cannot remove the file");
    let stashes = out(dir.path(), &["stash", "list"]);
    assert!(
        stashes.is_empty() || failed.contains("stash@{0}"),
        "a stash was left and not named: {failed}"
    );
}

#[test]
fn the_red_row_shows_the_line_that_says_what_went_wrong() {
    let rejected = "To ../o.git\n ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs";
    assert_eq!(telling_line(rejected), "! [rejected]        main -> main (fetch first)");
    let merge = "Auto-merging a.txt\nCONFLICT (content): Merge conflict in a.txt";
    assert_eq!(telling_line(merge), "CONFLICT (content): Merge conflict in a.txt");
    assert_eq!(telling_line("warning: x\nfatal: no\n"), "fatal: no");
    assert_eq!(telling_line("\n  plain words\nmore"), "plain words");

    let dir = repo();
    let mut view = view_of(dir.path());
    view.write_failed(&Act::Push, rejected, false);
    let buf = render_at(&mut view, 36, 20);
    let text: String = buf.content().iter().map(ratatui::buffer::Cell::symbol).collect();
    for word in ["[rejected]", "(fetch", "first)"] {
        assert!(text.contains(word), "{word} is cut off:\n{text}");
    }
}

#[test]
fn a_key_while_another_write_runs_says_so_and_keeps_the_question() {
    let dir = repo();
    write(dir.path(), "a.txt", "changed\n");
    let mut view = view_of(dir.path());
    view.select(Row::File {
        group: Group::Changed,
        index: 0,
    });
    view.on_key(ch('x'));
    view.running = Some(Act::Fetch);
    view.on_key(ch('y'));
    assert!(view.confirm.is_some(), "the question waits");
    let busy = "git fetch is still running: try again when it is done";
    assert_eq!(view.warning.as_deref(), Some(busy));
    view.confirm = None;
    for press in [ch(' '), ch('a')] {
        view.warning = None;
        view.on_key(press);
        assert_eq!(view.warning.as_deref(), Some(busy), "{press:?}");
    }
    view.warning = None;
    view.on_key(ch('c'));
    view.message.on_paste("m");
    view.on_key(key(KeyCode::Enter));
    assert_eq!(view.warning.as_deref(), Some(busy));
    view.warning = None;
    view.message_focus = false;
    view.on_key(ch('B'));
    view.on_key(key(KeyCode::Enter));
    view.on_key(ch('z'));
    view.on_key(key(KeyCode::Enter));
    assert_eq!(view.warning.as_deref(), Some(busy));
    assert!(view.prompt.is_some(), "the name waits");
}

#[test]
fn text_typed_while_a_commit_runs_stays_in_the_box() {
    let dir = repo();
    write(dir.path(), "a.txt", "changed\n");
    git(dir.path(), &["add", "-A"]);
    let mut view = view_of(dir.path());
    view.on_key(ch('c'));
    view.message.on_paste("first");
    view.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::ALT));
    view.on_key(key(KeyCode::Enter));
    for c in " and more".chars() {
        view.on_key(ch(c));
    }
    settle(&mut view);
    assert_eq!(out(dir.path(), &["log", "-1", "--format=%s"]), "first");
    assert_eq!(view.message.message(), "first and more");
    assert_eq!(
        view.message.options(),
        (false, false),
        "the toggles were for the commit"
    );
    assert!(view.message_focus, "the keys stay where the typing is");
}

#[test]
fn the_graph_of_my_commits_does_not_wait_for_the_others() {
    let commit = |hash: &str, parent: &str| graph::Commit {
        hash: hash.to_owned(),
        short: hash.to_owned(),
        parents: vec![parent.to_owned()],
        refs: Vec::new(),
        author: "test".to_owned(),
        when: 0,
        subject: hash.to_owned(),
        lit: false,
    };
    // Two authors in turn: every parent of mine is the other's commit, which is not listed.
    let mine = [commit("e", "d"), commit("c", "b"), commit("a", "root")];
    assert_eq!(graph::layout(&mine).iter().map(graph::Node::width).max(), Some(3));
    assert_eq!(
        graph::layout_listed(&mine).iter().map(graph::Node::width).max(),
        Some(1)
    );
    let listed = [commit("c", "a"), commit("a", "root")];
    assert!(graph::layout_listed(&listed)[0].below, "a listed parent is joined");

    let dir = repo();
    let mut view = view_of(dir.path());
    view.graph_filter = graph::Filter::Mine;
    for index in 0..3 {
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", &format!("mine {index}")],
        );
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "--author=other <o@x>", "-m", "theirs"],
        );
    }
    view.refresh();
    settle(&mut view);
    assert_eq!(view.graph.iter().map(graph::Node::width).max(), Some(1));
}

#[test]
fn a_user_name_with_brackets_and_a_file_called_head_do_not_empty_the_graph() {
    let dir = repo();
    git(dir.path(), &["config", "user.name", "me [work]"]);
    write(dir.path(), "HEAD", "x\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "--author=me [work] <m@x>", "-m", "mine"]);
    let query = graph::Query {
        filter: graph::Filter::Mine,
        count: 10,
        skip: 0,
        lit: None,
    };
    let commits = graph::read(dir.path(), &query, &[]).expect("graph");
    assert_eq!(commits.len(), 1, "{commits:?}");
}

#[test]
fn a_lit_branch_that_is_deleted_leaves_the_commits_listed() {
    let dir = repo();
    git(dir.path(), &["branch", "feat/x"]);
    let mut view = view_of(dir.path());
    view.toggle_graph_branch("feat/x".to_owned());
    settle(&mut view);
    assert_eq!(view.graph_lit.as_deref(), Some("feat/x"), "it is there");
    git(dir.path(), &["branch", "-D", "feat/x"]);
    view.refresh();
    settle(&mut view);
    assert_eq!(view.graph_commits.len(), 1);
    assert_eq!(view.graph_lit, None);

    // Another repository: its `main` is not the branch that was lit.
    view.toggle_graph_branch("main".to_owned());
    settle(&mut view);
    let other = repo();
    view.set_sources(session_only(other.path().to_path_buf()));
    view.refresh();
    settle(&mut view);
    assert_eq!(view.graph_lit, None);
}
