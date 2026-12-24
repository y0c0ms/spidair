//! Whether a frame an [`ImageView`] asked its worker for is still on the way. Nothing wakes the screen when one is ready, so
//! the view's owner draws again while one is.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::slot::Slot;
use super::{ImageView, Job, Ready, process};

/// The thread that makes a view's frames. A job it can make nothing of leaves its ticket in `failed`.
pub(super) fn spawn_worker(failed: &Arc<AtomicU64>) -> Arc<Slot<Job, Ready>> {
    let failed = Arc::clone(failed);
    Slot::spawn(move |job: &Job| {
        let ready = process(job);
        if ready.is_none() {
            failed.store(job.ticket, Ordering::Release);
        }
        ready
    })
}

impl ImageView {
    /// Whether the last frame asked for is neither taken nor refused: the next render may have it.
    #[must_use]
    pub fn pending(&self) -> bool {
        let taken = self.shown.as_ref().map_or(0, |ready| ready.ticket);
        taken < self.last_ticket && !self.failed()
    }

    /// Whether the last frame asked for does not decode: it will not come.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.last_ticket > 0 && self.failed.load(Ordering::Acquire) == self.last_ticket
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::thread;
    use std::time::{Duration, Instant};

    use image::{ImageFormat, RgbImage};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::super::{Caps, Format, ImageMode};
    use super::*;

    const AREA: Rect = Rect::new(0, 0, 10, 5);
    const SIXEL: Caps = Caps {
        kitty: false,
        sixel: true,
        color: true,
        truecolor: true,
    };

    fn view(bytes: Vec<u8>) -> ImageView {
        let mut view = ImageView::with_caps(ImageMode::On, SIXEL);
        view.set_source(bytes, Format::Png);
        view
    }

    fn wait_until(done: impl FnMut() -> bool) {
        let mut done = done;
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "within ten seconds");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_frame_is_pending_until_a_render_takes_it() {
        let mut png = Cursor::new(Vec::new());
        RgbImage::new(20, 20)
            .write_to(&mut png, ImageFormat::Png)
            .expect("a PNG");
        let mut view = view(png.into_inner());
        assert!(!view.pending() && !view.failed(), "nothing was asked for yet");
        let mut buf = Buffer::empty(AREA);
        view.render(AREA, &mut buf);
        assert!(view.pending() && !view.failed());
        wait_until(|| {
            view.render(AREA, &mut buf);
            !view.pending()
        });
        assert!(!view.failed());
    }

    #[test]
    fn a_frame_that_does_not_decode_is_not_waited_for() {
        let mut view = view(b"not a picture".to_vec());
        view.render(AREA, &mut Buffer::empty(AREA));
        wait_until(|| view.failed());
        assert!(!view.pending());
    }
}
