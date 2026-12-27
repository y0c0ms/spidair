//! Kitty image probe: a 2x2 red PNG in a 40x12 area, drawn through ratatui and then written out of band with
//! [`ImageView::take_pending_write`]. Run inside a kitty-graphics terminal:
//! `cargo run -p spidair-tui --example kitty_probe`. It holds the picture for `--hold N` seconds (default 8).

use std::io::{Cursor, Write};
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use ratatui::layout::Rect;
use spidair_tui::panel::image::{Caps, Format, ImageMode, ImageView};

fn main() -> std::io::Result<()> {
    let hold = std::env::args()
        .skip_while(|a| a != "--hold")
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(8_u64);
    let mut png = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(RgbImage::from_pixel(2, 2, Rgb([255, 0, 0])))
        .write_to(&mut png, ImageFormat::Png)
        .map_err(std::io::Error::other)?;

    let caps = Caps {
        kitty: true,
        sixel: false,
        color: true,
        truecolor: true,
    };
    let mut view = ImageView::with_caps(ImageMode::On, caps);
    view.set_source(png.into_inner(), Format::Png);
    let area = Rect::new(2, 1, 40, 12);

    let mut term = ratatui::init();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut written = false;
    while !written && Instant::now() < deadline {
        term.draw(|frame| {
            frame.render_widget(
                ratatui::widgets::Paragraph::new("kitty probe: image below"),
                Rect::new(0, 0, 60, 1),
            );
            view.render(area, frame.buffer_mut());
        })?;
        if let Some(bytes) = view.take_pending_write() {
            let mut out = std::io::stdout().lock();
            out.write_all(&bytes)?;
            out.flush()?;
            written = true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_secs(hold));
    ratatui::restore();
    if written {
        Ok(())
    } else {
        Err(std::io::Error::other("no kitty write within 5 s"))
    }
}
