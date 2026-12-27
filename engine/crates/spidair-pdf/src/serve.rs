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
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hayro::hayro_syntax::Pdf;

use crate::annot::Annot;
use crate::geometry::page_lines;
use crate::render::{RenderPart, page_sizes, render_window};
use crate::store::{self, Signed, Stamp};
use crate::text::page_text;
use crate::textbox;
use crate::wire::{Envelope, Reply, Request, parse_request};

/// The helper's idle time before it exits.
pub const IDLE: Duration = Duration::from_secs(60);

/// The last PDF opened, with the file stamp it was read at.
struct Opened {
    path: PathBuf,
    stamp: Stamp,
    /// The PDF without this program's marks, which the tab draws itself.
    pdf: Pdf,
    /// The marks.
    annots: Vec<Annot>,
    signed: Option<Signed>,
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
        Request::TextBox { annot, scale } => return text_box(env.id, annot, *scale),
        Request::Info { path }
        | Request::Render { path, .. }
        | Request::Text { path, .. }
        | Request::Save { path, .. } => path,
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
            annots: current.annots.clone(),
            signed: current.signed.clone(),
            ..Reply::default()
        },
        Request::Render {
            page,
            scale,
            x,
            y,
            w,
            h,
            annots,
            marks,
            ..
        } => {
            let on_page: Vec<Annot> = annots.iter().filter(|a| a.page == *page).cloned().collect();
            let part = RenderPart {
                index: *page,
                scale: *scale,
                window: [*x, *y, *w, *h],
            };
            match render_window(&current.pdf, part, &on_page, marks) {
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
        Request::Save {
            out,
            annots,
            notes,
            seen,
            ..
        } => match store::save(path, out, annots, notes, *seen) {
            Ok(count) => Reply {
                id: env.id,
                ok: true,
                text: Some(count.to_string()),
                ..Reply::default()
            },
            Err(e) => Reply::failed(env.id, e),
        },
        Request::TextBox { annot, scale } => text_box(env.id, annot, *scale),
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

/// The reply with the picture of a text box.
fn text_box(id: u64, annot: &Annot, scale: f32) -> Reply {
    let encoded = textbox::picture(annot, scale).and_then(|picture| {
        let mut png = io::Cursor::new(Vec::new());
        picture
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|e| format!("cannot encode the text: {e}"))?;
        Ok((picture.dimensions(), png.into_inner()))
    });
    match encoded {
        Ok((size, png)) => Reply {
            id,
            ok: true,
            size: Some(size),
            png: Some(STANDARD.encode(png)),
            ..Reply::default()
        },
        Err(e) => Reply::failed(id, e),
    }
}

/// Makes `opened` the PDF at `path`, reading the file again when it is not the one open or its stamp changed.
fn ensure_open(path: &Path, opened: &mut Option<Opened>) -> Result<(), String> {
    let stamp = store::stamp(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    if let Some(cur) = opened.as_ref()
        && cur.path == path
        && cur.stamp == stamp
    {
        return Ok(());
    }
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let parse = |bytes| Pdf::new(bytes).map_err(|e| format!("not a readable PDF: {e:?}"));
    let signed = store::signed(&bytes);
    let mut pdf = parse(bytes.clone())?;
    let mut annots = Vec::new();
    if store::has_marks(&pdf) {
        let (marks, plain) = store::split(&bytes, &pdf)?;
        annots = marks;
        pdf = parse(plain)?;
    }
    *opened = Some(Opened {
        path: path.to_path_buf(),
        stamp,
        pdf,
        annots,
        signed,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use super::*;

    /// A reader whose input stays open for as long as the sender lives: the loop must end on its idle time, not on the input.
    struct Silent(mpsc::Receiver<()>);

    impl io::Read for Silent {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            Ok(0)
        }
    }

    #[test]
    fn the_loop_ends_when_no_request_comes_for_the_idle_time() {
        let (_open, never) = mpsc::channel();
        let (done_tx, done) = mpsc::channel();
        thread::spawn(move || {
            let mut out = Vec::new();
            let result = run(BufReader::new(Silent(never)), &mut out, Duration::from_millis(20));
            let _ = done_tx.send((result, out));
        });
        let (result, out) = done
            .recv_timeout(Duration::from_secs(10))
            .expect("the loop ends while its input is still open");
        result.expect("an idle loop ends cleanly");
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
