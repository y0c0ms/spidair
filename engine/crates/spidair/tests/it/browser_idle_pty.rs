//! The agent's browser connection of the built binary, in a pty: a daemon that says nothing costs an idle spidair no wake-ups,
//! and what it says is on the screen at once. On 27 Dec 2026 every build since 0.2.10 woke 10 times a second for it.

#![cfg(unix)]
#![expect(clippy::unwrap_used, reason = "a test fails by panicking")]

use std::os::unix::fs::PermissionsExt as _;
use std::sync::mpsc;
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::Message;

use crate::interactive_pty::{Harness, MODEL, Term};
use crate::side_focus_pty::browser_tab_on;

/// How long the idle screen is watched, and the most waits its UI thread may start in that time. One that asks on a timer of
/// 100 ms starts 30.
const WATCHED: Duration = Duration::from_secs(3);
const MOST_WAITS: usize = 10;

/// A browser daemon on a port of its own, named in the daemon file of the harness's home. It takes one connection, says that the
/// agent does not drive, and then says what comes on the returned sender. The receiver hears once it is connected.
fn daemon(h: &Harness) -> (tokio::sync::mpsc::UnboundedSender<&'static str>, mpsc::Receiver<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = h.agent.parent().unwrap().join("home/.browsermcp");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("daemon.json");
    std::fs::write(&file, format!(r#"{{"port":{port},"viewToken":"t"}}"#)).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (say, mut said) = tokio::sync::mpsc::unbounded_channel::<&'static str>();
    let (connected, connection) = mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
            let hello = r#"{"v":1,"type":"hello","protocol":4,"driving":false}"#;
            socket.send(Message::text(hello)).await.unwrap();
            connected.send(()).ok();
            loop {
                tokio::select! {
                    text = said.recv() => match text {
                        Some(text) => socket.send(Message::text(text)).await.unwrap(),
                        None => return,
                    },
                    heard = socket.next() => if !matches!(heard, Some(Ok(_))) { return },
                }
            }
        });
    });
    (say, connection)
}

/// The waits the UI thread has ended so far (`SPIDAIR_INPUT_TRACE`, one line for each).
fn waits(term: &Term) -> usize {
    term.log_text().lines().filter(|line| line.contains(" wait ")).count()
}

#[test]
fn a_silent_browser_wakes_nobody_and_its_news_are_shown_at_once() {
    let h = Harness::new(vec![]);
    browser_tab_on(&h);
    let (say, connection) = daemon(&h);
    let mut term = h.spawn_with(&[], &[("SPIDAIR_INPUT_TRACE", "1")]);
    term.wait_for(MODEL);
    connection
        .recv_timeout(Duration::from_secs(15))
        .expect("the engine connects");
    term.wait_settled(Duration::from_secs(1));
    let before = waits(&term);
    assert!(before > 0, "the trace names the waits:\n{}", term.log_text());
    std::thread::sleep(WATCHED);
    let started = waits(&term) - before;
    assert!(
        started <= MOST_WAITS,
        "{started} waits in {WATCHED:?} with nothing to do"
    );

    assert!(!term.screen().contains("\u{f059f}•"), "{}", term.screen());
    say.send(r#"{"v":1,"type":"status","driving":true}"#).unwrap();
    // The dot at the Browser tab's icon: the agent drives.
    term.wait_within("\u{f059f}•", Duration::from_secs(3));
    term.quit();
}

/// Without the Browser tab nothing would show it, so no connection is made.
#[test]
fn without_the_browser_tab_the_daemon_is_left_alone() {
    let h = Harness::new(vec![]);
    let (_say, connection) = daemon(&h);
    let mut term = h.spawn(&[]);
    term.wait_for(MODEL);
    assert!(
        connection.recv_timeout(Duration::from_secs(2)).is_err(),
        "nobody connects"
    );
    term.quit();
}
