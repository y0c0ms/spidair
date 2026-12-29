//! The `@` list on its own: which text opens it, what it lists and in what order, what it takes, and that no key waits for the
//! disk.

use std::fs;

use super::*;
use crate::panel::files::index::Stub;

fn typed(text: &str) -> Option<(Range<usize>, String)> {
    at_token(text, text.len()).map(|typed| (typed.token, typed.query))
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// A list over the paths `rels` (a folder ends in `/`), the walk over.
fn listing(rels: &[&str]) -> Mentions {
    let mut list = Mentions::default();
    let entry = |rel: &&str| Entry::new(rel.trim_end_matches('/').to_owned(), rel.ends_with('/'));
    list.index = Index {
        root: PathBuf::from("/p"),
        entries: rels.iter().map(entry).collect(),
        read_at: Some(Instant::now()),
        ..Index::default()
    };
    list
}

fn follow(list: &mut Mentions, text: &str) {
    list.set_text(text, text.len(), Some(Path::new("/p")));
    while !list.search.done(&list.index.entries) {
        list.tick(Instant::now());
    }
}

fn paths(list: &Mentions) -> Vec<&str> {
    list.rows
        .iter()
        .map(|&at| list.index.entries[at].rel.as_str())
        .collect()
}

fn shown(list: &mut Mentions, width: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, list.height(width));
    let mut buf = Buffer::empty(area);
    list.render(area, &mut buf, &Theme::default());
    (0..area.height)
        .map(|y| {
            (0..width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

const PROJECT: &[&str] = &[
    "README.md",
    "src/",
    "docs/",
    ".github/",
    "src/main.rs",
    "src/app/",
    "src/app/input.rs",
    "src/app/draw.rs",
    "docs/my notes.txt",
    "docs/input.png",
    "@types/",
    "@types/x.d.ts",
];

#[test]
fn an_at_sign_at_the_start_of_a_word_opens_a_token() {
    assert_eq!(typed("@"), Some((0..1, String::new())));
    assert_eq!(typed("see @src/ma"), Some((4..11, "src/ma".into())));
    assert_eq!(typed("(@src"), Some((1..5, "src".into())), "after a bracket");
    assert_eq!(typed("one\n@two"), Some((4..8, "two".into())), "on a later line");
    assert_eq!(typed("»x @é"), Some((4..7, "é".into())));
    assert_eq!(typed("@./src"), Some((0..6, "src".into())));
    for text in ["", "me@home", "me@", "a b", "@src ", "git show HEAD@{1}", "»@x"] {
        assert_eq!(typed(text), None, "{text:?}");
    }
    for outside in ["@/etc/passwd", "@~/notes", "@../other", "@..", "@https://x"] {
        assert_eq!(typed(outside), None, "{outside}");
    }
}

#[test]
fn the_token_runs_on_behind_the_cursor_and_a_quoted_one_holds_spaces() {
    let at = |text, cursor| at_token(text, cursor).map(|typed| (typed.token, typed.query));
    assert_eq!(at("(@src/main.rs) and", 5), Some((1..13, "src/main.rs".into())));
    assert_eq!(at("@\"my no", 7), Some((0..7, "my no".into())));
    assert_eq!(
        at("@\"my dir/\" x", 9),
        Some((0..10, "my dir/".into())),
        "with its closing quote"
    );
    assert_eq!(at("@\"my dir/\" x", 12), None);
    assert_eq!(at("@a", 0), None, "in front of it");
}

#[test]
fn a_long_text_costs_no_walk_over_it() {
    let text = format!("{}@", "é".repeat(100_000));
    assert_eq!(typed(&text), None);
    let text = format!("{} @src", "x".repeat(100_000));
    assert_eq!(typed(&text), Some((100_001..100_005, "src".into())));
}

#[test]
fn a_bare_at_lists_the_folder_and_a_name_its_best_matches() {
    let mut list = listing(PROJECT);
    follow(&mut list, "@");
    assert_eq!(
        paths(&list),
        ["@types", "docs", "src", ".github", "README.md"],
        "folders first, hidden ones after"
    );
    follow(&mut list, "@input");
    assert_eq!(paths(&list), ["docs/input.png", "src/app/input.rs"]);
    follow(&mut list, "@SRC/");
    assert_eq!(
        paths(&list),
        ["src/app", "src/main.rs"],
        "what is in it, in any case of the letters"
    );
    follow(&mut list, "@src/inp");
    assert_eq!(paths(&list), ["src/app/input.rs"], "only below it");
    follow(&mut list, "@app/dr");
    assert_eq!(paths(&list), ["src/app/draw.rs"], "a folder that is not at the top");
    follow(&mut list, "@do");
    assert_eq!(paths(&list), ["docs"], "not every path that has a d and then an o");
    follow(&mut list, "@srcmain");
    assert_eq!(paths(&list), ["src/main.rs"], "letters in order");
    follow(&mut list, "@nothing-like-it");
    assert!(!list.is_open());
}

fn taken(list: &mut Mentions, code: KeyCode) -> Option<String> {
    assert_eq!(list.handle_key(key(code)), Handled::Consumed);
    list.take().map(|take| take.text)
}

#[test]
fn tab_and_enter_take_the_row_as_it_is_written_in_a_prompt() {
    let mut list = listing(PROJECT);
    follow(&mut list, "look at @main");
    assert_eq!(list.handle_key(key(KeyCode::Tab)), Handled::Consumed);
    assert_eq!(
        list.take(),
        Some(Take {
            token: 8..13,
            path: Path::new("/p").join("src/main.rs"),
            text: "@src/main.rs".into(),
            dir: false,
        })
    );
    assert_eq!(list.take(), None, "once");
    follow(&mut list, "@my");
    assert_eq!(
        taken(&mut list, KeyCode::Enter).as_deref(),
        Some("@\"docs/my notes.txt\"")
    );
    follow(&mut list, "@");
    list.handle_key(key(KeyCode::Up));
    assert_eq!(
        taken(&mut list, KeyCode::Enter).as_deref(),
        Some("@README.md"),
        "up from the first is the last"
    );
    follow(&mut list, "@typ");
    assert_eq!(
        taken(&mut list, KeyCode::Tab).as_deref(),
        Some("@@types/"),
        "its own @ stays a part of the name"
    );
}

#[test]
fn enter_is_the_prompts_when_nothing_is_left_to_take() {
    let mut list = listing(PROJECT);
    for whole in ["@src/main.rs", "@README.md", "@src/", "@src/app/"] {
        follow(&mut list, whole);
        assert!(list.is_open() || whole.ends_with("app/"), "{whole}");
        assert_eq!(list.handle_key(key(KeyCode::Enter)), Handled::Ignored, "{whole}");
    }
    follow(&mut list, "@src/");
    list.handle_key(key(KeyCode::Down));
    assert_eq!(
        taken(&mut list, KeyCode::Enter).as_deref(),
        Some("@src/main.rs"),
        "a chosen row is meant"
    );
    follow(&mut list, "@ma");
    let newline = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(list.handle_key(newline), Handled::Ignored);
}

#[test]
fn esc_closes_the_list_until_the_text_changes() {
    let mut list = listing(PROJECT);
    follow(&mut list, "@s");
    assert_eq!(list.handle_key(key(KeyCode::Esc)), Handled::Consumed);
    assert!(!list.is_open());
    let wake = list.next_deadline(Instant::now()).expect("it frees its paths");
    assert!(
        wake > Instant::now() + UNUSED / 2,
        "a closed list wakes nobody before that"
    );
    assert_eq!(list.handle_key(key(KeyCode::Enter)), Handled::Ignored);
    follow(&mut list, "@sr");
    assert!(list.is_open());
}

#[test]
fn the_rows_show_the_name_and_its_folder_and_fit_a_narrow_screen() {
    let mut list = listing(&[
        "src/panel/side/files/name.rs",
        "a/very/long/folder/of/many/parts/name.rs",
        "src/a-name-that-is-much-longer-than-the-screen-is-wide.rs",
    ]);
    follow(&mut list, "@name");
    assert_eq!(
        shown(&mut list, 80),
        [
            "→ name.rs                                               src/panel/side/files",
            "  name.rs                                               …ng/folder/of/many/parts",
            "  a-name-that-is-much-longer-than-th…screen-is-wide.rs  src",
        ]
    );
    let narrow = shown(&mut list, 40);
    assert_eq!(
        narrow[1], "  name.rs                    …many/parts",
        "the end of the folder stays"
    );
    assert!(
        narrow[2].contains('…') && narrow[2].contains("wide.rs"),
        "and the type of the file: {narrow:?}"
    );
}

#[test]
fn the_count_says_how_many_there_are() {
    let rels: Vec<String> = (0..1500).map(|i| format!("file{i}.txt")).collect();
    let rels: Vec<&str> = rels.iter().map(String::as_str).collect();
    let mut list = listing(&rels);
    follow(&mut list, "@file");
    let rows = shown(&mut list, 60);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[5], "  (1/1500)");
}

/// A walk of `/p` driven by the test, in the place of the one the list starts itself.
fn walking(list: &mut Mentions) -> Stub {
    let (walk, stub) = Walk::stub(PathBuf::from("/p"));
    list.index = Index::of(PathBuf::from("/p"));
    list.walk = Some(walk);
    stub
}

#[test]
fn a_folder_that_does_not_answer_holds_no_key() {
    let mut list = Mentions::default();
    let stub = walking(&mut list);
    let started = Instant::now();
    for text in ["@", "@s", "@sr", "@src", "@src x", "@src x @m"] {
        list.set_text(text, text.len(), Some(Path::new("/p")));
        list.tick(Instant::now());
    }
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(shown(&mut list, 40), ["  reading the folder…"]);
    assert_eq!(
        list.handle_key(key(KeyCode::Enter)),
        Handled::Ignored,
        "the prompt can be sent"
    );
    let wake = list.next_deadline(started).expect("it looks again");
    assert_eq!(wake, started + POLL, "and not all the time");
    assert!(
        stub.found(&["src/main.rs"]),
        "it is still the same walk: no second one was started"
    );
    assert!(list.tick(Instant::now()));
    assert_eq!(paths(&list), ["src/main.rs"], "what comes late is listed");
}

#[test]
fn rows_that_come_later_leave_a_chosen_row_highlighted() {
    let mut list = Mentions::default();
    let stub = walking(&mut list);
    stub.found(&["x/a-mod.rs", "x/b-mod.rs"]);
    follow(&mut list, "@mod");
    list.handle_key(key(KeyCode::Down));
    stub.found(&["mod.rs"]);
    stub.end(false);
    follow(&mut list, "@mod");
    while list.next_deadline(Instant::now()).is_some() {
        list.tick(Instant::now());
    }
    assert_eq!(paths(&list), ["mod.rs", "x/a-mod.rs", "x/b-mod.rs"]);
    assert_eq!(
        list.selected, 2,
        "the better match above it does not take the highlight"
    );
}

#[test]
fn a_file_made_since_the_last_time_is_found_and_the_old_list_shows_meanwhile() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("old.txt"), "").expect("write");
    fs::write(dir.path().join(".gitignore"), "secret*\n").expect("write");
    fs::write(dir.path().join("secret.txt"), "").expect("write");
    let mut list = Mentions::default();
    let settle = |list: &mut Mentions, text: &str| {
        list.set_text(text, text.len(), Some(dir.path()));
        let until = Instant::now() + Duration::from_secs(20);
        while list.next_deadline(Instant::now()).is_some() && Instant::now() < until {
            list.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    settle(&mut list, "@");
    assert_eq!(paths(&list), ["old.txt", ".gitignore"], "what git ignores is left out");
    settle(&mut list, "");
    fs::write(dir.path().join("new.txt"), "").expect("write");
    list.index.read_at = Instant::now().checked_sub(STALE * 2);
    list.set_text("@", 1, Some(dir.path()));
    assert!(!list.rows.is_empty(), "the list is there at once");
    settle(&mut list, "@new");
    assert_eq!(paths(&list), ["new.txt"]);
}

#[test]
fn another_folder_has_its_own_files() {
    let (one, two) = (
        tempfile::tempdir().expect("tempdir"),
        tempfile::tempdir().expect("tempdir"),
    );
    fs::write(two.path().join("two.txt"), "").expect("write");
    let mut list = listing(PROJECT);
    list.index.root = one.path().to_path_buf();
    list.set_text("@", 1, Some(two.path()));
    let until = Instant::now() + Duration::from_secs(20);
    while list.next_deadline(Instant::now()).is_some() && Instant::now() < until {
        list.tick(Instant::now());
    }
    assert_eq!(paths(&list), ["two.txt"]);
}

/// The promise for a big project: 100,000 files, and no key waits for the search. The bound is wide for a busy machine; the
/// times are printed (`--no-capture`).
#[test]
fn a_hundred_thousand_files_hold_no_key() {
    let rels: Vec<String> = (0..100_000)
        .map(|i| format!("crates/part-{}/src/module_{}/file_{i}.rs", i % 97, i % 1013))
        .collect();
    let rels: Vec<&str> = rels.iter().map(String::as_str).collect();
    let mut list = listing(&rels);
    let (mut worst, mut whole) = (Duration::ZERO, Duration::ZERO);
    for text in [
        "@",
        "@f",
        "@fi",
        "@file_9",
        "@file_99",
        "@file_9999",
        "@part-5/fil",
        "@crates/part-5/",
    ] {
        let key = Instant::now();
        list.set_text(text, text.len(), Some(Path::new("/p")));
        worst = worst.max(key.elapsed());
        while !list.search.done(&list.index.entries) {
            let tick = Instant::now();
            list.tick(Instant::now());
            worst = worst.max(tick.elapsed());
        }
        whole = whole.max(key.elapsed());
    }
    #[expect(
        clippy::print_stdout,
        reason = "the measured times, for whoever runs it with --no-capture"
    )]
    {
        println!("longest step {worst:?}, longest search {whole:?}");
    }
    assert!(worst < Duration::from_millis(250), "one step took {worst:?}");
    follow(&mut list, "@file_99999");
    assert_eq!(paths(&list).len(), 1);
}

#[test]
fn a_big_folder_is_listed_whole() {
    let rels: Vec<String> = (0..10_000).map(|i| format!("file{i:05}.txt")).collect();
    let rels: Vec<&str> = rels.iter().map(String::as_str).collect();
    let mut list = listing(&rels);
    follow(&mut list, "@");
    assert_eq!(list.rows.len(), 10_000);
    assert_eq!(paths(&list)[9_999], "file09999.txt");
    assert!(!list.tick(Instant::now()), "nothing is left to do, so nothing is drawn");
    assert_eq!(list.next_deadline(Instant::now()), None);
}

/// Tab right behind the last letter takes the best match of all the files, not the best of those looked at so far.
#[test]
fn tab_finishes_the_search_first() {
    let mut rels: Vec<String> = (0..3_000).map(|i| format!("a/b{i}/goal-not-this-one.rs")).collect();
    rels.push("goal.rs".into());
    let rels: Vec<&str> = rels.iter().map(String::as_str).collect();
    let mut list = listing(&rels);
    // The search has only just begun.
    list.set_text("@goal", 5, Some(Path::new("/p")));
    list.search = Search::new("goal");
    list.search.advance(&list.index.entries, Instant::now());
    list.refresh();
    assert_ne!(paths(&list)[0], "goal.rs");
    assert_eq!(taken(&mut list, KeyCode::Tab).as_deref(), Some("@goal.rs"));
}

#[test]
fn the_cursor_and_the_folder_change_the_list_without_a_new_letter() {
    let mut list = listing(PROJECT);
    follow(&mut list, "@src/ x @docs/");
    assert!(paths(&list).contains(&"docs/input.png"));
    list.set_text("@src/ x @docs/", 5, Some(Path::new("/p")));
    assert!(paths(&list).contains(&"src/main.rs"), "the token the cursor is in");
    list.set_text("@src/ x @docs/", 5, None);
    assert!(!list.is_open(), "no folder, no list");
}

#[test]
fn the_paths_of_a_list_nobody_opens_are_freed_after_ten_minutes() {
    let mut list = listing(PROJECT);
    follow(&mut list, "@s");
    let opened = Instant::now();
    assert!(
        !list.tick(opened + UNUSED * 2) && !list.index.entries.is_empty(),
        "an open list keeps them"
    );
    follow(&mut list, "");
    let wake = list.next_deadline(opened).expect("a wake-up to free them");
    list.tick(wake.checked_sub(Duration::from_secs(1)).expect("earlier"));
    assert!(!list.index.entries.is_empty(), "not before");
    assert!(!list.tick(wake), "nothing on the screen changes");
    assert_eq!(list.index.entries, []);
    assert_eq!(list.next_deadline(wake), None, "and then none any more");
    // A walk that does not answer is kept: it is the one the next list waits for.
    let _stub = walking(&mut list);
    assert_eq!(list.next_deadline(wake), None);
}
