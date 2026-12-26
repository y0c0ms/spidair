//! models.dev fills itself at start: the real binary in a pseudo-terminal, a fresh agent dir (no cache) and a fake
//! endpoint that counts its requests and, when gated, holds its answer.
//!
//! What the operator asked for, and what these assert: a fresh install fetches the catalogue once, in the background —
//! the first frame is drawn while the answer is still held — and the `/model` panel's source line flips to
//! `models.dev: fetched now (…)` without a Ctrl+R. An endpoint that answers nothing (or hangs up) is one quiet footer
//! line, one attempt, and the built-in catalogue stays usable.
//!
//! Unix only (pseudo-terminals). The fake never reaches the network: it listens on loopback, and `SPIDAIR_MODELS_DEV_URL`
//! points the engine at it.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "test helpers: a failure should fail the test loudly")]

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::interactive_pty::{ENTER, Harness, MODEL};

/// How long a wait may take before the test fails.
const WAIT: Duration = Duration::from_secs(15);
/// Down: moves the panel's highlight down a row.
const DOWN: &[u8] = b"\x1b[B";
/// How long "no second attempt" is watched for once the session is up.
const WATCH: Duration = Duration::from_millis(800);

/// The fake answer: `big-pickle` on opencode and `glm-5.2` on opencode-go, the two models the operator could not find
/// in the built-in snapshot (`glm-5.2` really is not in it; the snapshot has `glm-5.3`, so the filter below tells the
/// remote's model apart). One model per provider, so the source line's counts are exact.
fn body() -> String {
    json!({
        "opencode": {"models": {"big-pickle": {"id": "big-pickle", "name": "Big Pickle"}}},
        "opencode-go": {"models": {"glm-5.2": {"id": "glm-5.2", "name": "GLM-5.2"}}}
    })
    .to_string()
}

/// What the fake does with a request.
enum Reply {
    /// Answer 200 with this body.
    Body(String),
    /// Close the connection with no answer at all: the endpoint is dead, the engine's `offline`.
    HangUp,
}

/// A fake models.dev on a loopback port: it counts every request, and holds its answer until [`Fake::release`] when
/// gated — the gate is what proves the first frame did not wait on the fetch.
struct Fake {
    url: String,
    hits: Arc<AtomicUsize>,
    answered: Arc<AtomicUsize>,
    open: Arc<(Mutex<bool>, Condvar)>,
}

impl Fake {
    fn start(reply: Reply, gated: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api.json", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let answered = Arc::new(AtomicUsize::new(0));
        let open = Arc::new((Mutex::new(!gated), Condvar::new()));
        let (counted, seen, gate) = (Arc::clone(&hits), Arc::clone(&answered), Arc::clone(&open));
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                serve(socket, &reply, &counted, &seen, &gate);
            }
        });
        Self {
            url,
            hits,
            answered,
            open,
        }
    }

    /// Lets the held request be answered.
    fn release(&self) {
        let (lock, released) = &*self.open;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        released.notify_all();
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn answered(&self) -> usize {
        self.answered.load(Ordering::SeqCst)
    }
}

/// One request: counted, held until the gate opens, then answered (or hung up on).
fn serve(
    mut socket: std::net::TcpStream,
    reply: &Reply,
    hits: &AtomicUsize,
    answered: &AtomicUsize,
    gate: &(Mutex<bool>, Condvar),
) {
    let mut request = [0_u8; 2048];
    let _ = socket.read(&mut request);
    hits.fetch_add(1, Ordering::SeqCst);
    // Hold the answer: the app draws its first frame while this blocks here.
    let (lock, released) = gate;
    let mut open = lock.lock().unwrap_or_else(PoisonError::into_inner);
    while !*open {
        open = released.wait(open).unwrap_or_else(PoisonError::into_inner);
    }
    drop(open);
    let answer = match reply {
        Reply::Body(text) => Some(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{text}",
            text.len()
        )),
        Reply::HangUp => None,
    };
    match answer {
        Some(answer) => {
            let _ = socket.write_all(answer.as_bytes());
            let _ = socket.flush();
        }
        None => {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
    answered.fetch_add(1, Ordering::SeqCst);
}

/// Waits until `check` holds; panics with `what` when [`WAIT`] passes first.
fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Opens the `/model` panel.
fn open_model_panel(term: &mut crate::interactive_pty::Term) {
    term.send(b"/model");
    term.send(ENTER);
}

/// A fresh agent dir: no cache, and both opencode providers signed in (a model with no credentials never reaches the
/// panel, so the list could not grow). `Harness::spawn_with` carries the models.dev URL in the child's environment.
fn harness() -> Harness {
    let h = Harness::new(vec![]);
    let keys = json!({
        "opencode": {"type": "api_key", "key": "mock-key-not-a-secret"},
        "opencode-go": {"type": "api_key", "key": "mock-key-not-a-secret"}
    });
    std::fs::write(h.agent.join("auth.json"), keys.to_string()).unwrap();
    assert!(
        !h.agent.join("cache/models-dev.json").exists(),
        "a fresh agent dir has no catalogue cache"
    );
    h
}

/// The end-to-end acceptance: a fresh agent dir fetches models.dev at start, the first frame is drawn while the answer
/// is held, and the open `/model` panel's source line flips to `fetched now` and its list gains the remote's model —
/// with no Ctrl+R.
#[test]
fn a_fresh_agent_dir_fills_models_dev_at_start_and_the_panel_flips_without_ctrl_r() {
    let fake = Fake::start(Reply::Body(body()), true);
    let h = harness();
    let mut term = h.spawn_with(&["--no-session"], &[("SPIDAIR_MODELS_DEV_URL", &fake.url)]);

    // The first frame did not wait on the fetch: the app is drawn while the fake still holds the answer.
    term.wait_for(MODEL);
    eventually("the start asked models.dev once", || fake.hits() == 1);
    assert_eq!(fake.answered(), 0, "the answer is still held: the frame came first");

    // The panel says what a start with nothing cached says, and names no remote model yet.
    open_model_panel(&mut term);
    term.wait_for("models.dev: catalog only (no cache)");
    term.send(b"5.2");
    term.wait_for("filter: 5.2");
    assert!(
        !term.screen().contains("glm-5.2"),
        "the remote's model is not in the list before the answer:\n{}",
        term.screen()
    );

    // The answer lands on its own: the source line flips and the list gains the model, with no key pressed for it.
    fake.release();
    term.wait_for("models.dev: fetched now (opencode 1, opencode-go 1, anthropic 0, google 0)");
    eventually("the answer was sent", || fake.answered() == 1);
    // Enter on the opencode-go group (the third row under the filter) shows the model the remote listed.
    term.send(DOWN);
    term.send(DOWN);
    term.send(ENTER);
    term.wait_for("glm-5.2");

    // And it is cached for the next start, with its fetch timestamp.
    let cache: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.agent.join("cache/models-dev.json")).unwrap()).unwrap();
    assert_eq!(cache["url"], json!(fake.url));
    assert!(cache["fetchedAt"].as_i64().unwrap_or(0) > 0, "{cache}");
    assert_eq!(fake.hits(), 1, "one fetch, not a loop");
    term.quit();
}

/// A fresh agent dir whose endpoint answers nothing: the start succeeds, the list is the built-in catalogue, the footer
/// says `catalog only`, and the one attempt is never repeated while the session runs.
#[test]
fn a_dead_endpoint_is_one_quiet_footer_line_and_one_attempt() {
    let fake = Fake::start(Reply::HangUp, false);
    let h = harness();
    let mut term = h.spawn_with(&["--no-session"], &[("SPIDAIR_MODELS_DEV_URL", &fake.url)]);

    // The session started anyway, and the failure is a footer status — no dialog, no prompt waiting on it.
    term.wait_for(MODEL);
    term.wait_for("models.dev: offline · catalog only");
    assert_eq!(fake.hits(), 1, "the start's one attempt");
    assert_eq!(fake.answered(), 1, "the endpoint saw it and hung up");

    // The panel keeps the built-in catalogue and the source line it always had.
    open_model_panel(&mut term);
    term.wait_for("models.dev: catalog only (no cache)");
    term.wait_for("anthropic");
    assert!(
        !term.screen().contains("glm-5.2") && !term.screen().contains("Big Pickle"),
        "no remote model reached the list:\n{}",
        term.screen()
    );

    // No retry: the count does not move while the session sits there.
    let deadline = Instant::now() + WATCH;
    while Instant::now() < deadline {
        assert_eq!(fake.hits(), 1, "a failed automatic fetch is not retried");
        thread::sleep(Duration::from_millis(50));
    }
    term.quit();
}

/// An agent dir with a valid cache fetches nothing at start: the fake sees no request at all, and the panel shows the
/// cache's models (the same contract as the offline case, from the other side).
#[test]
fn a_cached_agent_dir_asks_the_endpoint_nothing() {
    let fake = Fake::start(Reply::Body(body()), false);
    let h = harness();
    // The cache a previous run wrote, for the fake's URL, with one model the snapshot does not have.
    let remote = spidair_models::models_dev::parse(
        &fake.url,
        &serde_json::from_str(&body()).unwrap(),
        spidair_models::models_dev::now_ms(),
    )
    .unwrap();
    spidair_models::models_dev::write_cache(&h.agent, &remote);

    let mut term = h.spawn_with(&["--no-session"], &[("SPIDAIR_MODELS_DEV_URL", &fake.url)]);
    term.wait_for(MODEL);
    open_model_panel(&mut term);
    term.wait_for("models.dev: cache from just now (opencode 1, opencode-go 1, anthropic 0, google 0)");
    assert_eq!(
        fake.hits(),
        0,
        "a cache that parses is used as it is: no request at all"
    );
    term.quit();
}
