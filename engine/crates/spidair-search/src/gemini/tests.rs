//! Pool tests: back-off bookkeeping without a browser, and the CDP driver against a local fixture page that mimics
//! Gemini's DOM (`tests/fixtures/gemini/app.html`), run with the real headless Chrome (skipped when none is found).

use std::time::Duration;

use wiremock::matchers::{path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::with_sources;

const FIXTURE: &str = include_str!("../../tests/fixtures/gemini/app.html");
/// A sanitized copy of a live answer that cites pages with citation chips (see the file's header).
const GROUNDED: &str = include_str!("../../tests/fixtures/gemini/answer-grounded.html");

fn opts(profile: &Path, base_url: &str) -> Opts {
    Opts {
        browser: None,
        profile: profile.to_path_buf(),
        tabs: 2,
        base_url: base_url.to_owned(),
        // The fixture answers at once; the time is Chromium's cold start, which on a shared 4-vCPU CI runner under
        // coverage instrumentation took longer than 15 s (Timeout in CI, 2026-12-11). The product's default is unchanged.
        timeout: Duration::from_secs(45),
        // The launch has its own bound (chromiumoxide waits this long for the DevTools URL on stderr): the same cold start
        // under coverage ran past the product's 20 s (Timeout while resolving websocket URL, GitHub run 48908512012).
        launch_timeout: Duration::from_secs(60),
        idle: Duration::from_mins(10),
        cooldown: Duration::from_mins(1),
    }
}

/// A fixture server and a pool on it; `None` (with a note) when no browser is installed.
async fn fixture_pool(tweak: impl FnOnce(&mut Opts)) -> Option<(GeminiPool, MockServer, tempfile::TempDir)> {
    if platform::find_browser(None).is_none() {
        assert!(
            !std::env::var("SPIDAIR_REQUIRE_BROWSER").is_ok_and(|v| v == "1"),
            "no Chrome/Chromium found and SPIDAIR_REQUIRE_BROWSER=1"
        );
        eprintln!("note: no Chrome/Chromium found, skipping the browser test");
        return None;
    }
    let server = MockServer::start().await;
    Mock::given(path_regex("^/app"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(FIXTURE, "text/html"))
        .mount(&server)
        .await;
    Mock::given(path("/grounded"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(GROUNDED, "text/html"))
        .mount(&server)
        .await;
    Mock::given(path("/hit"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let mut o = opts(dir.path(), &server.uri());
    tweak(&mut o);
    Some((GeminiPool::with_opts(o), server, dir))
}

/// How many times the fixture page sent `question`.
async fn hits(server: &MockServer, question: &str) -> usize {
    let reqs = server.received_requests().await.unwrap_or_default();
    let matcher = query_param("q", question);
    reqs.iter().filter(|r| wiremock::Match::matches(&matcher, r)).count()
}

fn outcome(secs: f64) -> tab::Outcome {
    tab::Outcome {
        text: "a".into(),
        sources: Vec::new(),
        reset_secs: 0.0,
        gemini_secs: secs,
    }
}

#[tokio::test]
async fn backoff_withholds_and_restores_permits() {
    let dir = tempfile::tempdir().unwrap();
    let pool = GeminiPool::with_opts(opts(dir.path(), "http://127.0.0.1:9"));
    let inner = &pool.inner;
    for (i, secs) in [2.0, 2.0, 2.0, 9.0, 9.0, 9.0].into_iter().enumerate() {
        inner.answered(&format!("q{i}"), outcome(secs), Instant::now());
    }
    assert_eq!(inner.lock().withheld, 1);
    assert_eq!(pool.bench_stats().1, 1);
    let permit = Arc::clone(&inner.slots).acquire_owned().await.unwrap();
    inner.release(permit);
    assert_eq!(
        inner.slots.available_permits(),
        1,
        "the released permit was taken out of service"
    );
    for secs in [2.0, 2.0, 2.0] {
        inner.answered("fast", outcome(secs), Instant::now());
    }
    assert_eq!(inner.slots.available_permits(), 2, "a fast window restores the tab");
    assert_eq!(pool.bench_stats().2.len(), 9);
    // Grow while a permit is still withheld cancels the withholding instead of adding one.
    inner.lock().withheld = 1;
    inner.lock().backoff = Backoff::new(2);
    let permits = inner.slots.available_permits();
    for secs in [2.0, 2.0, 2.0, 9.0, 9.0, 9.0, 2.0, 2.0, 2.0] {
        inner.answered("again", outcome(secs), Instant::now());
    }
    assert_eq!(inner.lock().withheld, 1);
    assert_eq!(inner.slots.available_permits(), permits, "no permit added");
}

#[tokio::test]
async fn no_browser_or_empty_question_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = opts(dir.path(), "http://127.0.0.1:9");
    o.browser = Some("/nonexistent/chrome".into());
    let pool = GeminiPool::with_opts(o);
    let cancel = CancelToken::new();
    assert!(matches!(
        pool.ask("hello", &cancel).await,
        Err(SearchError::Unavailable(_))
    ));
    assert!(matches!(pool.ask("  ?? ", &cancel).await, Err(SearchError::Parse(_))));
    pool.shutdown().await;
    let cfg = SearchConfig::load(dir.path(), |_| None);
    let pool = GeminiPool::new(&cfg);
    assert_eq!(pool.inner.opts.tabs, 3);
    assert_eq!(pool.inner.app_url(), "https://gemini.google.com/app");
}

#[test]
fn shared_errors_keep_their_kind() {
    let kinds = [
        (SearchError::Timeout, "timed out"),
        (SearchError::Cancelled, "cancelled"),
        (SearchError::Blocked("x".into()), "blocked: x"),
        (SearchError::Http("500".into()), "unavailable: http: 500"),
    ];
    for (e, want) in kinds {
        assert_eq!(share(&Err(e)).unwrap_err().to_string(), want);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_carry_the_sources_they_cite() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    let cancel = CancelToken::new();
    let answer = pool.ask("Sources please", &cancel).await.unwrap();
    let got: Vec<(&str, &str)> = answer
        .sources
        .iter()
        .map(|s| (s.title.as_str(), s.url.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (
                "Rust (programming language)",
                "https://en.wikipedia.org/wiki/Rust_(programming_language)"
            ),
            ("The Rust Programming Language", "https://doc.rust-lang.org/book/"),
        ]
    );
    // A cached answer keeps them.
    let again = pool.ask("sources please", &cancel).await.unwrap();
    assert!(again.cached);
    assert_eq!(again.sources, answer.sources);
    // An answer that cites nothing has none, and its text says so.
    let none = pool.ask("EMPTY please", &cancel).await.unwrap();
    assert_eq!(none.sources, []);
    assert!(with_sources(&none.text, &none.sources).ends_with("\n\nSources:\n(none came back with this answer)"));
    pool.shutdown().await;
}

/// A live answer cites its pages through citation chips: the chips' titles are UI and must not leak into the answer's
/// text, and the pages must come back from the chips' metadata (the response's sources list is empty on the real page).
#[tokio::test(flavor = "multi_thread")]
async fn a_grounded_answer_reports_its_chips_pages_and_no_chip_text() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    let cancel = CancelToken::new();
    let answer = pool.ask("GROUNDED release please", &cancel).await.unwrap();
    assert_eq!(
        answer.text,
        "The latest stable release of the Rust programming language is Version 1.100.1.\n\nRelease Date: November \
         27, 2026.",
        "the chip titles stay out of the text"
    );
    assert!(!answer.text.contains("Example Documentation"), "{}", answer.text);
    let got: Vec<(&str, &str)> = answer
        .sources
        .iter()
        .map(|s| (s.title.as_str(), s.url.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("Example Documentation", "https://example.test/rust/releases"),
            ("Example Changelog", "https://example.test/rust/changelog"),
        ],
        "each chip's page, from its jslog metadata, with the #:~:text= fragment dropped"
    );
    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_queue_cache_and_shared_asks() {
    let Some((pool, server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    let cancel = CancelToken::new();
    let first = pool.ask("What is Rust?", &cancel).await.unwrap();
    assert_eq!(first.text, "Answer to: What is Rust?");
    assert!(!first.cached);
    let again = pool.ask("  what is   RUST ", &cancel).await.unwrap();
    assert!(again.cached);
    assert_eq!(again.text, first.text);

    // Four questions on two tabs (one waits in the queue), two of them identical (asked once).
    let (a, b, c, d) = tokio::join!(
        pool.ask("Shared question", &cancel),
        pool.ask("shared question?", &cancel),
        pool.ask("Third question", &cancel),
        pool.ask("Fourth question", &cancel),
    );
    assert_eq!(a.unwrap().text, "Answer to: Shared question");
    assert_eq!(b.unwrap().text, "Answer to: Shared question");
    assert_eq!(c.unwrap().text, "Answer to: Third question");
    assert_eq!(d.unwrap().text, "Answer to: Fourth question");
    assert_eq!(hits(&server, "Shared question").await, 1);
    assert_eq!(hits(&server, "shared question?").await, 0);

    // The Copy button fallback when the answer element has no text.
    assert_eq!(pool.ask("EMPTY please", &cancel).await.unwrap().text, "copied answer");
    let (_, _, timings) = pool.bench_stats();
    assert_eq!(timings.len(), 5);
    pool.shutdown().await;
    assert!(pool.inner.run.lock().await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn limit_text_blocks_and_pauses_the_pool() {
    let Some((pool, server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    let cancel = CancelToken::new();
    let err = pool.ask("LIMIT me", &cancel).await.unwrap_err();
    assert!(
        matches!(&err, SearchError::Blocked(m) if m.contains("reached your limit")),
        "{err}"
    );
    let err = pool.ask("Normal question", &cancel).await.unwrap_err();
    assert!(matches!(&err, SearchError::Blocked(m) if m.contains("paused")), "{err}");
    assert_eq!(hits(&server, "Normal question").await, 0);

    pool.inner.lock().cooldown = Cooldown::new(Duration::ZERO);
    let err = pool.ask("INLIMIT answer", &cancel).await.unwrap_err();
    assert!(
        matches!(&err, SearchError::Blocked(m) if m.contains("Something went wrong")),
        "{err}"
    );
    pool.shutdown().await;
}

/// Whether the one free tab of a one-tab pool was sent back to an empty chat.
async fn free_tab_is_fresh(pool: &GeminiPool) -> bool {
    let tab = pool.inner.take_tab().await.unwrap();
    let fresh = tab.fresh;
    pool.inner.return_tab(tab).await;
    fresh
}

#[tokio::test(flavor = "multi_thread")]
async fn a_good_short_answer_naming_a_limit_phrase_with_sources_is_kept() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    let cancel = CancelToken::new();
    let answer = pool
        .ask("TRYAGAIN please", &cancel)
        .await
        .expect("an answer with sources is not a limit");
    assert!(answer.text.contains("try again later"), "{}", answer.text);
    assert_eq!(answer.sources.len(), 2);
    pool.shutdown().await;
}

/// A refusal is short: from 300 characters on, an answer that starts like one is an answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_answer_that_starts_like_a_limit_message_is_kept() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    let answer = pool
        .ask("LONG300 please", &CancelToken::new())
        .await
        .expect("300 characters are an answer");
    assert_eq!(answer.text.len(), 300);
    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_holding_a_limit_phrase_is_answered() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    let cancel = CancelToken::new();
    let answer = pool
        .ask("what does \"try again later\" mean ", &cancel)
        .await
        .expect("the question is not a limit message");
    assert!(answer.text.starts_with("Answer to: "), "{}", answer.text);
    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_queued_behind_a_limit_is_not_sent() {
    let Some((pool, server, _dir)) = fixture_pool(|o| o.tabs = 1).await else {
        return;
    };
    let cancel = CancelToken::new();
    let (limit, queued) = tokio::join!(pool.ask("LIMIT me", &cancel), pool.ask("Normal question", &cancel));
    assert!(
        matches!(limit, Err(SearchError::Blocked(ref m)) if m.contains("reached your limit")),
        "{limit:?}"
    );
    assert!(
        matches!(queued, Err(SearchError::Blocked(ref m)) if m.contains("paused")),
        "{queued:?}"
    );
    assert_eq!(hits(&server, "Normal question").await, 0);
    assert_eq!(pool.inner.lock().cooldown.strikes(), 1);
    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn timeout_and_cancel_reset_the_tab() {
    let Some((pool, _server, _dir)) = fixture_pool(|o| {
        o.tabs = 1;
        o.timeout = Duration::from_secs(3);
    })
    .await
    else {
        return;
    };
    let cancel = CancelToken::new();
    assert!(matches!(pool.ask("SLOW one", &cancel).await, Err(SearchError::Timeout)));
    assert!(free_tab_is_fresh(&pool).await, "the timed out chat was left");
    assert_eq!(
        pool.ask("after timeout", &cancel).await.unwrap().text,
        "Answer to: after timeout"
    );

    let stop = CancelToken::new();
    let stopper = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        stopper.cancel();
    });
    // The second ask waits behind the first (one tab) and is cancelled in the queue.
    let (slow, queued) = tokio::join!(pool.ask("SLOW two", &stop), pool.ask("queued", &stop));
    assert!(matches!(slow, Err(SearchError::Cancelled)));
    assert!(matches!(queued, Err(SearchError::Cancelled)));
    assert!(free_tab_is_fresh(&pool).await, "the cancelled chat was left");
    assert_eq!(
        pool.ask("after cancel", &cancel).await.unwrap().text,
        "Answer to: after cancel"
    );
    pool.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dead_browser_is_relaunched_and_idle_browser_closed() {
    let Some((pool, _server, _dir)) = fixture_pool(|o| {
        o.tabs = 1;
        o.idle = Duration::from_secs(2);
    })
    .await
    else {
        return;
    };
    let cancel = CancelToken::new();
    pool.ask("before kill", &cancel).await.unwrap();
    let pid = pool.bench_stats().0.unwrap();
    spidair_proctree::kill(&[pid]);
    wait_until_gone(pid).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        pool.ask("after kill", &cancel).await.unwrap().text,
        "Answer to: after kill"
    );
    assert_ne!(pool.bench_stats().0, Some(pid), "a new browser runs");

    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(pool.inner.run.lock().await.is_none(), "closed after the idle time");
    assert_eq!(
        pool.ask("after idle", &cancel).await.unwrap().text,
        "Answer to: after idle"
    );
    pool.shutdown().await;
}

/// Free tabs, slot permits, and withheld permits, read without waiting for asks.
async fn pool_state(pool: &GeminiPool) -> (usize, usize, usize) {
    let free = pool.inner.run.lock().await.as_ref().map_or(0, |r| r.free.len());
    let withheld = pool.inner.lock().withheld;
    (free, pool.inner.slots.available_permits(), withheld)
}

/// Waits (bounded) until all `tabs` are free, all permits are back and nothing is withheld; returns the last state.
async fn settle(pool: &GeminiPool, tabs: usize) -> (usize, usize, usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = pool_state(pool).await;
        if state == (tabs, tabs, 0) || Instant::now() >= deadline {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Open page targets of the running browser (0 when none runs).
async fn page_count(pool: &GeminiPool) -> usize {
    let run = pool.inner.run.lock().await;
    match run.as_ref() {
        Some(r) => r.session.page_count().await,
        None => 0,
    }
}

/// Drops an ask on `question` while the fixture never answers it (a `SLOW` question), as a caller's timeout does.
async fn drop_slow_ask(pool: &GeminiPool, question: &str) {
    let cancel = CancelToken::new();
    let dropped = tokio::time::timeout(Duration::from_millis(1500), pool.ask(question, &cancel)).await;
    assert!(dropped.is_err(), "the SLOW ask answered before it was dropped");
}

/// Dropping an ask mid-answer (a future drop, not a cancel) must hand its tab and permit back to the pool, so the
/// next asks still get both tabs and run side by side.
#[tokio::test(flavor = "multi_thread")]
async fn dropped_ask_gives_its_tab_and_permit_back() {
    let Some((pool, _server, _dir)) = fixture_pool(|o| o.tabs = 2).await else {
        return;
    };
    pool.warm().await.unwrap();
    drop_slow_ask(&pool, "SLOW dropped").await;
    assert_eq!(
        settle(&pool, 2).await,
        (2, 2, 0),
        "(free tabs, permits, withheld) after the drop"
    );

    // Four distinct questions at once on two tabs. Observable: the pool's busy count (asks holding a tab) is sampled
    // every 5 ms; it must reach 2, so both tabs served asks at the same time, and all four answers must come back.
    let cancel = CancelToken::new();
    let asks = async {
        tokio::join!(
            pool.ask("Concurrent one", &cancel),
            pool.ask("Concurrent two", &cancel),
            pool.ask("Concurrent three", &cancel),
            pool.ask("Concurrent four", &cancel),
        )
    };
    tokio::pin!(asks);
    let mut max_busy = 0;
    let (a, b, c, d) = loop {
        tokio::select! {
            done = &mut asks => break done,
            () = tokio::time::sleep(Duration::from_millis(5)) => {
                max_busy = max_busy.max(pool.inner.lock().busy);
            }
        }
    };
    assert_eq!(max_busy, 2, "both tabs served asks at the same time");
    assert_eq!(a.unwrap().text, "Answer to: Concurrent one");
    assert_eq!(b.unwrap().text, "Answer to: Concurrent two");
    assert_eq!(c.unwrap().text, "Answer to: Concurrent three");
    assert_eq!(d.unwrap().text, "Answer to: Concurrent four");
    assert_eq!(settle(&pool, 2).await, (2, 2, 0));
    pool.shutdown().await;
}

/// A dropped ask must not leave its page open in the browser: after the drop and four more asks the browser still has
/// no more pages than before (the warm tabs, and any page Chrome opened at its start).
#[tokio::test(flavor = "multi_thread")]
async fn dropped_ask_leaves_no_extra_browser_page() {
    let Some((pool, _server, _dir)) = fixture_pool(|o| o.tabs = 2).await else {
        return;
    };
    pool.warm().await.unwrap();
    let before = page_count(&pool).await;
    assert!(before >= 2, "the warm browser has its two tabs: {before} pages");
    drop_slow_ask(&pool, "SLOW leak check").await;
    assert_eq!(settle(&pool, 2).await, (2, 2, 0));
    let cancel = CancelToken::new();
    let (a, b, c, d) = tokio::join!(
        pool.ask("Leak one", &cancel),
        pool.ask("Leak two", &cancel),
        pool.ask("Leak three", &cancel),
        pool.ask("Leak four", &cancel),
    );
    for r in [a, b, c, d] {
        r.unwrap();
    }
    assert_eq!(page_count(&pool).await, before, "no page leaked by the dropped ask");
    pool.shutdown().await;
}

/// A tab handoff whose caller is dropped while it waits on the held run lock still lands (a cancelled job).
#[tokio::test(flavor = "multi_thread")]
async fn handoff_survives_a_dropped_caller() {
    let Some((pool, _server, _dir)) = fixture_pool(|o| o.tabs = 1).await else {
        return;
    };
    pool.warm().await.unwrap();
    let tab = pool.inner.take_tab().await.unwrap();
    let guard = pool.inner.run.lock().await;
    let dropped = tokio::time::timeout(Duration::from_millis(200), pool.inner.return_tab(tab)).await;
    assert!(dropped.is_err());
    drop(guard);
    assert_eq!(settle(&pool, 1).await, (1, 1, 0), "(free tabs, permits, withheld)");
    pool.shutdown().await;
}

/// Waits (bounded) until the browser root `pid` has ended after [`spidair_proctree::kill`].
async fn wait_until_gone(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while running(pid) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Whether the process `pid` is still running (a zombie has ended).
#[cfg(target_os = "linux")]
fn running(pid: u32) -> bool {
    alive(pid)
}

/// Whether the process `pid` is still running (a zombie has ended): `ps` lists its state, `Z` for a zombie.
#[cfg(all(unix, not(target_os = "linux")))]
fn running(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .chars()
                .next()
                .is_some_and(|c| c != 'Z')
        })
}

/// Whether the process `pid` is still running: `tasklist` names it in its row when it is.
#[cfg(windows)]
fn running(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .is_ok_and(|out| {
            String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .any(|t| t == pid.to_string())
        })
}

/// Whether `pid` is a live process (a zombie has ended, so it does not count).
#[cfg(target_os = "linux")]
fn alive(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state != "Z")
    })
}

/// The browser's process tree now: its root and every helper Chrome started (the GPU and zygote processes, the renderers).
#[cfg(target_os = "linux")]
async fn running_tree(pool: &GeminiPool) -> Vec<u32> {
    let root = pool
        .inner
        .run
        .lock()
        .await
        .as_ref()
        .and_then(|r| r.session.pid)
        .expect("the warmed browser runs");
    spidair_proctree::tree_pids(root)
}

/// The processes of `tree` still alive after up to ten seconds for them to end.
#[cfg(target_os = "linux")]
async fn leftovers(tree: &[u32]) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left: Vec<u32> = tree.iter().copied().filter(|pid| alive(*pid)).collect();
        if left.is_empty() || Instant::now() > deadline {
            return left;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shutdown_leaves_no_browser_process() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    pool.warm().await.unwrap();
    let tree = running_tree(&pool).await;
    assert!(tree.len() > 1, "Chrome's helper processes run under the root: {tree:?}");
    pool.shutdown().await;
    assert_eq!(
        leftovers(&tree).await,
        Vec::<u32>::new(),
        "processes left after shutdown"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn dropped_pool_leaves_no_browser_process() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    pool.warm().await.unwrap();
    let tree = running_tree(&pool).await;
    assert!(tree.len() > 1, "Chrome's helper processes run under the root: {tree:?}");
    drop(pool);
    assert_eq!(
        leftovers(&tree).await,
        Vec::<u32>::new(),
        "processes left after the pool was dropped"
    );
}

/// The engine exits without dropping its pool (a process exit runs no destructors): the browser stays up until the
/// exit path ends it by its root, and then none of its processes is left.
#[cfg(target_os = "linux")]
#[tokio::test]
#[expect(
    clippy::mem_forget,
    reason = "the exit runs no destructors: the pool is left undropped, as a process exit leaves it"
)]
async fn a_pool_never_dropped_is_ended_at_exit() {
    let Some((pool, _server, _dir)) = fixture_pool(|_| {}).await else {
        return;
    };
    pool.warm().await.unwrap();
    let tree = running_tree(&pool).await;
    let root = tree[0];
    std::mem::forget(pool);
    assert!(
        alive(root),
        "the browser is still running when its pool is never dropped"
    );
    stop_browsers();
    assert_eq!(
        leftovers(&tree).await,
        Vec::<u32>::new(),
        "processes left after the exit"
    );
}

#[test]
fn available_follows_the_configured_browser_binary() {
    let dir = tempfile::tempdir().unwrap();
    let chrome = dir.path().join("chrome");
    std::fs::write(&chrome, b"").unwrap();
    let mut o = opts(&dir.path().join("profile"), "http://127.0.0.1:1");
    o.browser = Some(chrome);
    assert!(GeminiPool::with_opts(o).available());
    let mut o = opts(&dir.path().join("profile"), "http://127.0.0.1:1");
    o.browser = Some(dir.path().join("missing-chrome"));
    assert!(!GeminiPool::with_opts(o).available());
}
