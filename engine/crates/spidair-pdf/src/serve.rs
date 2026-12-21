//! The helper's loop: one request per stdin line, one reply per stdout line, in order. The loop ends when stdin closes or
//! when no request came for `idle` (the extension starts the helper again on the next PDF).
//!
//! The last PDF opened is kept (its page sizes, its bytes) while its file does not change; a change of the file (its
//! length or modified time) reopens it.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hayro::hayro_syntax::Pdf;

use crate::export::export;
use crate::geometry::page_lines;
use crate::render::{page_sizes, render_window};
use crate::text::page_text;
use crate::wire::{Envelope, InkStroke, Reply, Request, parse_request};

/// The helper's idle time before it exits.
pub const IDLE: Duration = Duration::from_secs(60);

/// The last PDF opened, with the file stamp it was read at.
struct Opened {
    path: PathBuf,
    stamp: (u64, Option<SystemTime>),
    pdf: Pdf,
}

/// Reads requests from `input` and writes their replies to `output` until `input` ends or `idle` passes with none.
pub fn run(input: impl BufRead + Send + 'static, mut output: impl Write, idle: Duration) -> io::Result<()> {
    let (tx, rx) = mpsc::channel::<io::Result<String>>();
    thread::spawn(move || {
        for line in input.lines() {
            if tx.send(line).is_err() {
                return;
            }
        }
    });
    let mut opened: Option<Opened> = None;
    loop {
        let line = match rx.recv_timeout(idle) {
            Ok(line) => line?,
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return Ok(()),
        };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match parse_request(&line) {
            Ok(env) => answer(&env, &mut opened),
            Err(e) => Reply::failed(0, e),
        };
        let text = serde_json::to_string(&reply).map_err(io::Error::other)?;
        writeln!(output, "{text}")?;
        output.flush()?;
    }
}

/// The reply to one request. Every failure is a reply, never a panic: a bad PDF is one request's error.
fn answer(env: &Envelope, opened: &mut Option<Opened>) -> Reply {
    let path = match &env.request {
        Request::Info { path }
        | Request::Render { path, .. }
        | Request::Text { path, .. }
        | Request::Export { path, .. } => path,
    };
    if let Err(e) = ensure_open(path, opened) {
        return Reply::failed(env.id, e);
    }
    let Some(current) = opened.as_ref() else {
        return Reply::failed(env.id, "no PDF is open");
    };
    match &env.request {
        Request::Info { .. } => Reply {
            id: env.id,
            ok: true,
            pages: Some(page_sizes(&current.pdf)),
            ..Reply::default()
        },
        Request::Render {
            page,
            scale,
            x,
            y,
            w,
            h,
            ink,
            marks,
            ..
        } => {
            let strokes: Vec<InkStroke> = ink.iter().filter(|s| s.page == *page).cloned().collect();
            match render_window(&current.pdf, *page, *scale, [*x, *y, *w, *h], &strokes, marks) {
                Ok(png) => Reply {
                    id: env.id,
                    ok: true,
                    size: Some((*w, *h)),
                    png: Some(STANDARD.encode(png)),
                    ..Reply::default()
                },
                Err(e) => Reply::failed(env.id, e),
            }
        }
        Request::Export {
            out, strokes, notes, ..
        } => match export(path, out, strokes, notes) {
            Ok(count) => Reply {
                id: env.id,
                ok: true,
                text: Some(count.to_string()),
                ..Reply::default()
            },
            Err(e) => Reply::failed(env.id, e),
        },
        Request::Text { page, .. } => match page_text(path, *page) {
            Ok(text) => Reply {
                id: env.id,
                ok: true,
                text: Some(text),
                lines: page_lines(&current.pdf, *page).ok(),
                ..Reply::default()
            },
            Err(e) => Reply::failed(env.id, e),
        },
    }
}

/// Makes `opened` the PDF at `path`, reading the file again when it is not the one open or its stamp changed.
fn ensure_open(path: &Path, opened: &mut Option<Opened>) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let stamp = (meta.len(), meta.modified().ok());
    if let Some(cur) = opened.as_ref()
        && cur.path == path
        && cur.stamp == stamp
    {
        return Ok(());
    }
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let pdf = Pdf::new(bytes).map_err(|e| format!("not a readable PDF: {e:?}"))?;
    *opened = Some(Opened {
        path: path.to_path_buf(),
        stamp,
        pdf,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use super::*;

    /// A reader that never has a line in time: the loop must end on its idle time, not on the input.
    struct Silent;

    impl io::Read for Silent {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            thread::sleep(Duration::from_millis(500));
            Ok(0)
        }
    }

    #[test]
    fn the_loop_ends_when_no_request_comes_for_the_idle_time() {
        let mut out = Vec::new();
        run(BufReader::new(Silent), &mut out, Duration::from_millis(20)).expect("an idle loop ends cleanly");
        assert!(out.is_empty(), "no reply without a request");
    }

    #[test]
    fn a_missing_file_is_a_failed_reply_and_the_loop_goes_on() {
        let input = "{\"id\":1,\"op\":\"info\",\"path\":\"/no/such/file.pdf\"}\n{\"id\":2,\"op\":\"nope\"}\n";
        let mut out = Vec::new();
        run(Cursor::new(input.as_bytes().to_vec()), &mut out, Duration::from_secs(5))
            .expect("the loop ends at input end");
        let replies: Vec<Reply> = String::from_utf8(out)
            .expect("utf-8 replies")
            .lines()
            .map(|l| serde_json::from_str(l).expect("a reply line"))
            .collect();
        assert_eq!(replies.len(), 2);
        assert!(!replies[0].ok && replies[0].error.as_deref().unwrap_or("").contains("cannot open"));
        assert_eq!(replies[1].id, 0, "a line that is not a request is answered with id 0");
        assert!(!replies[1].ok);
    }
}
