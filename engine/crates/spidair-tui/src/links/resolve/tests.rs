use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const WAIT: Duration = Duration::from_secs(20);

fn ask(text: &str) -> Ask {
    Ask {
        text: text.to_owned(),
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
fn answer(resolver: &mut Resolver, ask: &Ask) -> Option<Target> {
    let begun = Instant::now();
    resolver.look(ask);
    while resolver.known.get(ask).is_none_or(|known| known.waits) {
        assert!(begun.elapsed() < WAIT, "no answer for {ask:?}");
        resolver.pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    resolver.look(ask)
}

fn at(base: &Path) -> Resolver {
    let mut resolver = Resolver::default();
    resolver.set_base(base);
    resolver
}

fn target(resolver: &mut Resolver, text: &str) -> Option<Target> {
    answer(resolver, &ask(text))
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
    assert_eq!(answer(&mut links, &code("app")), Some(Target::Folder(base.join("app"))));
    assert_eq!(answer(&mut links, &code("two")), None);
}

/// Of the readings of one place the first that is a part of a path has it.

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
    links.look(&last);
    let crew = Arc::clone(&links.crew);
    until(&crew, "all answer", |queue| {
        queue.jobs.is_empty() && queue.idle == queue.workers
    });
    // The first clean-up keeps what was on the screen since the one before, the second only what still is.
    links.pump();
    links.look(&last);
    links.pump();
    assert_eq!(links.known.len(), 1, "only what the screen still shows");
    let begun = Instant::now();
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
    assert_eq!(found, Target::Several("x/a.txt".to_owned()));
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
        ask_disk(Path::new("/work"), Path::new("/net/evil/a"), |_| Some(false)),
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

fn job_at(place: &str) -> Job {
    Job {
        ask: ask("a.txt"),
        base: Arc::default(),
        round: 0,
        place: PathBuf::from(place),
    }
}

#[test]
fn one_place_holds_two_threads_and_the_next_question_waits_for_one_of_them() {
    let mut queue = Queue::default();
    queue.jobs.extend((0..4).map(|_| job_at("/mnt/nas")));
    assert!(queue.next().is_some() && queue.next().is_some());
    assert!(queue.next().is_none(), "two at once");
    queue.jobs.push_back(job_at("/home"));
    assert_eq!(queue.next().expect("another place").place, Path::new("/home"));
    queue.done(Path::new("/mnt/nas"));
    assert!(queue.next().is_some(), "one is free");
    assert!(queue.next().is_none(), "and only one");
    queue.done(Path::new("/mnt/nas"));
    queue.done(Path::new("/mnt/nas"));
    assert!(!queue.busy.contains_key(Path::new("/mnt/nas")), "nobody is there");
    queue.parts.push(job_at("/home"));
    queue.forget();
    assert!(queue.jobs.is_empty() && queue.parts.is_empty());
}

#[test]
fn a_thread_is_started_only_for_a_question_nobody_waits_for() {
    let needs = |idle, jobs: usize, workers| {
        let queue = Queue {
            idle,
            workers,
            jobs: (0..jobs).map(|_| job_at("/x")).collect(),
            ..Queue::default()
        };
        queue.wants_worker()
    };
    assert!(needs(0, 1, 0) && needs(1, 2, 1) && needs(0, 1, WORKERS - 1));
    assert!(!needs(1, 1, 1), "one waits for work already");
    assert!(!needs(0, 1, WORKERS), "no more than allowed");
    assert!(!needs(2, 1, 2));
}

/// Waits until `done` says so of the threads' queue.
fn until(crew: &Crew, what: &str, done: impl Fn(&Queue) -> bool) {
    let begun = Instant::now();
    while !done(&crew.lock()) {
        assert!(begun.elapsed() < WAIT, "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// One thread answers one question after the other, waits for the next, and ends when none comes. The one that read the
/// files stays for the next part of a path, and ends with the resolver.
#[test]
fn threads_wait_for_the_next_question_and_end_without_one() {
    let dir = tree(&["app/ui/draw.rs"]);
    let mut links = at(dir.path());
    let crew = Arc::clone(&links.crew);
    links.look(&ask("app/"));
    assert_eq!(crew.lock().workers, 1);
    for text in ["app/", "app/ui/", "ui/draw.rs"] {
        assert!(target(&mut links, text).is_some(), "{text}");
        until(&crew, "it waits for work", |queue| {
            (queue.workers, queue.idle) == (1, 1)
        });
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(crew.lock().reader, "the files are kept for the next part");
    until(&crew, "it ends by itself", |queue| queue.workers == 0);
    assert_eq!(crew.lock().idle, 0);
    drop(links);
    until(&crew, "the reader ends with the resolver", |queue| !queue.reader);
    assert!(crew.lock().closed);
}

#[test]
fn answers_are_kept_up_to_the_limit() {
    let mut links = Resolver::asking(|_| Some(false));
    links.set_base(Path::new("/work"));
    for n in 0..KEPT {
        links.look(&ask(&format!("/x/{n}.txt")));
    }
    let begun = Instant::now();
    while links.waits() {
        assert!(begun.elapsed() < WAIT, "all answer");
        links.pump();
    }
    links.pump();
    links.pump();
    assert_eq!(links.known.len(), KEPT);
}

#[test]
fn a_folder_that_took_long_to_read_is_trusted_longer() {
    let dir = tree(&["x/a.txt"]);
    let job = Job {
        base: Arc::new(dir.path().to_path_buf()),
        round: 2,
        ..job_at("")
    };
    let mut names = Names {
        index: Index::of(dir.path().to_path_buf()),
        round: 1,
    };
    names.index.took = Duration::from_secs(2);
    names.index.read_at = Instant::now().checked_sub(Duration::from_secs(5));
    names.read(&job);
    assert!(
        names.index.entries.is_empty(),
        "five seconds are little for one that takes two"
    );
    names.index.read_at = Instant::now().checked_sub(Duration::from_secs(21));
    names.read(&job);
    assert_eq!(names.index.entries.len(), 2);
    assert!(!names.index.truncated, "read to its end");
    assert!(names.index.took < GIVEN_UP);
}

#[test]
fn a_walk_ends_with_its_time_or_when_there_is_too_much() {
    assert!(!gives_up(false, 0) && !gives_up(false, WALK_MOST));
    assert!(gives_up(false, WALK_MOST + 1) && gives_up(true, 0));
}

/// The files are not even read for a path from a root: it is no part of one.
#[test]
fn a_path_from_a_root_is_no_part() {
    let parts = |text: &str| {
        let job = Job {
            ask: ask(text),
            ..job_at("")
        };
        usize::from(part_of(&job).is_some())
    };
    for text in ["/ui/a.rs", "~/ui/a.rs", "../ui/a.rs", "c:/ui/a.rs", "words"] {
        assert_eq!(parts(text), 0, "{text}");
    }
    assert_eq!(parts("ui/a.rs"), 1);
    assert_eq!(parts("./ui/a.rs"), 1);
}

#[test]
fn a_part_is_compared_without_its_case_where_the_disk_has_none() {
    let part = Part {
        path: "UI/draw.rs".to_owned(),
        line: None,
        folder: false,
    };
    assert!(part.ends("app/ui/Draw.rs", false, true));
    assert!(!part.ends("app/ui/Draw.rs", false, false));
    assert!(!part.ends("app/ui/drew.rs", false, true));
}

#[test]
fn a_digit_is_no_drive() {
    assert_eq!(windows_form("/1/a", r"C:\work").as_deref(), Some(r"\1\a"));
    assert_eq!(windows_form("1:/a", r"C:\work"), None);
}

/// Says that everything is there, so what gives no link was refused before the disk was asked. Only `far.md` right in the
/// folder is not: it is looked for below it.
#[cfg(unix)]
fn all_there(path: &Path) -> Option<bool> {
    (path.file_name()? != "far.md" || path.parent()?.ends_with("deep")).then_some(false)
}

/// The automounter mounts whatever host is named below `/net`: no spelling and no link on the way gets a path there to the
/// disk.
#[cfg(unix)]
#[test]
fn nothing_below_net_on_another_host_is_asked_about() {
    use std::os::unix::fs::symlink;

    let dir = tree(&["a.txt", "deep/x"]);
    let base = dir.path();
    for (to, link) in [
        ("/net", "docs"),
        ("docs/evil", "relative"),
        ("/net/evil/far.md", "deep/far.md"),
        ("a.txt", "near"),
        ("loop", "loop"),
    ] {
        symlink(to, base.join(link)).expect("symlink");
    }
    let mut links = Resolver::asking(all_there);
    links.set_base(base);
    let up = "../".repeat(32);
    let mut refused = vec![
        "/net/evil/a".to_owned(),
        "//net/evil/a".to_owned(),
        "/./net/evil/a".to_owned(),
        "/tmp/../net/evil/a".to_owned(),
        format!("{up}net/evil/a"),
        format!("~/{up}net/evil/a"),
        "/NET/evil/a".to_owned(),
        "/System/Volumes/Data/net/evil/a".to_owned(),
        "docs/evil/c".to_owned(),
        "relative/c".to_owned(),
        "far.md".to_owned(),
        "loop/c".to_owned(),
    ];
    if cfg!(target_os = "linux") {
        refused.push("/proc/self/root/net/evil/a".to_owned());
        refused.push("/proc/thread-self/root/net/evil/b".to_owned());
    }
    let reached: Vec<&String> = refused
        .iter()
        .filter(|text| target(&mut links, text).is_some())
        .collect();
    assert_eq!(reached, Vec::<&String>::new());
    for text in ["a.txt", "near", "docs", "/network/a", "/work/net/a"] {
        assert!(target(&mut links, text).is_some(), "{text}");
    }
    // From a folder on a host, that host is asked and no other one.
    links.set_base(Path::new("/net/mine/project"));
    for text in ["a.txt", "/net/mine/b"] {
        assert!(target(&mut links, text).is_some(), "{text}");
    }
    for text in ["../../evil/a", "/net/evil/a"] {
        assert_eq!(target(&mut links, text), None, "{text}");
    }
}

/// `\\?\UNC\server\share` is the share `\\server\share`, not one of the two names `?` and `UNC`.
#[test]
fn a_verbatim_share_is_the_share_it_names() {
    let base = r"\\?\UNC\srv\share\p";
    for other in [r"\\?\UNC\evil\x\a", "//?/UNC/evil/x/a", r"\\evil\x\a", r"\\.\pipe\a"] {
        assert_eq!(windows_form(other, base), None, "{other}");
    }
    for own in [r"\\srv\share\a", r"\\?\UNC\srv\share\a"] {
        assert_eq!(windows_form(own, base).as_deref(), Some(r"\\srv\share\a"), "{own}");
    }
}
