use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const WAIT: Duration = Duration::from_secs(20);

fn ask(text: &str) -> Ask {
    Ask {
        texts: vec![text.to_owned()],
        more: Vec::new(),
        look: Look::Word,
    }
}

/// A folder with `files` in it.
fn tree(files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for file in files {
        let path = dir.path().join(file);
        fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        fs::write(path, "x\n").expect("write");
    }
    dir
}

/// Waits until `ask` has an answer.
fn answer(resolver: &mut Resolver, ask: &Ask) -> Option<Found> {
    let begun = Instant::now();
    resolver.look(ask);
    while resolver.known.get(ask).is_none_or(|known| known.waits) {
        assert!(begun.elapsed() < WAIT, "no answer for {ask:?}");
        resolver.pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    resolver.look(ask).cloned()
}

fn at(base: &Path) -> Resolver {
    let mut resolver = Resolver::default();
    resolver.set_base(base);
    resolver
}

fn target(resolver: &mut Resolver, text: &str) -> Option<Target> {
    answer(resolver, &ask(text)).map(|found| found.target)
}

#[expect(clippy::unnecessary_wraps, reason = "compared with what a look-up gives")]
fn file(path: PathBuf, line: Option<u32>) -> Option<Target> {
    Some(Target::File { path, line })
}

#[test]
fn only_what_is_there_is_a_link() {
    let dir = tree(&["src/main.rs", "docs/día 1/a.md", "and/x"]);
    let base = dir.path();
    let mut links = at(base);
    assert_eq!(target(&mut links, "src/main.rs"), file(base.join("src/main.rs"), None));
    assert_eq!(
        target(&mut links, "./src/main.rs:42"),
        file(base.join("src/main.rs"), Some(42))
    );
    assert_eq!(
        target(&mut links, "src/main.rs#L7"),
        file(base.join("src/main.rs"), Some(7))
    );
    assert_eq!(target(&mut links, "src/"), Some(Target::Folder(base.join("src"))));
    let full = base.join("src/main.rs");
    assert_eq!(target(&mut links, &full.to_string_lossy()), file(full, None));
    for nothing in ["and/or", "src/lib.rs", "src/main.rs/", "0.2.13", "/no/such/thing"] {
        assert_eq!(target(&mut links, nothing), None, "{nothing}");
    }
}

#[test]
fn a_path_with_spaces_is_the_longest_reading_that_is_there() {
    let dir = tree(&["my files/día um.txt", "my files/día"]);
    let base = dir.path();
    let mut links = at(base);
    let mut long = ask("my files/día");
    long.texts = vec!["./my".to_owned()];
    long.more = vec![
        "./my files/día um.txt or".to_owned(),
        "./my files/día um.txt".to_owned(),
        "./my files".to_owned(),
    ];
    let found = answer(&mut links, &long).expect("a link");
    assert_eq!(
        found.reading, 2,
        "the second of the longer readings, behind the one text"
    );
    assert_eq!(Some(found.target), file(base.join("my files/día um.txt"), None));
    // The folder the name would be in is not there.
    long.texts = vec!["no/my".to_owned()];
    assert_eq!(answer(&mut links, &long), None);
}

#[test]
fn a_part_of_a_path_is_found_below_the_folder() {
    let dir = tree(&[
        "app/ui/draw.rs",
        "app/ui/mod.rs",
        "app/net/mod.rs",
        "deep/one/two/x",
        ".gitignore",
        "target/draw.rs",
    ]);
    fs::write(dir.path().join(".gitignore"), "target\n").expect("write");
    let base = dir.path();
    let mut links = at(base);
    assert_eq!(
        target(&mut links, "ui/draw.rs:3"),
        file(base.join("app/ui/draw.rs"), Some(3))
    );
    assert_eq!(target(&mut links, "draw.rs"), file(base.join("app/ui/draw.rs"), None));
    assert_eq!(
        target(&mut links, "one/two"),
        Some(Target::Folder(base.join("deep/one/two")))
    );
    assert_eq!(
        target(&mut links, "one/two/"),
        Some(Target::Folder(base.join("deep/one/two")))
    );
    assert_eq!(
        target(&mut links, "mod.rs:9"),
        Some(Target::Several("mod.rs".to_owned()))
    );
    for nothing in [
        "i/draw.rs",
        "ui/draw.rs/",
        "raw.rs",
        "/ui/draw.rs",
        "../ui/draw.rs",
        "~/ui/draw.rs",
    ] {
        assert_eq!(target(&mut links, nothing), None, "{nothing}");
    }
    // What a tool was given is that path only.
    let exact = Ask {
        look: Look::Exact,
        ..ask("draw.rs")
    };
    assert_eq!(answer(&mut links, &exact), None);
    // A word in code is a name right in the folder, not one somewhere below it.
    let code = |text: &str| Ask {
        look: Look::Code,
        ..ask(text)
    };
    assert_eq!(
        answer(&mut links, &code("app")).map(|found| found.target),
        Some(Target::Folder(base.join("app")))
    );
    assert_eq!(answer(&mut links, &code("two")), None);
}

/// Of the readings of one place the first that is a part of a path has it.
#[test]
fn a_part_broken_by_a_full_row_is_found_by_its_second_reading() {
    let dir = tree(&["app/ui/draw.rs"]);
    let mut links = at(dir.path());
    let mut broken = ask("ui/draw.rsand");
    broken.texts.push("ui/draw.rs".to_owned());
    assert_eq!(answer(&mut links, &broken).map(|found| found.reading), Some(1));
}

#[test]
fn a_file_that_comes_or_goes_is_seen_when_files_changed() {
    let dir = tree(&["a.txt"]);
    let base = dir.path();
    let mut links = at(base);
    assert!(target(&mut links, "a.txt").is_some());
    assert_eq!(target(&mut links, "b.txt"), None);
    fs::remove_file(base.join("a.txt")).expect("remove");
    fs::write(base.join("b.txt"), "").expect("write");
    assert!(links.look(&ask("a.txt")).is_some(), "not asked again by itself");
    assert!(!links.waits());
    links.files_changed();
    assert!(
        links.look(&ask("a.txt")).is_some(),
        "the old answer holds until the new one is there"
    );
    assert!(links.waits());
    assert_eq!(target(&mut links, "a.txt"), None);
    assert_eq!(target(&mut links, "b.txt"), file(base.join("b.txt"), None));
}

#[test]
fn another_folder_has_its_own_answers() {
    let (one, two) = (tree(&["a.txt"]), tree(&["b.txt"]));
    let mut links = at(one.path());
    assert!(target(&mut links, "a.txt").is_some());
    links.set_base(two.path());
    assert!(links.look(&ask("a.txt")).is_none(), "forgotten at once");
    assert_eq!(target(&mut links, "a.txt"), None);
    assert!(target(&mut links, "b.txt").is_some());
}

/// `/dead` never answers, everything else is a file.
#[expect(clippy::unnecessary_wraps, reason = "it stands in for the disk")]
fn dead_drive(path: &Path) -> Option<bool> {
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    if path.starts_with("/dead/drive") {
        let asked = ASKED.fetch_add(1, Ordering::SeqCst);
        assert!(
            asked < PER_PLACE,
            "more threads wait for the drive than one place may hold"
        );
        std::thread::park();
        std::thread::sleep(Duration::from_hours(1));
    }
    Some(false)
}

#[test]
fn a_drive_that_does_not_answer_holds_up_nothing_else() {
    let mut links = Resolver::asking(dead_drive);
    links.set_base(Path::new("/work"));
    let begun = Instant::now();
    for n in 0..50 {
        assert!(links.look(&ask(&format!("/dead/drive/{n}.txt"))).is_none());
    }
    assert!(
        begun.elapsed() < Duration::from_secs(1),
        "the screen's thread never waits"
    );
    for n in 0..50 {
        assert!(target(&mut links, &format!("/other/{n}.txt")).is_some());
    }
    assert!(target(&mut links, "a.txt").is_some());
    assert!(links.waits(), "the drive still owes its answers");
    assert!(links.look(&ask("/dead/drive/1.txt")).is_none());
}

#[test]
fn an_answer_wakes_the_app() {
    static WOKEN: AtomicUsize = AtomicUsize::new(0);
    let dir = tree(&["a.txt"]);
    let mut links = at(dir.path());
    links.wake_with(Arc::new(|| {
        WOKEN.fetch_add(1, Ordering::SeqCst);
    }));
    links.look(&ask("a.txt"));
    let begun = Instant::now();
    while WOKEN.load(Ordering::SeqCst) == 0 {
        assert!(begun.elapsed() < WAIT, "never woken");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(links.pump(), "a link came");
    assert!(!links.pump(), "nothing new");
}

/// The threads end with the resolver, and answers nobody can see any more are dropped.
#[test]
fn nothing_is_kept_for_long() {
    let mut links = Resolver::asking(|_| Some(false));
    links.set_base(Path::new("/work"));
    let last = ask("/x/last.txt");
    for n in 0..=KEPT {
        links.look(&ask(&format!("/x/{n}.txt")));
    }
    answer(&mut links, &last);
    let begun = Instant::now();
    while links.waits() {
        assert!(begun.elapsed() < WAIT, "all answer");
        links.pump();
    }
    links.pump();
    links.look(&last);
    links.pump();
    assert_eq!(links.known.len(), 1, "only what the screen still shows");
    let crew = Arc::clone(&links.crew);
    drop(links);
    while crew.lock().workers > 0 {
        assert!(begun.elapsed() < WAIT, "the threads end");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn the_folder_is_read_again_only_when_something_changed() {
    let dir = tree(&["x/a.txt"]);
    let job = |round| Job {
        ask: ask("x/a.txt"),
        base: Arc::new(dir.path().to_path_buf()),
        round,
        place: PathBuf::new(),
    };
    let mut names = Names::default();
    names.read(&job(1));
    let count = names.index.entries.len();
    assert_eq!(count, 2);
    fs::write(dir.path().join("x/b.txt"), "").expect("write");
    names.read(&job(2));
    assert_eq!(names.index.entries.len(), count, "read a moment ago");
    names.index.read_at = Instant::now().checked_sub(FRESH);
    names.read(&job(1));
    assert_eq!(names.index.entries.len(), count, "nothing changed since");
    names.read(&job(2));
    assert_eq!(names.index.entries.len(), count + 1);
    // Of a folder that was not read to its end one path may not be the only one.
    names.index.truncated = true;
    let found = names.find(vec![job(2)], look_at).remove(0).1.expect("found");
    assert_eq!(found.target, Target::Several("x/a.txt".to_owned()));
}

#[test]
fn windows_paths_are_read_in_every_spelling() {
    let form = |text: &str| windows_form(text, r"C:\work");
    for (text, path) in [
        (r"C:\Users\Zoé Marie\notas.txt", r"C:\Users\Zoé Marie\notas.txt"),
        ("C:/Users/Zoé Marie/notas.txt", r"C:\Users\Zoé Marie\notas.txt"),
        ("/c/Users/Zoé Marie/notas.txt", r"C:\Users\Zoé Marie\notas.txt"),
        ("/d", r"D:\"),
        ("/d/", r"D:\"),
        ("src/main.rs", r"src\main.rs"),
        ("~/notes", r"~\notes"),
        ("/usr/bin", r"\usr\bin"),
    ] {
        assert_eq!(form(text).as_deref(), Some(path), "{text}");
    }
    // A share is asked about only from a folder on it: Windows signs in to the host it names.
    for text in [
        r"\\evil.example\share\a.txt",
        "//evil.example/share/a.txt",
        r"\\?\C:\a",
        r"\\.\pipe\x",
        "a:b",
        "C:a.txt",
        r"C:\a:b",
        "/c/a:b",
    ] {
        assert_eq!(form(text), None, "{text}");
    }
    let on_share = |text: &str| windows_form(text, r"\\Nas\Home\me");
    assert_eq!(on_share("//nas/home/a.txt").as_deref(), Some(r"\\nas\home\a.txt"));
    assert_eq!(on_share(r"\\nas\other\a.txt"), None);
    assert_eq!(on_share(r"\\other\home\a.txt"), None);
}

#[cfg(unix)]
#[test]
fn home_and_the_automounter() {
    let home = home_dir().expect("a home folder");
    assert_eq!(on_disk(Path::new("/work"), "~"), Some(home.clone()));
    assert_eq!(on_disk(Path::new("/work"), "~/a/b"), Some(home.join("a/b")));
    assert_eq!(
        on_disk(Path::new("/work"), "~other/a"),
        Some(PathBuf::from("/work/~other/a"))
    );
    assert_eq!(
        on_disk(Path::new("/work"), "/net/evil/a"),
        None,
        "no host is mounted for an answer"
    );
    assert_eq!(
        on_disk(Path::new("/net/nas/work"), "/net/nas/a"),
        Some(PathBuf::from("/net/nas/a"))
    );
}

#[cfg(unix)]
#[test]
fn each_mount_is_a_place_of_its_own() {
    let place = |text: &str| place_of(Path::new("/home/me/work"), &ask(text));
    assert_eq!(place("src/a.rs"), Path::new("/home/me/work"));
    assert_eq!(place("/home/me/work/src/a.rs"), Path::new("/home/me/work"));
    assert_eq!(place("/mnt/nas/a/b"), Path::new("mnt/nas"));
    assert_eq!(place("/mnt/ssd/a/b"), Path::new("mnt/ssd"));
}

#[cfg(unix)]
#[test]
fn a_device_is_neither_a_file_nor_a_folder() {
    assert_eq!(look_at(Path::new("/dev/null")), None);
    assert_eq!(look_at(Path::new("/")), Some(true));
}
