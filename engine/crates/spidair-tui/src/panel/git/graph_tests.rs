//! Tests of the Git tab's commit graph: the reads of a real fixture (refs, the page on scroll), the keys (`g`, `enter`,
//! `F`, `/`), the commit menu, the wheel over the graph, the two modes of the tab, and the commit box's `+`/`-` and rule
//! drag in the changes mode.

use std::path::Path;

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::graph::{self, Commit, Filter, Ref};
use super::tests::{ch, git, key, render_at, sample_view, screen, settle, view_of, write};
use super::view::Canvas;
use super::*;
use crate::panel::settings::GitGraph;
use crate::panel::side::{RenderCtx, SideView};
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};
use ratatui::buffer::Buffer;
use std::thread;
use std::time::{Duration, Instant};

/// A commit of the sample graph, with the given parents.
fn commit(hash: &str, parents: &[&str], subject: &str) -> Commit {
    Commit {
        hash: hash.to_owned(),
        short: hash.chars().take(7).collect(),
        parents: parents.iter().map(|p| (*p).to_owned()).collect(),
        refs: Vec::new(),
        author: "test".to_owned(),
        // A time after now: every age reads `now`, so the snapshots do not change with the clock.
        when: 4_102_444_800,
        subject: subject.to_owned(),
        lit: false,
    }
}

/// A view on the mock's data with a small graph loaded: a merge of `feat` into `main`.
fn view_with_graph() -> GitView {
    let mut view = sample_view();
    let commits = [
        commit("1111111aaaa", &["2222222bbbb", "3333333cccc"], "merge feat"),
        commit("2222222bbbb", &["4444444dddd"], "main one"),
        commit("3333333cccc", &["4444444dddd"], "fix the keys"),
        commit("4444444dddd", &[], "init"),
    ];
    view.graph_commits = commits.to_vec();
    view.graph = graph::layout(&view.graph_commits);
    view
}

/// A repository with `count` empty commits on `main`, the first one `init`.
fn repo_with_commits(count: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "test"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    write(dir.path(), "a.txt", "a\n");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-q", "-m", "init"]);
    for index in 1..count {
        git(
            dir.path(),
            &["commit", "-q", "--allow-empty", "-m", &format!("c{index}")],
        );
    }
    dir
}

#[test]
fn the_graph_reads_a_repository_with_its_refs_and_its_head() {
    let dir = repo_with_commits(3);
    git(dir.path(), &["tag", "v1"]);
    let page = graph::read(
        dir.path(),
        &graph::Query {
            filter: Filter::All,
            count: 10,
            skip: 0,
            lit: None,
        },
        &[],
    )
    .expect("reads");
    assert_eq!(page.len(), 3, "every commit of the repository");
    assert_eq!(page[0].subject, "c2", "newest first");
    assert!(page[0].refs.contains(&Ref::Head), "HEAD names the newest commit");
    assert!(page[0].refs.contains(&Ref::Local("main".to_owned())));
    assert!(
        page[0].refs.contains(&Ref::Tag("v1".to_owned())),
        "the tag names the newest commit"
    );
}

#[test]
fn the_graph_pages_on_scroll_and_a_refresh_keeps_the_commits_already_loaded() {
    let dir = repo_with_commits(graph::PAGE + 5);
    let mut view = view_of(dir.path());
    assert_eq!(view.graph_commits.len(), graph::PAGE, "the first page is bounded");
    assert!(view.graph_more, "more commits follow it");

    // Moving past the last loaded row asks for the next page; the read lands and appends it.
    view.graph_cursor = graph::PAGE - 1;
    assert!(view.graph_move(true));
    settle(&mut view);
    assert_eq!(view.graph_commits.len(), graph::PAGE + 5, "the second page is appended");
    assert!(!view.graph_more, "and nothing follows it");
    assert_eq!(
        view.graph.len(),
        view.graph_commits.len(),
        "the lanes cover every loaded commit"
    );

    view.refresh();
    settle(&mut view);
    assert_eq!(view.graph_commits.len(), graph::PAGE + 5, "a refresh keeps both pages");
}

#[test]
fn g_focuses_the_graph_and_enter_opens_the_commit_in_the_main_view() {
    let mut view = view_with_graph();
    assert!(view.on_key(ch('g')));
    assert!(view.graph_focus);
    assert!(
        view.on_key(key(KeyCode::Down)),
        "j and the arrows move the graph cursor now"
    );
    assert_eq!(view.graph_cursor, 1);
    assert!(view.on_key(key(KeyCode::Enter)));
    match view.take_request() {
        Some(ViewRequest::OpenCommit { hash, subject, .. }) => {
            assert_eq!(hash, "2222222bbbb");
            assert_eq!(subject, "main one");
        }
        other => panic!("unexpected request: {other:?}"),
    }
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(!view.graph_focus, "esc hands the keys back to the list");
}

#[test]
fn f_cycles_the_filter_and_a_branch_click_lights_that_branch() {
    let mut view = view_with_graph();
    assert!(view.on_key(ch('F')));
    assert_eq!(view.graph_filter, Filter::Current);
    assert!(view.on_key(ch('F')));
    assert_eq!(view.graph_filter, Filter::Mine);
    assert!(view.on_key(ch('F')));
    assert_eq!(view.graph_filter, Filter::All);
    view.focus_tree();
    view.select(Row::Branch(1));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(view.graph_lit.as_deref(), Some("feat/edit-view"), "the branch is lit");
    assert_eq!(view.graph_filter, Filter::All, "the filter stays as it was");
    assert!(matches!(view.take_request(), Some(ViewRequest::OpenCompare { .. })));
    assert!(view.on_key(key(KeyCode::Enter)));
    assert_eq!(
        view.graph_lit, None,
        "a second click on the lit branch puts the graph back to plain"
    );

    assert_a_click_lights_the_branch(&mut view);
}

fn assert_a_click_lights_the_branch(view: &mut GitView) {
    // The mouse does the same.
    render_at(view, 52, 40);
    let row = view
        .hits
        .iter()
        .find(|(_, drawn)| *drawn == Row::Branch(1))
        .map(|(y, _)| *y)
        .expect("the branch row is drawn");
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 6,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    assert!(view.on_mouse(click, Rect::new(0, 0, 52, 40), Wheel::default()));
    assert_eq!(view.graph_lit.as_deref(), Some("feat/edit-view"), "a click lights it");
}

#[test]
fn a_lit_branch_flags_its_history_and_leaves_the_other_commits_plain() {
    let dir = repo_with_commits(2);
    git(dir.path(), &["checkout", "-q", "-b", "side"]);
    git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "side one"]);
    git(dir.path(), &["checkout", "-q", "main"]);
    git(dir.path(), &["commit", "-q", "--allow-empty", "-m", "main two"]);
    let page = graph::read(
        dir.path(),
        &graph::Query {
            filter: Filter::All,
            count: 10,
            skip: 0,
            lit: Some("side".to_owned()),
        },
        &[],
    )
    .expect("reads");
    let lit = |subject: &str| page.iter().find(|c| c.subject == subject).map(|c| c.lit);
    assert_eq!(lit("side one"), Some(true), "the branch's own tip");
    assert_eq!(lit("c1"), Some(true), "the fork's history is the branch's too");
    assert_eq!(lit("main two"), Some(false), "a commit only main has is not lit");
    let plain = graph::read(
        dir.path(),
        &graph::Query {
            filter: Filter::All,
            count: 10,
            skip: 0,
            lit: None,
        },
        &[],
    )
    .expect("reads");
    assert!(plain.iter().all(|c| !c.lit), "no branch lit, nothing flagged");
}

#[test]
fn slash_searches_the_loaded_commits_by_subject_and_author() {
    let mut view = view_with_graph();
    view.graph_commits[1].author = "Grace".to_owned();
    view.graph = graph::layout(&view.graph_commits);
    view.graph_focus = true;
    assert!(view.on_key(ch('/')));
    for c in "keys".chars() {
        assert!(view.on_key(ch(c)));
    }
    assert_eq!(view.graph_shown(), vec![2], "only the fix commit matches");
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(
        view.graph_search.is_empty() && !view.graph_typing,
        "esc drops the search"
    );
    assert!(view.on_key(ch('/')));
    for c in "grace".chars() {
        assert!(view.on_key(ch(c)));
    }
    assert_eq!(view.graph_shown(), vec![1], "the author matches too");
}

#[test]
fn the_commit_menu_offers_its_verbs_and_copy_hash_copies_the_full_hash() {
    let mut view = view_with_graph();
    view.graph_focus = true;
    view.graph_cursor = 1;
    assert!(view.on_key(ch('m')));
    let keys: Vec<char> = view
        .menu
        .as_ref()
        .expect("opened")
        .items
        .iter()
        .map(|item| item.key)
        .collect();
    assert_eq!(keys, vec!['c', 'b', 'p', 'v', 'y']);
    assert!(view.on_key(ch('y')));
    assert!(matches!(view.take_request(), Some(ViewRequest::CopyText(hash)) if hash == "2222222bbbb"));
}

#[test]
fn revert_and_cherry_pick_from_the_commit_menu_ask_first() {
    let mut view = view_with_graph();
    view.graph_focus = true;
    view.graph_cursor = 1;
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('v')));
    assert!(view.running.is_none(), "a revert waits for the answer");
    assert!(view.confirm.as_ref().is_some_and(|c| c.question == "revert 2222222"));
    assert!(view.on_key(ch('n')));
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('p')));
    assert!(
        view.confirm
            .as_ref()
            .is_some_and(|c| c.question.starts_with("cherry-pick 2222222"))
    );
}

#[test]
fn checkout_detached_refuses_a_dirty_tree_and_branch_here_names_the_branch_at_the_commit() {
    let mut view = view_with_graph();
    view.graph_focus = true;
    view.graph_cursor = 1;
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('c')));
    assert!(view.running.is_none(), "the sample tree is dirty, so nothing switches");
    assert!(view.error.is_some());
    view.error = None;
    view.status.as_mut().expect("status").changed.clear();
    view.status.as_mut().expect("status").untracked.clear();
    assert!(view.on_key(ch('m')));
    assert!(view.on_key(ch('b')));
    assert!(
        view.prompt
            .as_ref()
            .is_some_and(|p| p.naming == branch_ops::Naming::At("2222222bbbb".to_owned()))
    );
    for c in "hotfix".chars() {
        assert!(view.on_key(ch(c)));
    }
    assert!(view.on_key(key(KeyCode::Enter)));
    assert!(matches!(
        view.running.as_ref(),
        Some(act::Act::CreateBranchAt { name, hash }) if name == "hotfix" && hash == "2222222bbbb"
    ));
}

#[test]
fn plus_and_minus_resize_the_commit_box_within_its_bounds() {
    let mut view = view_with_graph();
    view.box_rows = 10;
    assert!(view.on_key(ch('+')));
    assert_eq!(view.box_height(40), 11, "+ makes the box one row taller");
    for _ in 0..40 {
        view.on_key(ch('-'));
    }
    assert_eq!(
        view.box_height(40),
        view::BOX_HEIGHT,
        "the box never shrinks below its minimum"
    );
    assert_eq!(
        view.box_height(7),
        0,
        "and takes no rows where the list would be left under three"
    );
    for _ in 0..60 {
        view.on_key(ch('+'));
    }
    assert_eq!(view.box_height(40), 40 - MIN_LIST, "the box leaves the list its rows");
}

#[test]
fn a_drag_of_the_rule_sets_the_box_height_from_the_pointer() {
    let mut view = view_with_graph();
    view.message_area = Rect::new(0, 20, 52, 10);
    let at = |kind, row| MouseEvent {
        kind,
        column: 3,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    let area = Rect::new(0, 0, 52, 40);
    assert!(view.on_mouse(at(MouseEventKind::Down(MouseButton::Left), 20), area, Wheel::default()));
    assert!(view.dragging, "the box's top rule takes the drag");
    assert!(view.on_mouse(at(MouseEventKind::Drag(MouseButton::Left), 15), area, Wheel::default()));
    assert_eq!(
        view.box_rows, 15,
        "the box is as tall as the pointer's distance to its bottom"
    );
    assert!(view.on_mouse(at(MouseEventKind::Up(MouseButton::Left), 15), area, Wheel::default()));
    assert!(!view.dragging);
}

#[test]
fn the_wheel_over_the_graph_moves_its_cursor_by_the_wheel_step() {
    let mut view = view_with_graph();
    view.graph_area = Rect::new(0, 20, 52, 10);
    let down = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 3,
        row: 22,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    let wheel = Wheel { lines: 1, rows: 2 };
    let list_cursor = view.cursor;
    assert!(view.on_mouse(down, Rect::new(0, 0, 52, 40), wheel));
    assert_eq!(view.graph_cursor, 2, "two rows per wheel event of two rows");
    assert_eq!(view.cursor, list_cursor, "the list keeps its own cursor");
}

#[test]
fn a_click_on_a_commit_row_opens_it_and_a_drawn_row_is_found_by_its_screen_row() {
    let mut view = view_with_graph();
    view.focus_graph();
    let drawn = screen(&render_at(&mut view, 52, 40));
    let line = drawn
        .lines()
        .position(|line| line.contains("main one"))
        .unwrap_or_else(|| panic!("the second commit is drawn:\n{drawn}"));
    let click = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 6,
        row: u16::try_from(line).expect("a screen row"),
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    assert!(view.on_mouse(click, Rect::new(0, 0, 52, 40), Wheel::default()));
    assert!(matches!(view.take_request(), Some(ViewRequest::OpenCommit { hash, .. }) if hash == "2222222bbbb"));
}

#[test]
fn a_missing_repository_is_an_error_not_an_empty_graph() {
    let missing = Path::new("/definitely/not/a/repo");
    assert!(
        graph::read(
            missing,
            &graph::Query {
                filter: Filter::All,
                count: 5,
                skip: 0,
                lit: None,
            },
            &[]
        )
        .is_err()
    );
}

/// The tab drawn at `width` columns with the graph loaded, in one icon set: the screen as text.
fn tab_at(width: u16, icons: IconMode) -> String {
    let mut view = view_with_graph();
    view.focus_graph();
    let theme = Theme::default();
    let area = Rect::new(0, 0, width, 30);
    let mut buf = Buffer::empty(area);
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons,
    };
    view.render(area, &mut buf, &cx);
    screen(&buf)
}

#[test]
fn the_lit_branch_keeps_its_commits_bright_and_dims_the_others() {
    let mut view = view_with_graph();
    view.focus_graph();
    // What the read flags for `main`: its two commits and the fork point, not the feature commit.
    view.graph_commits = view
        .graph_commits
        .iter()
        .map(|c| Commit {
            lit: matches!(c.hash.as_str(), "2222222bbbb" | "4444444dddd"),
            ..c.clone()
        })
        .collect();
    view.graph = graph::layout(&view.graph_commits);
    view.graph_lit = Some("main".to_owned());
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 30);
    let mut buf = Buffer::empty(area);
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    // The subject's first letters: `fix` is the feature commit (dimmed), `main one` is on main (bright).
    let first_cell = |subject: &str| {
        let letters: Vec<String> = subject.chars().map(String::from).collect();
        (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .find(|&(x, y)| {
                letters
                    .iter()
                    .enumerate()
                    .all(|(i, letter)| buf[(x + u16::try_from(i).unwrap_or(0), y)].symbol() == letter)
            })
            .map_or_else(
                || panic!("the subject {subject:?} is drawn:\n{}", screen(&buf)),
                |(x, y)| buf[(x, y)].fg,
            )
    };
    let dim = theme.fg(Token::Dim).fg.expect("the dim text has a colour");
    assert_eq!(first_cell("fix"), dim, "a commit off the lit branch is dimmed");
    assert_ne!(
        first_cell("main one"),
        dim,
        "a commit on the lit branch keeps its colour"
    );
}

#[test]
fn the_tab_with_its_graph_draws_at_36_60_and_100_columns_in_the_unicode_set() {
    insta::assert_snapshot!("git_graph_36_unicode", tab_at(36, IconMode::Unicode));
    insta::assert_snapshot!("git_graph_60_unicode", tab_at(60, IconMode::Unicode));
    insta::assert_snapshot!("git_graph_100_unicode", tab_at(100, IconMode::Unicode));
}

#[test]
fn the_tab_with_its_graph_draws_in_the_ascii_set_without_box_or_symbol_glyphs() {
    let ascii = tab_at(60, IconMode::Ascii);
    insta::assert_snapshot!("git_graph_60_ascii", ascii);
    let picked = tab_at(60, IconMode::Ascii);
    assert!(
        picked.contains("* ") || picked.contains('|'),
        "the graph's dots and lines are ASCII:\n{picked}"
    );
    // The commit box above the graph draws its border in box characters; the graph's own marks must be ASCII.
    assert!(!picked.contains('●') && !picked.contains('═'), "{picked}");
}

/// The terminal's capabilities of a kitty terminal, and of one without any picture protocol.
fn kitty_caps() -> crate::panel::image::Caps {
    crate::panel::image::Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    }
}

#[test]
fn the_graph_is_the_picture_on_a_picture_terminal_unless_the_setting_or_the_env_says_text() {
    use crate::panel::image::ImageMode;
    let mut view = view_with_graph();
    view.graph_env = None;
    view.set_graph_images(ImageMode::Auto, kitty_caps(), GitGraph::Image);
    assert!(
        view.graph_image.is_some(),
        "the default draws the picture on a kitty terminal"
    );

    view.set_graph_images(ImageMode::Auto, crate::panel::image::Caps::default(), GitGraph::Image);
    assert!(
        view.graph_image.is_none(),
        "a terminal without pictures falls back to the text lanes"
    );

    view.set_graph_images(ImageMode::Off, kitty_caps(), GitGraph::Image);
    assert!(view.graph_image.is_none(), "panel.images off keeps the text lanes");

    view.set_graph_images(ImageMode::Auto, kitty_caps(), GitGraph::Text);
    assert!(view.graph_image.is_none(), "panel.gitGraph text forces the text lanes");

    view.graph_env = Some(GitGraph::Text);
    view.set_graph_images(ImageMode::Auto, kitty_caps(), GitGraph::Image);
    assert!(
        view.graph_image.is_none(),
        "SPIDAIR_GIT_GRAPH=text forces the text lanes over the setting"
    );

    view.graph_env = Some(GitGraph::Image);
    view.set_graph_images(ImageMode::Auto, kitty_caps(), GitGraph::Text);
    assert!(
        view.graph_image.is_some(),
        "SPIDAIR_GIT_GRAPH=image draws the picture over the setting"
    );
}

#[test]
fn herdr_is_a_picture_terminal_for_the_graph() {
    use crate::panel::image::{EnvHint, ImageMode, env_hint};
    let herdr = |key: &str| match key {
        "TERM" => Some("xterm-256color".to_owned()),
        "TERM_PROGRAM" => Some("herdr".to_owned()),
        _ => None,
    };
    let EnvHint {
        kitty,
        color,
        truecolor,
    } = env_hint(herdr, false);
    let caps = crate::panel::image::Caps {
        kitty,
        sixel: false,
        color,
        truecolor,
    };
    let mut view = view_with_graph();
    view.graph_env = None;
    view.set_graph_images(ImageMode::Auto, caps, GitGraph::Image);
    assert!(
        view.graph_image.is_some(),
        "a herdr pane (TERM stays xterm-256color) draws the picture"
    );
}

#[test]
fn a_tick_keeps_the_picture_it_drew() {
    let mut view = view_with_graph();
    view.graph_env = None;
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 8);
    let frame = |view: &mut GitView| {
        let mut buf = Buffer::empty(area);
        view.draw_graph(
            area,
            &mut Canvas {
                buf: &mut buf,
                theme: &theme,
            },
        );
        String::from_utf8_lossy(&view.take_graph_image_write().unwrap_or_default()).into_owned()
    };
    view.set_graph_images(crate::panel::image::ImageMode::Auto, kitty_caps(), GitGraph::Image);
    assert!(!view.shows_picture());
    until_transmitted(|| frame(&mut view));
    assert!(view.shows_picture());
    let key = view.graph_image_key;

    view.set_graph_images(crate::panel::image::ImageMode::Auto, kitty_caps(), GitGraph::Image);
    assert_eq!(view.graph_image_key, key, "the same plan keeps the picture on a tick");
    let after_tick = frame(&mut view);
    assert!(
        !after_tick.contains("a=t,"),
        "nothing is transmitted again after a tick: {after_tick}"
    );
    assert!(
        after_tick.contains("a=p,"),
        "the picture is still placed after a tick: {after_tick}"
    );
    view.hide_graph_image();
    assert!(!view.shows_picture());
}

#[test]
fn the_image_graph_puts_the_text_after_the_picture_columns() {
    let mut view = view_with_graph();
    view.set_graph_images(crate::panel::image::ImageMode::Auto, kitty_caps(), GitGraph::Image);
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 8);
    let mut buf = Buffer::empty(area);
    view.draw_graph(
        area,
        &mut Canvas {
            buf: &mut buf,
            theme: &theme,
        },
    );
    // The merge graph is two lanes wide: the picture takes two cells, the first row's hash starts at column 2.
    let first_hash = view.graph[0]
        .commit
        .short
        .chars()
        .next()
        .map(String::from)
        .unwrap_or_default();
    assert_eq!(
        buf[(2, 2)].symbol(),
        first_hash,
        "the text starts after the two picture cells"
    );
    assert_eq!(buf[(0, 2)].symbol(), " ", "the picture cells are left for the image");
    assert!(
        view.graph_image_key.is_some(),
        "the picture was encoded for the rows shown"
    );
}

/// Waits (the worker decodes the picture off the UI thread) until a frame transmits the picture, and returns the escapes
/// of all the frames drawn meanwhile; panics after a minute.
fn until_transmitted(mut frame: impl FnMut() -> String) -> String {
    let deadline = Instant::now() + Duration::from_mins(1);
    let mut written = String::new();
    loop {
        written.push_str(&frame());
        if written.contains("a=t,") {
            return written;
        }
        assert!(Instant::now() < deadline, "the picture was not transmitted");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn moving_the_selection_one_row_keeps_the_picture_and_transmits_nothing() {
    let mut view = view_with_graph();
    view.set_graph_images(crate::panel::image::ImageMode::Auto, kitty_caps(), GitGraph::Image);
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 8);
    let frame = |view: &mut GitView| {
        let mut buf = Buffer::empty(area);
        view.draw_graph(
            area,
            &mut Canvas {
                buf: &mut buf,
                theme: &theme,
            },
        );
        let written = String::from_utf8_lossy(&view.take_graph_image_write().unwrap_or_default()).into_owned();
        (written, buf)
    };
    until_transmitted(|| frame(&mut view).0);
    let key = view.graph_image_key;

    view.graph_cursor = 1;
    let (written, buf) = frame(&mut view);
    assert_eq!(view.graph_image_key, key, "the selection is not in the picture");
    assert!(
        !written.contains("a=t,"),
        "no new transmit for a selection move: {written}"
    );
    assert!(written.contains("a=p,"), "the picture is still placed");
    // The image columns of the selected row (screen row 3 = the second commit) carry the row's background, as its text.
    let selected_row = area.y + 2 + 1;
    assert_eq!(
        buf[(0, selected_row)].bg,
        buf[(5, selected_row)].bg,
        "the picture cells take the selection"
    );
    assert_ne!(
        buf[(0, selected_row)].bg,
        buf[(0, selected_row - 1)].bg,
        "only the selected row is highlighted"
    );

    view.graph_scroll = 1;
    frame(&mut view);
    assert_ne!(view.graph_image_key, key, "scrolling re-renders the picture");
}

#[test]
fn a_font_size_change_draws_the_picture_again_at_the_new_cell_size() {
    let mut view = view_with_graph();
    view.set_graph_images(crate::panel::image::ImageMode::Auto, kitty_caps(), GitGraph::Image);
    let area = Rect::new(0, 0, 60, 8);
    let drawn = [0, 1, 2, 3];
    let frame = |view: &mut GitView, cell: (u16, u16)| {
        let mut buf = Buffer::empty(area);
        view.draw_graph_image(area, &drawn, 2, cell, &mut buf);
        String::from_utf8_lossy(&view.take_graph_image_write().unwrap_or_default()).into_owned()
    };
    until_transmitted(|| frame(&mut view, (10, 20)));
    let key = view.graph_image_key;

    let same = frame(&mut view, (10, 20));
    assert_eq!(view.graph_image_key, key, "the same cell size is the same picture");
    assert!(!same.contains("a=t,"), "nothing is transmitted again: {same}");

    let zoomed = until_transmitted(|| frame(&mut view, (20, 40)));
    assert_ne!(view.graph_image_key, key, "a bigger font is a new picture");
    assert!(zoomed.contains("a=t,"), "the new size is transmitted");
}

/// A history of `count` commits in one lane, newest first, as the Git tab reads it.
fn linear_graph(count: usize) -> GitView {
    let mut view = sample_view();
    let hashes: Vec<String> = (0..count).map(|i| format!("{i:07x}aaaa")).collect();
    view.graph_commits = hashes
        .iter()
        .enumerate()
        .map(|(i, hash)| {
            let parents: Vec<&str> = hashes.get(i + 1).map(String::as_str).into_iter().collect();
            commit(hash, &parents, &format!("commit {i}"))
        })
        .collect();
    view.graph = graph::layout(&view.graph_commits);
    view
}

#[test]
fn holding_j_for_200_steps_sends_one_picture_per_encode() {
    let mut view = linear_graph(300);
    view.set_graph_images(crate::panel::image::ImageMode::Auto, kitty_caps(), GitGraph::Image);
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 8);
    let frame = |view: &mut GitView| {
        let mut buf = Buffer::empty(area);
        view.draw_graph(
            area,
            &mut Canvas {
                buf: &mut buf,
                theme: &theme,
            },
        );
        String::from_utf8_lossy(&view.take_graph_image_write().unwrap_or_default()).into_owned()
    };
    until_transmitted(|| frame(&mut view));

    let (mut encodes, mut transmits, mut bytes) = (0, 0, 0);
    for _ in 0..200 {
        view.graph_move(true);
        let before = view.graph_image_key;
        let mut written = frame(&mut view);
        if view.graph_image_key != before {
            encodes += 1;
            written.push_str(&until_transmitted(|| frame(&mut view)));
        }
        transmits += written.matches("a=t,").count();
        bytes += written.len();
    }
    eprintln!("holding j, 200 steps: {encodes} picture encodes, {transmits} transmits, {bytes} bytes written");
    assert_eq!(view.graph_cursor, 200, "every step moved the cursor");
    assert!(encodes > 0, "scrolling encodes new pictures");
    assert_eq!(transmits, encodes, "each encoded picture is transmitted once");
}

/// A stash is not history: `--all` showed each stash and its "index on ..." commit in the graph.
#[test]
fn every_branch_leaves_stashes_out() {
    let dir = repo_with_commits(2);
    std::fs::write(dir.path().join("wip.txt"), "wip").unwrap();
    git(dir.path(), &["add", "wip.txt"]);
    git(dir.path(), &["stash", "push", "-q", "-m", "a leftover stash"]);
    let query = graph::Query {
        filter: Filter::All,
        count: graph::PAGE,
        skip: 0,
        lit: None,
    };
    let commits = graph::read(dir.path(), &query, &[]).unwrap();
    assert!(
        commits
            .iter()
            .all(|c| !c.subject.contains("a leftover stash") && !c.subject.starts_with("index on")),
        "{:?}",
        commits.iter().map(|c| c.subject.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(commits.len(), 2, "init and c1, and nothing of the stash");
}

#[test]
fn the_graph_columns_fill_the_row_with_a_gap_and_give_way_to_long_refs_and_authors() {
    for total in 40..=140 {
        let cols = graph_view::columns(total, 60);
        let cells = cols.hash + cols.refs + cols.subject + cols.author + cols.age;
        assert_eq!(
            cells + 4,
            total,
            "{total} cells: four gaps between five columns, no cell past the row"
        );
        assert!(cols.author <= 16, "the author column is capped: {cols:?}");
        assert!(cols.refs <= 60, "the refs take what they want at most: {cols:?}");
    }
    let wide = graph_view::columns(100, 4);
    assert_eq!(wide.refs, 4, "short refs keep their natural width");
    assert_eq!(wide.author, 16, "a wide row shows a whole author up to the cap");
}

#[test]
fn a_graph_row_with_long_refs_and_an_author_keeps_a_gap_between_its_cells() {
    let mut view = view_with_graph();
    view.focus_graph();
    view.graph_commits[0].author = "Bartholomew Maximilian Ferdinand-Vasquez-Holloway".to_owned();
    view.graph_commits[0].refs = vec![
        Ref::Head,
        Ref::Local("feature/very-long-branch-name".to_owned()),
        Ref::Remote("origin/feature/very-long-branch-name".to_owned()),
    ];
    view.graph = graph::layout(&view.graph_commits);
    for width in [36u16, 60, 100] {
        let area = Rect::new(0, 0, width, 30);
        let mut buf = Buffer::empty(area);
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Unicode,
        };
        view.render(area, &mut buf, &cx);
        let text = screen(&buf);
        let row = text
            .lines()
            .find(|line| line.contains("1111111"))
            .unwrap_or_else(|| panic!("the first commit is drawn at {width} columns:\n{text}"));
        assert!(
            !row.contains("origin/feature/very-long-branch-nameBar"),
            "no glued cells: {row:?}"
        );
        assert!(
            row.contains('…'),
            "a long author or ref is cut with an ellipsis: {row:?}"
        );
        // The cut author, the gap, and the age at the right of its four cells.
        assert!(row.ends_with("…  now"), "a gap before the age: {row:?}");
        if width >= 60 {
            assert!(row.contains("Bartho"), "the author starts its column: {row:?}");
        }
    }
}

#[test]
fn the_changes_and_the_graph_are_exclusive_modes() {
    let mut view = view_with_graph();
    let changes = screen(&render_at(&mut view, 60, 30));
    assert!(
        changes.contains("5 files changed"),
        "the changes mode says the state:\n{changes}"
    );
    assert!(
        changes.contains(&view.message_status()),
        "with the commit box:\n{changes}"
    );
    assert!(!changes.contains("GRAPH"), "and no graph:\n{changes}");

    assert!(view.focus_graph());
    let graph = screen(&render_at(&mut view, 60, 30));
    assert!(graph.contains("GRAPH all"), "the graph mode is labelled:\n{graph}");
    assert!(graph.contains("merge feat"), "with its commits:\n{graph}");
    assert!(
        !graph.contains("5 files changed") && !graph.contains("STAGED"),
        "no changes:\n{graph}"
    );
    assert!(!graph.contains(&view.message_status()), "no commit box:\n{graph}");
    assert_eq!(
        graph.matches("j k move").count(),
        1,
        "one key line, in the body:\n{graph}"
    );
    assert_eq!(
        changes.matches("b branches · g history").count(),
        1,
        "one key line, in the body:\n{changes}"
    );
    view.set_foot_keys(true);
    let foot = screen(&render_at(&mut view, 60, 30));
    assert!(
        !foot.contains("j k move"),
        "the panel's foot shows the keys, so the body draws none:\n{foot}"
    );
}

#[test]
fn g_opens_the_graph_and_g_or_esc_brings_the_changes_back() {
    let mut view = view_with_graph();
    assert!(view.on_key(ch('g')));
    assert!(view.graph_focus);
    assert!(
        !view.on_key(ch('a')),
        "stage all has nothing on screen to act on in the graph"
    );
    assert!(!view.on_key(ch('c')), "and the commit box does not open");
    assert!(!view.message_focus);
    assert!(view.on_key(key(KeyCode::Esc)));
    assert!(!view.graph_focus, "esc goes back to the changes");
    assert!(view.on_key(ch('g')));
    assert!(view.on_key(ch('g')));
    assert!(!view.graph_focus, "g again goes back too");
}

#[test]
fn a_note_is_cleared_when_the_mode_changes() {
    let mut view = view_with_graph();
    view.warning = Some("warning: in the working copy of 'a.txt'".to_owned());
    assert!(view.on_key(ch('g')));
    assert_eq!(view.warning, None, "the note of the changes is not kept for the graph");
    view.warning = Some("warning: later".to_owned());
    assert!(view.on_key(key(KeyCode::Esc)));
    assert_eq!(view.warning, None, "and not for the changes either");
}

/// The menu is drawn in cells over the graph: the picture would show through it.
#[test]
fn the_commit_menu_takes_the_graph_picture_off_the_terminal() {
    let mut view = view_with_graph();
    view.set_graph_images(crate::panel::image::ImageMode::Auto, kitty_caps(), GitGraph::Image);
    let theme = Theme::default();
    let area = Rect::new(0, 0, 60, 20);
    let frame = |view: &mut GitView| {
        let mut buf = Buffer::empty(area);
        view.draw_graph(
            area,
            &mut Canvas {
                buf: &mut buf,
                theme: &theme,
            },
        );
        String::from_utf8_lossy(&view.take_graph_image_write().unwrap_or_default()).into_owned()
    };
    until_transmitted(|| frame(&mut view));

    assert!(
        view.open_graph_menu(0, ratatui::layout::Position::new(4, 3)),
        "a commit row is on screen"
    );
    let covered = frame(&mut view);
    assert!(covered.contains("a=d,"), "the picture leaves the terminal: {covered}");
    assert!(!covered.contains("a=p,"), "and is not placed again: {covered}");

    view.menu = None;
    until_transmitted(|| frame(&mut view));
}
