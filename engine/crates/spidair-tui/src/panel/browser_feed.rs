//! The browser feed: a background thread runs the browser view client ([`spidair_browser_view::ViewClient`]) on its own
//! current-thread runtime and hands its events to the UI over a std channel. The UI never waits on the socket: each
//! tick it takes what has arrived with [`BrowserFeed::drain`], which keeps only the newest frame.
//!
//! The UI sends its commands through the feed: [`BrowserFeed::stop`] (the client's `stop`), [`BrowserFeed::resume`] (its
//! `resume`), [`BrowserFeed::set_pick`] (pick mode, `pick`), [`BrowserFeed::send_input`] (a viewer input with the id its
//! ack will carry) and [`BrowserFeed::set_viewport`] (the panel's size, `viewport`). The client thread runs them in order. When the UI drops the feed, the command channel closes, the thread ends and the socket closes with it.
//! The thread is not joined: a feed that is still connecting at quit is cut off by the process exit.
//!
//! [`BrowserFeed::from_channels`] takes the two ends of the channels directly, so tests drive a fake stream with
//! crate event values and no socket.

use std::fmt;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use spidair_browser_view::{DaemonInfo, Error as ViewError, ViewClient, ViewEvent, ViewInput};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// What the UI asks of the client thread.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedCommand {
    /// The operator pressed stop: the client sends the view `stop` command.
    Stop,
    /// The operator resumed the agent: the client sends the view `resume` command.
    Resume,
    /// A viewer input (mouse, key, wheel, text, navigation). `id` is echoed in the server's ack.
    Input {
        /// The id the ack will carry.
        id: u64,
        /// The input to send.
        input: ViewInput,
    },
    /// Pick mode on or off: the client sends the view `pick` command.
    Pick {
        /// True turns pick mode on, false off.
        on: bool,
    },
    /// The panel's size: the client sends the view `viewport` command (physical pixels, see
    /// [`super::browser::Viewport`]).
    Viewport {
        /// Width in physical pixels.
        width: u32,
        /// Height in physical pixels.
        height: u32,
        /// The device scale, 1 or 2.
        scale: u32,
    },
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
    /// Unmount the feed and close the column. The daemon and the agent keep running.
    Close,
    /// Report the feed and the column state; no change.
    Status,
    /// The host could not open the browser the URL bar asked for ([`crate::app::AppCommand::OpenBrowser`]): the message
    /// shows in the Browser tab's body until the next Enter.
    OpenFailed(String),
}

/// The UI side of the browser view stream. See the [module docs](self).
pub struct BrowserFeed {
    events: Receiver<ViewEvent>,
    commands: UnboundedSender<FeedCommand>,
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
        // If the thread cannot start, its closure is dropped with `event_tx`: the feed then reads as ended.
        std::thread::Builder::new()
            .name("browser-feed".to_owned())
            .spawn(move || run(&info, &event_tx, command_rx))
            .ok();
        Self { events, commands }
    }

    /// A feed on existing channels: `events` carries the stream's events, `commands` receives the UI's commands. Dropping
    /// the event sender ends the feed.
    pub fn from_channels(events: Receiver<ViewEvent>, commands: UnboundedSender<FeedCommand>) -> Self {
        Self { events, commands }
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

    /// Asks the client to send the view stop command. A feed whose thread ended ignores it.
    pub fn stop(&self) {
        self.commands.send(FeedCommand::Stop).ok();
    }

    /// Asks the client to send the view resume command. A feed whose thread ended ignores it.
    pub fn resume(&self) {
        self.commands.send(FeedCommand::Resume).ok();
    }

    /// Asks the client to send pick mode `on` (the view `pick` command). A feed whose thread ended ignores it.
    pub fn set_pick(&self, on: bool) {
        self.commands.send(FeedCommand::Pick { on }).ok();
    }

    /// Asks the client to send `input` with `id`. A feed whose thread ended ignores it.
    pub fn send_input(&self, id: u64, input: ViewInput) {
        self.commands.send(FeedCommand::Input { id, input }).ok();
    }

    /// Asks the client to tell the daemon the panel's size (`width` x `height` physical pixels at `scale`). The daemon
    /// refuses a size outside its limits, and the client then sends nothing. A feed whose thread ended ignores it.
    pub fn set_viewport(&self, width: u32, height: u32, scale: u32) {
        self.commands.send(FeedCommand::Viewport { width, height, scale }).ok();
    }
}

/// The local WebSocket URL of the view endpoint on `port` (the crate adds the token).
fn view_url(port: u16) -> String {
    format!("ws://127.0.0.1:{port}/view")
}

/// The client thread: connect, then forward events and commands until the stream ends or the feed is dropped.
fn run(info: &DaemonInfo, events: &Sender<ViewEvent>, mut commands: UnboundedReceiver<FeedCommand>) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return;
    };
    runtime.block_on(async {
        let Ok(mut client) = ViewClient::connect(&view_url(info.port), &info.token).await else {
            return;
        };
        pump(&mut client, events, &mut commands).await;
    });
}

/// Forwards the client's events to the UI and the UI's commands to the client, until either side is gone. A command the
/// client refuses (an input with a non-finite coordinate) is dropped; a closed connection ends the pump.
async fn pump(client: &mut ViewClient, events: &Sender<ViewEvent>, commands: &mut UnboundedReceiver<FeedCommand>) {
    loop {
        tokio::select! {
            command = commands.recv() => {
                let sent = match command {
                    Some(FeedCommand::Stop) => client.stop().await,
                    Some(FeedCommand::Resume) => client.resume().await,
                    Some(FeedCommand::Input { id, input }) => client.send_input(input, Some(id)).await,
                    Some(FeedCommand::Pick { on }) => client.set_pick(on).await,
                    Some(FeedCommand::Viewport { width, height, scale }) => {
                        client.set_viewport(width, height, scale).await
                    }
                    // The feed was dropped: close the socket.
                    None => return,
                };
                if matches!(sent, Err(ViewError::Closed)) {
                    return;
                }
            }
            item = client.next_event() => match item {
                Ok(Some(event)) => {
                    if events.send(event).is_err() {
                        return;
                    }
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
    use spidair_browser_view::{CaptionPhase, Frame};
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
    fn stop_sends_one_command_and_a_dropped_thread_ignores_it() {
        let (tx, mut cmd, feed) = feed();
        feed.stop();
        assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::Stop));
        assert!(cmd.try_recv().is_err());
        drop(cmd);
        feed.stop();
        drop(tx);
    }

    #[test]
    fn input_and_resume_reach_the_command_channel_in_order() {
        use spidair_browser_view::{KeyAction, MouseAction, MouseButton, ViewInput};
        let (_tx, mut cmd, feed) = feed();
        let click = ViewInput::Mouse {
            action: MouseAction::Down,
            x: 10.0,
            y: 20.0,
            button: MouseButton::Left,
            click_count: 1,
            modifiers: 0,
        };
        feed.send_input(7, click.clone());
        feed.send_input(
            8,
            ViewInput::Key {
                action: KeyAction::Press,
                key: "Enter".to_owned(),
                text: Some("\r".to_owned()),
                modifiers: 0,
            },
        );
        feed.stop();
        feed.resume();
        assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::Input { id: 7, input: click }));
        assert!(matches!(cmd.try_recv(), Ok(FeedCommand::Input { id: 8, .. })));
        assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::Stop));
        assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::Resume));
        assert!(cmd.try_recv().is_err());
    }

    #[test]
    fn set_pick_reaches_the_command_channel_in_order() {
        let (_tx, mut cmd, feed) = feed();
        feed.set_pick(true);
        feed.set_pick(false);
        assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::Pick { on: true }));
        assert_eq!(cmd.try_recv().ok(), Some(FeedCommand::Pick { on: false }));
        assert!(cmd.try_recv().is_err());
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
    fn set_viewport_reaches_the_command_channel_with_its_size() {
        let (_tx, mut cmd, feed) = feed();
        feed.set_viewport(1440, 1120, 2);
        feed.set_viewport(720, 560, 1);
        assert_eq!(
            cmd.try_recv().ok(),
            Some(FeedCommand::Viewport {
                width: 1440,
                height: 1120,
                scale: 2
            })
        );
        assert_eq!(
            cmd.try_recv().ok(),
            Some(FeedCommand::Viewport {
                width: 720,
                height: 560,
                scale: 1
            })
        );
        assert!(cmd.try_recv().is_err());
        // A dropped thread ignores it, as the other commands.
        drop(cmd);
        feed.set_viewport(720, 560, 1);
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
}
