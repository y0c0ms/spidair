//! The view client. One reader task owns the socket. Frames go to a single latest-wins slot, so a slow consumer
//! skips old frames instead of queuing them. Other events are queued in order.

use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex, PoisonError};

use futures::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::input::ViewInput;
use crate::wire::{self, ViewCommand};
use crate::{Error, Frame, Result, ViewEvent};

/// Queue depth for non-frame events. A full queue makes the reader wait, which backs up the socket.
const EVENT_QUEUE: usize = 64;
/// Queue depth for stop, resume, viewport and input commands.
const COMMAND_QUEUE: usize = 8;
/// The viewport sides the daemon accepts, in physical panel pixels.
const VIEWPORT_SIDE: RangeInclusive<u32> = 16..=8192;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The newest frame not yet taken, and how many frames were overwritten before the consumer took one.
#[derive(Default)]
struct Latest {
    slot: Mutex<Slot>,
    ready: Notify,
}

#[derive(Default)]
struct Slot {
    frame: Option<Frame>,
    dropped: u64,
}

impl Latest {
    fn put(&self, frame: Frame) {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.frame.replace(frame).is_some() {
            slot.dropped += 1;
        }
        drop(slot);
        self.ready.notify_one();
    }

    fn take(&self) -> Option<Frame> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner).frame.take()
    }

    fn dropped(&self) -> u64 {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner).dropped
    }
}

/// A connection to the browser view stream. Dropping it closes the socket.
pub struct ViewClient {
    events: mpsc::Receiver<Result<ViewEvent>>,
    latest: Arc<Latest>,
    commands: mpsc::Sender<ViewCommand>,
}

impl ViewClient {
    /// Connects to `url` (`ws://127.0.0.1:<port>/view`, or `localhost` / `[::1]`) and authenticates with `token`.
    /// Only plain `ws://` to loopback is accepted, and the token must use URL-safe characters (`A-Z a-z 0-9 - . _ ~`).
    /// A rejected token fails here with [`Error::WebSocket`].
    pub async fn connect(url: &str, token: &str) -> Result<Self> {
        let request = request_url(url, token)?;
        let (socket, _response) = tokio_tungstenite::connect_async(request).await?;
        let (event_tx, events) = mpsc::channel(EVENT_QUEUE);
        let (commands, command_rx) = mpsc::channel(COMMAND_QUEUE);
        let latest = Arc::new(Latest::default());
        tokio::spawn(run(socket, event_tx, command_rx, Arc::clone(&latest)));
        Ok(Self {
            events,
            latest,
            commands,
        })
    }

    /// Waits for the next event. Returns `Ok(None)` when the server closed the connection cleanly, and an error
    /// when the stream broke or a message was invalid (the stream ends after an error).
    pub async fn next_event(&mut self) -> Result<Option<ViewEvent>> {
        loop {
            match self.events.try_recv() {
                Ok(item) => return item.map(Some),
                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(self.latest.take().map(ViewEvent::Frame)),
                Err(mpsc::error::TryRecvError::Empty) => {}
            }
            if let Some(frame) = self.latest.take() {
                return Ok(Some(ViewEvent::Frame(frame)));
            }
            tokio::select! {
                biased;
                item = self.events.recv() => {
                    return match item {
                        Some(item) => item.map(Some),
                        None => Ok(self.latest.take().map(ViewEvent::Frame)),
                    };
                }
                () = self.latest.ready.notified() => {}
            }
        }
    }

    /// Frames overwritten before the consumer took them (latest-frame-wins), since connect.
    pub fn dropped_frames(&self) -> u64 {
        self.latest.dropped()
    }

    /// Tells the server the operator pressed stop: it cancels the agent's in-flight command, detaches, and refuses
    /// browser commands until [`ViewClient::resume`].
    pub async fn stop(&self) -> Result<()> {
        self.commands.send(ViewCommand::Stop).await.map_err(|_| Error::Closed)
    }

    /// Tells the server the operator resumed the agent.
    pub async fn resume(&self) -> Result<()> {
        self.commands.send(ViewCommand::Resume).await.map_err(|_| Error::Closed)
    }

    /// Tells the server that this viewer shows the browser's own window: it gets no frames, and the browser makes none.
    pub async fn watch_window(&self) -> Result<()> {
        self.commands.send(ViewCommand::Window).await.map_err(|_| Error::Closed)
    }

    /// Tells the server that the operator uses the browser's window himself now: the agent waits until
    /// [`ViewClient::resume`].
    pub async fn take_over(&self) -> Result<()> {
        self.commands
            .send(ViewCommand::TakeOver)
            .await
            .map_err(|_| Error::Closed)
    }

    /// Turns pick mode on or off: on, the page highlights the element under the pointer and the next click reports it as
    /// a [`ViewEvent::Picked`] (the page gets no click); off, it ends. Queued like stop and resume.
    pub async fn set_pick(&self, on: bool) -> Result<()> {
        self.commands
            .send(ViewCommand::Pick { on })
            .await
            .map_err(|_| Error::Closed)
    }

    /// Tells the server the panel's viewport: `width` and `height` in physical panel pixels (each 16 to 8192) and
    /// `scale` (1 or 2). The extension applies the size at device scale 1, so CSS pixels equal physical pixels there. Queued like stop and resume: fails with [`Error::InvalidInput`] for a size or scale outside those limits
    /// (nothing is sent), and with [`Error::Closed`] once the connection has ended.
    pub async fn set_viewport(&self, width: u32, height: u32, scale: u32) -> Result<()> {
        check_viewport(width, height, scale)?;
        self.commands
            .send(ViewCommand::Viewport { width, height, scale })
            .await
            .map_err(|_| Error::Closed)
    }

    /// Sends one viewer input (mouse, wheel, key, text, navigate, history or reload). `id`, when set, is echoed in
    /// the server's [`ViewEvent::Ack`]. Queued like stop and resume: fails with [`Error::Closed`] once the connection
    /// has ended, and with [`Error::InvalidInput`] for a non-finite coordinate or delta (nothing is sent).
    pub async fn send_input(&self, input: ViewInput, id: Option<u64>) -> Result<()> {
        input.check()?;
        self.commands
            .send(ViewCommand::Input { input, id })
            .await
            .map_err(|_| Error::Closed)
    }
}

/// Refuses a viewport the daemon would not accept: each side must be in `16..=8192`, and the scale 1 or 2.
fn check_viewport(width: u32, height: u32, scale: u32) -> Result<()> {
    if !VIEWPORT_SIDE.contains(&width) || !VIEWPORT_SIDE.contains(&height) {
        return Err(Error::InvalidInput(format!(
            "viewport {width}x{height} is outside 16..=8192 per side"
        )));
    }
    if !matches!(scale, 1 | 2) {
        return Err(Error::InvalidInput(format!("viewport scale {scale} is not 1 or 2")));
    }
    Ok(())
}

/// Builds the request URL with the token, refusing anything that is not loopback `ws://` with a URL-safe token.
fn request_url(url: &str, token: &str) -> Result<String> {
    let loopback = ["ws://127.0.0.1:", "ws://localhost:", "ws://[::1]:"];
    if !loopback.iter().any(|prefix| url.starts_with(prefix)) || url.contains(['?', '#']) {
        return Err(Error::BadUrl(format!(
            "{url} is not a loopback ws:// URL without a query"
        )));
    }
    let token_ok = !token.is_empty() && token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b));
    if !token_ok {
        return Err(Error::BadUrl(
            "view token has characters outside the URL-safe set".to_owned(),
        ));
    }
    Ok(format!("{url}?token={token}"))
}

/// The reader task: reads the socket, forwards frames to the latest slot and other events to the queue, and sends
/// commands. Ends on a clean close, on an error (after reporting it), or when the client is dropped.
///
/// An event that does not fit in the full queue is held, and the socket is not read until it fits; commands are sent
/// all the while. Waiting for the queue inside the socket's arm blocked the commands too, so a caller that sends a
/// command before it reads events (Stop) waited for good.
async fn run(
    mut socket: Socket,
    events: mpsc::Sender<Result<ViewEvent>>,
    mut commands: mpsc::Receiver<ViewCommand>,
    latest: Arc<Latest>,
) {
    let mut held: Option<ViewEvent> = None;
    loop {
        tokio::select! {
            () = events.closed() => return,
            permit = events.reserve(), if held.is_some() => {
                let (Ok(permit), Some(event)) = (permit, held.take()) else { return };
                permit.send(Ok(event));
            }
            command = commands.recv() => {
                let Some(command) = command else { continue };
                let sent = match wire::command_text(&command) {
                    Ok(text) => socket.send(Message::text(text)).await.map_err(Error::from),
                    Err(err) => Err(err),
                };
                if let Err(err) = sent {
                    let _ = events.send(Err(err)).await;
                    return;
                }
            }
            incoming = socket.next(), if held.is_none() => match incoming {
                Some(Ok(Message::Text(text))) => match wire::parse_server_text(text.as_str()) {
                    Ok(Some(ViewEvent::Frame(frame))) => latest.put(frame),
                    Ok(Some(event)) => held = Some(event),
                    Ok(None) => {}
                    Err(err) => {
                        let _ = events.send(Err(err)).await;
                        return;
                    }
                },
                Some(Ok(Message::Close(_)) | Err(tokio_tungstenite::tungstenite::Error::ConnectionClosed)) | None => {
                    return;
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => {
                    let _ = events.send(Err(Error::from(err))).await;
                    return;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check_viewport;
    use crate::Error;

    #[test]
    fn viewport_limits_are_inclusive() {
        for (w, h, s) in [(16, 16, 1), (8192, 8192, 2), (1280, 800, 1), (16, 8192, 2)] {
            assert!(check_viewport(w, h, s).is_ok(), "{w}x{h} scale {s}");
        }
    }

    #[test]
    fn viewport_outside_the_limits_is_refused() {
        for (w, h, s) in [
            (15, 800, 1),
            (1280, 15, 1),
            (8193, 800, 1),
            (1280, 8193, 2),
            (0, 0, 1),
            (u32::MAX, 800, 1),
            (1280, 800, 0),
            (1280, 800, 3),
            (1280, 800, 4),
        ] {
            assert!(
                matches!(check_viewport(w, h, s), Err(Error::InvalidInput(_))),
                "{w}x{h} scale {s} must be refused"
            );
        }
    }
}
