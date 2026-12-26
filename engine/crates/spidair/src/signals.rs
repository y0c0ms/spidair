//! Stop requests from the operating system: SIGTERM and SIGHUP on unix, the console close on Windows (Ctrl-C is
//! [`crate::app`]'s interrupt). Each request is one exit code, the conventional `128 + signal` (Pi's print mode exits
//! the same way: 143 for SIGTERM, 129 for SIGHUP). A repeated request forces the exit, as in Pi.

use std::io;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// Exit code of a SIGTERM stop.
#[cfg(unix)]
const TERM_CODE: u8 = 143;
/// Exit code of a SIGHUP stop (also used for the Windows console close: the terminal went away).
const HUP_CODE: u8 = 129;

/// Starts listening for stop requests and returns the exit code of each one, in order. The first request is sent
/// to the receiver; a second one exits the process at once with the same code. Must run on a tokio runtime.
///
/// # Errors
/// The OS refuses to install a handler.
#[cfg(unix)]
pub(crate) fn stop_requests() -> io::Result<UnboundedReceiver<u8>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        let mut received = 0_usize;
        loop {
            let code = tokio::select! {
                Some(()) = term.recv() => TERM_CODE,
                Some(()) = hup.recv() => HUP_CODE,
                else => return,
            };
            if !forward(&tx, code, &mut received) {
                return;
            }
        }
    });
    Ok(rx)
}

/// Starts listening for stop requests and returns the exit code of each one, in order (see the unix version).
///
/// # Errors
/// The OS refuses to install a handler.
#[cfg(windows)]
pub(crate) fn stop_requests() -> io::Result<UnboundedReceiver<u8>> {
    let mut close = tokio::signal::windows::ctrl_close()?;
    let (tx, rx) = unbounded_channel();
    tokio::spawn(async move {
        let mut received = 0_usize;
        while close.recv().await.is_some() {
            if !forward(&tx, HUP_CODE, &mut received) {
                return;
            }
        }
    });
    Ok(rx)
}

/// Sends the first request on `tx`; a repeated one exits the process with `code` (the stop is not waited for).
/// False when nobody listens any more.
#[expect(
    clippy::exit,
    reason = "a repeated stop request forces the exit, as in Pi's print mode"
)]
fn forward(tx: &UnboundedSender<u8>, code: u8, received: &mut usize) -> bool {
    *received += 1;
    if *received > 1 {
        spidair_search::stop_browsers();
        std::process::exit(i32::from(code));
    }
    tx.send(code).is_ok()
}
