//! The browser feed: a background thread runs the browser view client ([`spidair_browser_view::ViewClient`]) on its own
//! current-thread runtime and hands its events to the UI over a std channel. The UI never waits on the socket and never asks
//! on a timer: the thread wakes it when something came ([`BrowserFeed::wake_with`]), and the UI takes it with
//! [`BrowserFeed::drain`]. A browser nobody uses costs nothing.
//!
//! The UI sends its commands through the feed: that the browser's own window is watched ([`BrowserFeed::watch_window`]), that
//! the operator uses it himself ([`BrowserFeed::take_over`]) and that the agent may go on ([`BrowserFeed::resume`]).
//! When the UI drops the feed, the command channel closes, the thread ends and the socket closes with it.
//! The thread is not joined: a feed that is still connecting at quit is cut off by the process exit.
//!
//! [`BrowserFeed::from_channels`] takes the two ends of the channels directly, so tests drive a fake stream with
//! crate event values and no socket.

use std::fmt;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};

use spidair_browser_view::{DaemonInfo, Error as ViewError, Frame, ViewClient, ViewEvent};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// What the UI asks of the client thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedCommand {
    /// The Browser tab shows the browser's own window: the client asks for no frames.
    Window,
    /// The operator used that window while the agent drove: the client says so, and the agent waits.
    TakeOver,
    /// The operator lets the agent go on: the client sends the view `resume` command.
    Resume,
}

/// What one UI tick took from the feed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drained {
    /// The events in arrival order. Of the frames that arrived, only the newest is kept (at its place).
    pub events: Vec<ViewEvent>,
    /// The client thread ended (the socket closed, the stream broke, or connecting failed). No event comes after.
    pub ended: bool,
}

/// What the browser tool asks of the app (see `UiRequest::Browser`).
#[derive(Debug)]
pub enum BrowserRequest {
    /// Mount this feed, replacing any feed already mounted. The column opens when the agent drives the browser.
    Open(BrowserFeed),
    /// The browser runs on this hidden display: the Browser tab shows it.
    Desk(Arc<spidair_desk::Desk>),
    /// The hidden display has something new: pixels, a copy, a closed window.
    DeskNews,
    /// Unmount the feed and close the column. The daemon and the agent keep running.
    Close,
    /// Report the feed and the column state; no change.
    Status,
    /// The host could not open the browser the URL bar asked for ([`crate::app::AppCommand::OpenBrowser`]): the message
    /// shows in the Browser tab's body until the next Enter.
    OpenFailed(String),
}

/// Makes the UI thread look at the feed.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The UI side of the browser view stream. See the [module docs](self).
pub struct BrowserFeed {
    events: Receiver<ViewEvent>,
    commands: UnboundedSender<FeedCommand>,
    /// Set once the UI runs; the client thread calls it.
    wake: Arc<OnceLock<Wake>>,
}

impl fmt::Debug for BrowserFeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BrowserFeed").finish_non_exhaustive()
    }
}

impl BrowserFeed {
    /// Starts the client thread for the daemon at `info` (its view port and token, see
    /// [`spidair_browser_view::read_daemon_info`]). The connection is made on the thread; a failed connect ends the feed
    /// without an event, and the error is not reported to the UI.
    pub fn connect(info: DaemonInfo) -> Self {
        let (event_tx, events) = mpsc::channel();
        let (commands, command_rx) = tokio::sync::mpsc::unbounded_channel();
        let wake: Arc<OnceLock<Wake>> = Arc::default();
        let waking = Arc::clone(&wake);
        // If the thread cannot start, its closure is dropped with `event_tx`: the feed then reads as ended.
        std::thread::Builder::new()
            .name("browser-feed".to_owned())
            .spawn(move || {
                let news = || _ = waking.get().map(|wake| wake());
                run(&info, &event_tx, command_rx, &news);
                // The end is news too, and the feed reads as ended only once the sender is gone.
                drop(event_tx);
                news();
            })
            .ok();
        Self { events, commands, wake }
    }

    /// A feed on existing channels: `events` carries the stream's events, `commands` receives the UI's commands. Dropping
    /// the event sender ends the feed.
    pub fn from_channels(events: Receiver<ViewEvent>, commands: UnboundedSender<FeedCommand>) -> Self {
        Self {
            events,
            commands,
            wake: Arc::default(),
        }
    }

    /// Has the client thread call `wake` after each piece of news and at the end. It is called once now, for what came before.
    /// The first `wake` stays.
    pub fn wake_with(&self, wake: &Wake) {
        self.wake.set(Arc::clone(wake)).ok();
        wake();
    }

    /// Takes everything that arrived since the last call, without waiting. Frames are coalesced to the newest one.
    pub fn drain(&mut self) -> Drained {
        let mut out = Drained::default();
        loop {
            match self.events.try_recv() {
                Ok(ViewEvent::Frame(frame)) => {
                    // Only the newest frame matters: a later one replaces an earlier one, keeping the earlier one's
                    // place. Captions and status keep their order.
                    match out.events.iter().rposition(|e| matches!(e, ViewEvent::Frame(_))) {
                        Some(i) => out.events[i] = ViewEvent::Frame(frame),
                        None => out.events.push(ViewEvent::Frame(frame)),
                    }
                }
                Ok(event) => out.events.push(event),
                Err(TryRecvError::Empty) => return out,
                Err(TryRecvError::Disconnected) => {
                    out.ended = true;
                    return out;
                }
            }
        }
    }

    /// Asks the client to say that the browser's own window is watched, so no frames are made. A daemon that does not know it
    /// (protocol 3) goes on sending them.
    pub fn watch_window(&self) {
        self.commands.send(FeedCommand::Window).ok();
    }

    /// Asks the client to say that the operator uses the browser himself now.
    pub fn take_over(&self) {
        self.commands.send(FeedCommand::TakeOver).ok();
    }

    /// Asks the client to send the view resume command. A feed whose thread ended ignores it.
    pub fn resume(&self) {
        self.commands.send(FeedCommand::Resume).ok();
    }
}

/// The local WebSocket URL of the view endpoint on `port` (the crate adds the token).
fn view_url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}/view")
}

/// The client thread: connect, then forward events and commands until the stream ends or the feed is dropped.
fn run(
    info: &DaemonInfo,
    events: &Sender<ViewEvent>,
    mut commands: UnboundedReceiver<FeedCommand>,
    news: &(dyn Fn() + Sync),
) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return;
    };
    runtime.block_on(async {
        let Ok(mut client) = ViewClient::connect(&view_url(info.port), &info.token).await else {
            return;
        };
        pump(&mut client, events, &mut commands, news).await;
    });
}

/// Sends one command of the UI's.
async fn send(client: &ViewClient, command: FeedCommand) -> spidair_browser_view::Result<()> {
    match command {
        FeedCommand::Resume => client.resume().await,
        FeedCommand::Window => client.watch_window().await,
        FeedCommand::TakeOver => client.take_over().await,
    }
}

/// Forwards the client's events to the UI and the UI's commands to the client, until either side is gone. A command the
/// client refuses (an input with a non-finite coordinate) is dropped; a closed connection ends the pump. Of a frame the UI
/// uses the page's address only, so a frame goes on when the address is another one: a moving page wakes nobody.
async fn pump(
    client: &mut ViewClient,
    events: &Sender<ViewEvent>,
    commands: &mut UnboundedReceiver<FeedCommand>,
    news: &(dyn Fn() + Sync),
) {
    let mut address: Option<String> = None;
    loop {
        tokio::select! {
            command = commands.recv() => {
                // The feed was dropped: close the socket.
                let Some(command) = command else { return };
                let sent = send(client, command).await;
                if matches!(sent, Err(ViewError::Closed)) {
                    return;
                }
            }
            item = client.next_event() => match item {
                Ok(Some(event)) => {
                    if let ViewEvent::Frame(Frame { url, .. }) | ViewEvent::Nav { url, .. } = &event {
                        let same = address.as_ref() == Some(url);
                        if same && matches!(event, ViewEvent::Frame(_)) {
                            continue;
                        }
                        address = Some(url.clone());
                    }
                    if events.send(event).is_err() {
                        return;
                    }
                    news();
                }
                // Clean close, or a broken stream (the error is not shown; the feed reads as ended).
                Ok(None) | Err(_) => return,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_browser_view::CaptionPhase;
    use tokio::sync::mpsc::UnboundedReceiver;

    fn frame(seq: u64) -> ViewEvent {
        ViewEvent::Frame(Frame {
            seq,
            tab_id: 1,
            url: String::new(),
            title: String::new(),
            ts: 0,
            width: 1,
            height: 1,
            css_width: Some(1280),
            css_height: Some(800),
            jpeg: Vec::new(),
        })
    }

    fn feed() -> (Sender<ViewEvent>, UnboundedReceiver<FeedCommand>, BrowserFeed) {
        let (tx, rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        (tx, cmd_rx, BrowserFeed::from_channels(rx, cmd_tx))
    }

    #[test]
    fn drain_keeps_only_the_newest_frame_in_place() {
        let (tx, _cmd, mut feed) = feed();
        let caption = ViewEvent::Caption {
            tab_id: None,
            phase: CaptionPhase::Start,
            text: "step".to_owned(),
        };
        tx.send(frame(1)).ok();
        tx.send(caption.clone()).ok();
        tx.send(frame(2)).ok();
        tx.send(frame(3)).ok();
        let got = feed.drain();
        assert_eq!(
            got,
            Drained {
                events: vec![frame(3), caption],
                ended: false
            }
        );
        assert_eq!(feed.drain(), Drained::default());
    }

    #[test]
    fn disconnect_ends_after_the_buffered_events() {
        let (tx, _cmd, mut feed) = feed();
        tx.send(frame(4)).ok();
        drop(tx);
        assert_eq!(
            feed.drain(),
            Drained {
                events: vec![frame(4)],
                ended: true
            }
        );
    }

    #[test]
    fn commands_arrive_in_order_and_a_dropped_thread_ignores_them() {
        let (_tx, mut cmd, feed) = feed();
        feed.watch_window();
        feed.take_over();
        feed.resume();
        let sent: Vec<FeedCommand> = std::iter::from_fn(|| cmd.try_recv().ok()).collect();
        assert_eq!(sent, [FeedCommand::Window, FeedCommand::TakeOver, FeedCommand::Resume]);
        drop(cmd);
        feed.resume();
    }

    #[test]
    fn picked_events_come_through_drain_in_order() {
        let (tx, _cmd, mut feed) = feed();
        let picked = ViewEvent::Picked {
            tab_id: Some(1),
            ref_: "e2".to_owned(),
            css: "#go".to_owned(),
        };
        tx.send(frame(1)).ok();
        tx.send(picked.clone()).ok();
        assert_eq!(
            feed.drain(),
            Drained {
                events: vec![frame(1), picked],
                ended: false
            }
        );
    }

    #[test]
    fn view_url_is_loopback_without_token() {
        assert_eq!(view_url(4321), "ws://127.0.0.1:4321/view");
    }

    #[test]
    fn a_failed_connect_ends_the_feed() {
        // A listener that closes every connection at once: the WebSocket handshake fails on the thread and the feed
        // reads as ended. (A port with no listener is not portable: WSL drops the packet instead of refusing it, so
        // the connect waited out its timeout.)
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                drop(stream);
            }
        });
        let info = DaemonInfo {
            port,
            token: "t".to_owned(),
        };
        let mut feed = BrowserFeed::connect(info);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let got = feed.drain();
            if got.ended {
                assert_eq!(
                    got,
                    Drained {
                        events: Vec::new(),
                        ended: true
                    }
                );
                break;
            }
            assert!(std::time::Instant::now() < deadline, "feed did not end");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Each request reaches the daemon in its words, and its news reach the tab, until the daemon goes.
    #[tokio::test]
    async fn the_feed_carries_requests_and_news_over_a_real_connection() {
        use futures::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut feed = BrowserFeed::connect(DaemonInfo {
            port,
            token: "tok".to_owned(),
        });
        let (socket, _) = listener.accept().await.unwrap();
        let mut daemon = tokio_tungstenite::accept_async(socket).await.unwrap();
        let hello = r#"{"v":1,"type":"hello","protocol":4,"driving":true,"tabId":7}"#;
        daemon.send(Message::text(hello)).await.unwrap();
        for (ask, wire) in [
            (BrowserFeed::watch_window as fn(&BrowserFeed), "window"),
            (BrowserFeed::take_over, "takeover"),
            (BrowserFeed::resume, "resume"),
        ] {
            ask(&feed);
            let got = daemon.next().await.unwrap().unwrap();
            assert_eq!(got, Message::text(format!(r#"{{"v":1,"type":"{wire}"}}"#)));
        }
        let news = until(&mut feed, |news| !news.events.is_empty()).await;
        assert!(
            matches!(news.events[..], [ViewEvent::Hello { driving: true, .. }]),
            "{news:?}"
        );
        assert!(!news.ended);
        drop(daemon);
        until(&mut feed, |news| news.ended).await;
    }

    /// Nobody asks the feed on a timer: each piece of news and the end wake the UI, a page that only moves does not, and what
    /// came before the UI ran is not forgotten.
    #[tokio::test]
    async fn news_and_the_end_wake_the_ui_and_a_moving_page_does_not() {
        use futures::SinkExt as _;
        use std::time::Duration;
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut feed = BrowserFeed::connect(DaemonInfo {
            port,
            token: "tok".to_owned(),
        });
        let (socket, _) = listener.accept().await.unwrap();
        let mut daemon = tokio_tungstenite::accept_async(socket).await.unwrap();
        let (called, mut wakes) = tokio::sync::mpsc::unbounded_channel();
        let wake: Wake = Arc::new(move || {
            called.send(()).ok();
        });
        feed.wake_with(&wake);
        wakes.try_recv().expect("once at the start, for what came before");
        let soon = Duration::from_secs(5);
        let status = |driving: bool| Message::text(format!(r#"{{"v":1,"type":"status","driving":{driving}}}"#));
        daemon.send(status(true)).await.unwrap();
        tokio::time::timeout(soon, wakes.recv())
            .await
            .expect("news wakes the UI");
        assert_eq!(feed.drain().events.len(), 1);
        for seq in 1..=20 {
            let frame = format!(
                r#"{{"v":1,"type":"frame","seq":{seq},"tabId":1,"url":"https://a.test/","title":"","ts":0,"width":1,"height":1,"jpeg":"/9j/4AAQ"}}"#
            );
            daemon.send(Message::text(frame)).await.unwrap();
        }
        daemon.send(status(false)).await.unwrap();
        // The client may hand out the status before the picture: only what comes is counted, not its order.
        let mut told = Vec::new();
        let mut times = 0;
        let mut ended = false;
        let mut daemon = Some(daemon);
        while !ended {
            tokio::time::timeout(soon, wakes.recv())
                .await
                .expect("each piece of news and the end wake the UI");
            times += 1;
            let news = feed.drain();
            told.extend(news.events);
            ended = news.ended;
            daemon = daemon.filter(|_| told.len() < 2);
        }
        assert!(daemon.is_none(), "it ended only when the daemon went");
        let frames = told.iter().filter(|event| matches!(event, ViewEvent::Frame(_))).count();
        assert_eq!((told.len(), frames), (2, 1), "one address and one status: {told:?}");
        assert!(
            times <= 3,
            "a moving page does not wake the UI for each picture: {times}"
        );
    }

    /// What the feed brings once `ready`, within five seconds.
    async fn until(feed: &mut BrowserFeed, ready: impl Fn(&Drained) -> bool) -> Drained {
        for _ in 0..500 {
            let news = feed.drain();
            if ready(&news) {
                return news;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("it did not come")
    }
}
