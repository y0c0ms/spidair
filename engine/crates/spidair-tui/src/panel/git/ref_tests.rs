//! Tests of the names the Git tab reads: branches that share a name with a tag or a file, that are gone, or that have no
//! commit yet, and authors whose name reads as a pattern.

use std::path::Path;
use std::time::Instant;

use crossterm::event::KeyCode;

use super::tests::{ch, cloned_repo, git, key, render_at, repo, screen, settle, view_of, write};
use super::*;
use crate::panel::side::SideView;

fn commit(dir: &Path, name: &str) {
    write(dir, name, "x\n");
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", name]);
}

fn subjects(view: &GitView) -> Vec<&str> {
    view.graph_commits
        .iter()
        .map(|commit| commit.subject.as_str())
        .collect()
}

/// `main` with `init` and `second`, a branch `v1` with `on the branch`, and a tag `v1` on `init`.
fn branch_and_tag() -> tempfile::TempDir {
    let dir = repo();
    git(dir.path(), &["tag", "v1"]);
    git(dir.path(), &["switch", "-q", "-c", "v1"]);
    commit(dir.path(), "on the branch");
    git(dir.path(), &["switch", "-q", "main"]);
    commit(dir.path(), "second");
    dir
}

#[test]
fn the_graph_survives_the_branch_it_lights() {
    let dir = repo();
    git(dir.path(), &["branch", "gone"]);
    let mut view = view_of(dir.path());
    view.toggle_graph_branch("gone".to_owned());
    settle(&mut view);
    assert_eq!(subjects(&view), ["init"]);
    git(dir.path(), &["branch", "-D", "gone"]);
    view.refresh();
    settle(&mut view);
    assert_eq!(subjects(&view), ["init"], "the commits are still there");
    assert_eq!(view.graph_lit, None, "and nothing is dimmed for a branch that is not");
}

#[test]
fn a_file_named_head_does_not_empty_the_graph() {
    let dir = repo();
    commit(dir.path(), "HEAD");
    assert_eq!(subjects(&view_of(dir.path())), ["HEAD", "init"]);
}

#[test]
fn a_branch_without_a_commit_has_its_name_and_the_others_history() {
    let dir = repo();
    git(dir.path(), &["switch", "-q", "--orphan", "fresh"]);
    let mut view = view_of(dir.path());
    let shown = screen(&render_at(&mut view, 80, 20));
    assert!(shown.contains("· fresh"), "{shown}");
    assert_eq!(subjects(&view), ["init"]);
}

#[test]
fn mine_finds_an_author_whose_name_reads_as_a_pattern() {
    let dir = repo();
    git(dir.path(), &["config", "user.name", "helper[bot]"]);
    git(
        dir.path(),
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "by the bot",
            "--author",
            "helper[bot] <b@example.com>",
        ],
    );
    let query = graph::Query {
        filter: graph::Filter::Mine,
        count: 10,
        skip: 0,
        lit: None,
    };
    let mine = graph::read(dir.path(), &query, &[]).expect("reads");
    assert_eq!(
        mine.iter().map(|commit| commit.subject.as_str()).collect::<Vec<_>>(),
        ["by the bot"]
    );
}

#[test]
fn a_branch_that_shares_its_name_with_a_tag_is_the_branch() {
    let dir = branch_and_tag();
    let compare = compare::read(dir.path(), "v1", "main").expect("reads");
    assert_eq!(compare.ahead.len(), 1, "the branch's commit, not the tag's none");
    let mut view = view_of(dir.path());
    let names: Vec<_> = view
        .branches
        .iter()
        .flat_map(|all| &all.local)
        .map(|branch| &branch.name)
        .collect();
    assert_eq!(names, ["main", "v1"]);
    view.focus_tree();
    view.select(Row::Branch(1));
    view.on_key(ch('m'));
    view.on_key(ch('m'));
    view.on_key(key(KeyCode::Enter));
    settle(&mut view);
    assert_eq!(view.error, None);
    assert!(
        dir.path().join("on the branch").exists(),
        "the branch is merged, not the tag"
    );
    view.select(Row::Branch(1));
    view.on_key(ch('S'));
    settle(&mut view);
    assert_eq!(view.error, None);
    assert_eq!(view.status.as_ref().map(|status| status.branch.as_str()), Some("v1"));
}

#[test]
fn the_push_and_pull_boxes_count_only_what_they_move() {
    use status::Toward;
    let (origin, dir) = cloned_repo();
    commit(origin.path(), "theirs");
    commit(dir.path(), "ours");
    let summary = |toward| {
        let read = status::summary(dir.path(), toward, Some("origin/main")).expect("reads");
        (read.commits, read.files, read.added, read.removed)
    };
    assert_eq!(summary(Toward::Pull), (0, 0, 0, 0), "nothing is fetched yet");
    git(dir.path(), &["fetch", "-q"]);
    assert_eq!(summary(Toward::Pull), (1, 1, 1, 0), "their file, not ours taken away");
    assert_eq!(summary(Toward::Push), (1, 1, 1, 0), "our file, not theirs taken away");
}

#[cfg(unix)]
#[test]
fn the_compare_names_a_file_with_a_quote_as_it_is() {
    let dir = repo();
    git(dir.path(), &["switch", "-q", "-c", "feat"]);
    commit(dir.path(), "say \"hi\"\t.txt");
    let compare = compare::read(dir.path(), "feat", "main").expect("reads");
    assert_eq!(
        compare.files.first().map(|file| file.path.as_str()),
        Some("say \"hi\"\t.txt")
    );
}

#[test]
fn the_push_box_counts_one_commit_and_one_file_as_one() {
    let (_origin, dir) = cloned_repo();
    commit(dir.path(), "ours");
    let mut view = view_of(dir.path());
    view.on_key(ch('P'));
    settle(&mut view);
    let theme = crate::theme::Theme::default();
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let cx = crate::panel::side::RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: view.icons,
    };
    view.overlay().expect("the push box").render(area, &mut buf, &cx);
    let shown = screen(&buf);
    assert!(shown.contains("1 commit · 1 file · +1 -0"), "{shown}");
}

#[test]
fn a_line_that_only_says_where_is_passed_over_for_the_reason() {
    assert_eq!(telling_line("To ../o.git\nthe remote hung up"), "the remote hung up");
    assert_eq!(telling_line("To ../o.git"), "To ../o.git", "it is all there is");
}
