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

#[test]
fn a_token_after_a_newline_and_at_the_byte_limits_keeps_its_token() {
    assert_eq!(
        at_token("\n@y", 3).map(|typed| (typed.token, typed.query)),
        Some((1..3, "y".into())),
        "a newline at the very start"
    );
    assert_eq!(typed("@src"), Some((0..4, "src".into())));
    // The cursor inside the name: the window of MAX_QUERY bytes still holds the '@'.
    let max = format!("@{}", "a".repeat(MAX_QUERY));
    assert_eq!(
        at_token(&max, MAX_QUERY).map(|typed| (typed.token, typed.query.len())),
        Some((0..MAX_QUERY + 1, MAX_QUERY)),
        "300 bytes are looked for"
    );
    let over = format!("@{}", "a".repeat(MAX_QUERY + 1));
    assert_eq!(at_token(&over, MAX_QUERY), None, "301 bytes are not");
    assert_eq!(typed("@a,b"), None, "a closer cannot stand inside a name");
    // A window that begins inside a multi-byte character moves on to the next character boundary, and the token
    // after it is still found.
    let text = format!("{} @src", "😀".repeat(78));
    assert_eq!(
        typed(&text),
        Some((text.len() - 4..text.len(), "src".into())),
        "a window inside a multibyte character"
    );
    // An earlier @" in the long line is behind the window and is not the token; the window decides.
    let text = format!("@\"{} @src", "a".repeat(350));
    assert_eq!(
        typed(&text),
        Some((text.len() - 4..text.len(), "src".into())),
        "the quoted @ before the window is out of reach"
    );
}

#[test]
fn a_search_says_when_the_listing_has_been_looked_at_and_goes_on_through_slices() {
    // A finished listing returns at once, with or without time left.
    let entries: Vec<Entry> = (0..1000).map(|i| Entry::new(format!("f{i}.rs"), false)).collect();
    let mut search = Search::new("");
    search.advance(&entries, Instant::now() + Duration::from_secs(5));
    assert_eq!(search.looked, entries.len());
    let before = search.listed.clone();
    let started = Instant::now();
    search.advance(&entries, Instant::now() + Duration::from_secs(2));
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "nothing is left to look at: {:?}",
        started.elapsed()
    );
    assert_eq!(search.listed, before);
    // While time is left, every slice of a long listing is taken.
    let entries: Vec<Entry> = (0..10_000).map(|i| Entry::new(format!("g{i:05}.rs"), false)).collect();
    let mut search = Search::new("");
    search.advance(&entries, Instant::now() + Duration::from_secs(5));
    assert_eq!((search.looked, search.listed.len()), (10_000, 10_000));
}

#[test]
fn a_named_search_ranks_and_does_not_use_a_listing_left_from_before() {
    let entries: Vec<Entry> = vec![
        Entry::new("alpha.rs".into(), false),
        Entry::new("beta.rs".into(), false),
    ];
    let mut search = Search::new("beta");
    search.advance(&entries, Instant::now() + SLICE);
    search.listed = vec![0];
    assert_eq!(
        search.found(&entries),
        (vec![1], 1),
        "the name is ranked, not the old listing"
    );
}

#[test]
fn opening_the_list_reads_a_stale_folder_again_and_changing_the_text_does_not() {
    let mut list = listing(PROJECT);
    list.index.read_at = Some(Instant::now().checked_sub(STALE * 3).expect("earlier"));
    list.index.took = Duration::ZERO;
    list.set_text("@s", 2, Some(Path::new("/p")));
    assert!(
        list.walk.is_some(),
        "the list opened: a folder read long ago is read again"
    );
    // While the list stays open, another letter does not start a second walk.
    list.walk = None;
    list.again = None;
    list.index.read_at = Some(Instant::now().checked_sub(STALE * 3).expect("earlier"));
    list.set_text("@sr", 3, Some(Path::new("/p")));
    assert!(list.walk.is_none(), "still the same open list, no new walk");
}

#[test]
fn a_slow_folder_is_read_again_only_after_ten_times_its_time() {
    let mut list = listing(PROJECT);
    list.index.took = Duration::from_secs(10);
    list.index.read_at = Some(Instant::now().checked_sub(Duration::from_secs(3)).expect("earlier"));
    list.set_text("@s", 2, Some(Path::new("/p")));
    assert!(list.walk.is_none(), "3 s is under 10 x 10 s: the paths stand");
    assert!(paths(&list).contains(&"src"), "and are shown: {:?}", paths(&list));
}

fn many_files(n: impl Fn(usize) -> String, count: usize) -> Vec<String> {
    (0..count).map(n).collect()
}

fn listing_of(rels: &[String]) -> Mentions {
    let names: Vec<&str> = rels.iter().map(String::as_str).collect();
    listing(&names)
}

#[test]
fn a_long_listing_is_looked_through_in_slices_when_the_list_opens_and_when_it_ticks() {
    let rels = many_files(|i| format!("f{i:04}.txt"), 5000);
    let mut list = listing_of(&rels);
    list.set_text("@", 1, Some(Path::new("/p")));
    assert_eq!(
        (list.search.looked, list.rows.len()),
        (5000, 5000),
        "set_text takes the slices while it has time"
    );

    let mut list = listing_of(&rels);
    list.typed = Some(Typed {
        token: 0..1,
        query: String::new(),
    });
    list.text = "@".into();
    list.cursor = 1;
    list.search = Search::new("");
    list.rows.clear();
    assert!(list.tick(Instant::now()), "the rows appeared");
    assert_eq!(
        (list.search.looked, list.rows.len()),
        (5000, 5000),
        "tick takes the slices too"
    );
}

#[test]
fn a_reread_folder_is_searched_in_slices_and_keeps_a_chosen_row_by_identity() {
    let rels = many_files(|i| format!("f{i:04}.txt"), 5000);
    let mut list = listing_of(&rels);
    follow(&mut list, "@");
    list.typed = Some(Typed {
        token: 0..1,
        query: String::new(),
    });
    let again = Index {
        root: PathBuf::from("/p"),
        entries: rels.iter().map(|rel| Entry::new(rel.clone(), false)).collect(),
        read_at: Some(Instant::now()),
        ..Index::default()
    };
    list.replace(again);
    assert_eq!(list.search.looked, 5000, "a reread folder is looked through in slices");

    let mut list = listing(PROJECT);
    follow(&mut list, "@src/");
    assert_eq!(paths(&list), ["src/app", "src/main.rs"]);
    list.handle_key(key(KeyCode::Down));
    let chosen = list.highlighted().expect("a row").clone();
    assert_eq!(chosen.rel, "src/main.rs");
    let mut again = Index::of(PathBuf::from("/p"));
    again.entries = vec![Entry::new("extra.txt".into(), false)];
    again.entries.extend(list.index.entries.clone());
    list.replace(again);
    assert_eq!(list.rows.len(), 1, "the chosen row was found again");
    assert_eq!(
        list.index.entries[list.rows[0]], chosen,
        "by what it is, not by where it was"
    );
    assert!(list.chosen);
    // A chosen file that is gone leaves nothing chosen.
    let mut gone = Index::of(PathBuf::from("/p"));
    gone.entries = vec![Entry::new("other.txt".into(), false)];
    list.replace(gone);
    assert!(list.rows.is_empty() && !list.chosen, "the chosen file is gone");
}

#[test]
fn drain_says_when_entries_came_and_keeps_a_repeat_walk_behind_the_old_list() {
    let mut list = Mentions::default();
    let stub = walking(&mut list);
    let until = Instant::now() + SLICE;
    assert!(!list.drain(until), "nothing came yet");
    list.again = Some(Index::of(PathBuf::from("/p")));
    stub.found(&["a.rs"]);
    assert!(
        !list.drain(until),
        "entries of the repeat walk wait behind the old list"
    );
    assert!(
        list.index.entries.is_empty(),
        "the entries of the repeat walk went into the old list: {:?}",
        list.index.entries
    );
}

#[test]
fn a_hidden_list_is_closed_until_the_text_changes() {
    let mut list = listing(PROJECT);
    follow(&mut list, "@s");
    assert!(list.is_open());
    list.hide();
    assert!(!list.is_open(), "hidden until the text changes");
    assert_eq!(list.handle_key(key(KeyCode::Enter)), Handled::Ignored);
    follow(&mut list, "@sr");
    assert!(list.is_open(), "a changed text shows it again");
}

#[test]
fn a_tick_that_changes_nothing_while_still_looking_says_nothing_changed() {
    let mut list = Mentions::default();
    let stub = walking(&mut list);
    list.set_text("@zzz", 4, Some(Path::new("/p")));
    assert!(list.is_open(), "still looking");
    stub.found(&["a.txt"]);
    assert!(list.drain(Instant::now() + SLICE), "the entry arrived");
    assert!(
        !list.tick(Instant::now()),
        "no row changed and the list is still looking"
    );
}

#[test]
fn a_folder_that_exactly_fits_the_width_is_not_cut() {
    use crate::commands::complete::ListRow;
    // room = width - 2 = 9; names = 1; left = 9 - (1 + 2) = 6.
    let mut rows = vec![ListRow {
        name: "a".into(),
        detail: "abcdef".into(),
    }];
    fit_rows(&mut rows, 11);
    assert_eq!(rows[0].detail, "abcdef", "as wide as its room: whole");
    let mut rows = vec![ListRow {
        name: "a".into(),
        detail: "abcdefg".into(),
    }];
    fit_rows(&mut rows, 11);
    assert_eq!(rows[0].detail, "…cdefg", "one column over: the end stays");
}

#[test]
fn the_keys_do_nothing_without_rows_and_step_with_the_arrows() {
    // The list is open, still looking: no row to move on.
    let mut list = Mentions::default();
    let _stub = walking(&mut list);
    list.set_text("@x", 2, Some(Path::new("/p")));
    assert!(list.is_open() && list.rows.is_empty());
    assert_eq!(list.handle_key(key(KeyCode::Up)), Handled::Ignored);
    assert_eq!(list.handle_key(key(KeyCode::Down)), Handled::Ignored);

    // With rows: Down goes one down, Up back up, and up from the first wraps to the last.
    let mut list = listing(PROJECT);
    follow(&mut list, "@");
    let len = list.rows.len();
    assert!(len > 1);
    list.handle_key(key(KeyCode::Down));
    assert_eq!((list.selected, list.chosen), (1, true));
    list.handle_key(key(KeyCode::Up));
    assert_eq!((list.selected, list.chosen), (0, true));
    list.handle_key(key(KeyCode::Up));
    assert_eq!((list.selected, list.chosen), (len - 1, true));
}

#[test]
fn tab_with_control_or_alt_takes_nothing() {
    let mut list = listing(PROJECT);
    follow(&mut list, "@ma");
    for modifiers in [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::CONTROL | KeyModifiers::ALT,
    ] {
        let tab = KeyEvent::new(KeyCode::Tab, modifiers);
        assert_eq!(list.handle_key(tab), Handled::Ignored, "{modifiers:?}");
        assert!(list.take().is_none(), "nothing was taken: {modifiers:?}");
    }
    assert_eq!(list.handle_key(key(KeyCode::Tab)), Handled::Consumed);
    assert_eq!(list.take().map(|take| take.text).as_deref(), Some("@src/main.rs"));
}

/// `recompute` says what changed: the rows alone, or the total alone.
#[test]
fn recompute_reports_a_change_of_rows_or_of_the_total() {
    let mut list = listing(PROJECT);
    list.refresh();
    let old = vec![usize::MAX];
    assert!(list.recompute(&old), "the rows changed");
    let old_rows = list.rows.clone();
    list.total += 7;
    assert!(list.recompute(&old_rows), "the total changed");
}
