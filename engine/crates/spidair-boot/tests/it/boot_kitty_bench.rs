//! Frame times of the boot animation, both paths, over a full boot at 100x30 and 60x20. Ignored by default: run in
//! release with `cargo test --release -p spidair-tui --test it boot_frame_times -- --ignored --nocapture`. The kitty
//! bytes go to /dev/null (the syscall cost, not the terminal's own work), and the cells are 10 by 20 pixels.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use crossterm::event::Event;
use ratatui::backend::TestBackend;
use ratatui::widgets::Paragraph;
use ratatui::{Frame, Terminal};
use spidair_boot::kitty_path::{FrameStats, KittyPath};
use spidair_boot::player::{SPIDAIR, Surface, play};
use spidair_theme::Theme;

struct Bench {
    origin: Instant,
    now: Duration,
    term: Terminal<TestBackend>,
    size: (u16, u16),
    /// Render time of each frame (text part), in order; `show_cursor` false for the boot frames.
    renders: Vec<(Duration, bool)>,
    sink: std::fs::File,
}

impl Surface for Bench {
    fn now(&self) -> Instant {
        self.origin + self.now
    }

    fn size(&self) -> io::Result<(u16, u16)> {
        Ok(self.size)
    }

    fn render(&mut self, show_cursor: bool, render: &mut dyn FnMut(&mut Frame<'_>)) -> io::Result<()> {
        let t = Instant::now();
        self.term
            .draw(|frame| render(frame))
            .map_err(|e| -> io::Error { match e {} })?;
        self.renders.push((t.elapsed(), show_cursor));
        self.now += Duration::from_millis(16);
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        self.now += timeout;
        Ok(None)
    }

    fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.sink.write_all(bytes)
    }

    fn cell_px(&self) -> (u16, u16) {
        (10, 20)
    }
}

fn base(frame: &mut Frame<'_>) {
    frame.render_widget(Paragraph::new("UI base"), frame.area());
}

/// The value at percentile `p` (integer percent) of the sorted `v`, in ms.
fn pct(v: &[Duration], p: usize) -> f64 {
    v.get(v.len().saturating_sub(1) * p / 100)
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

/// `name p50/p95/max` of one part of the kitty frames, in ms.
fn part_line(name: &str, parts: &[FrameStats], f: fn(&FrameStats) -> Duration) -> String {
    let mut v: Vec<Duration> = parts.iter().map(f).collect();
    v.sort();
    format!("{name} {:.2}/{:.2}/{:.2}", pct(&v, 50), pct(&v, 95), pct(&v, 100))
}

fn report(label: &str, mut frames: Vec<Duration>) {
    frames.sort();
    let max = frames.last().map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    println!(
        "{label:<22} frames {:>4}  p50 {:>6.2} ms  p95 {:>6.2} ms  max {:>6.2} ms",
        frames.len(),
        pct(&frames, 50),
        pct(&frames, 95),
        max
    );
}

#[test]
#[ignore = "a measurement: run in release with --ignored --nocapture"]
fn boot_frame_times() {
    for (cols, rows) in [(100_u16, 30_u16), (60, 20)] {
        for kitty in [false, true] {
            let mut bench = Bench {
                origin: Instant::now(),
                now: Duration::ZERO,
                term: Terminal::new(TestBackend::new(cols, rows)).expect("backend"),
                size: (cols, rows),
                renders: Vec::new(),
                sink: OpenOptions::new().write(true).open("/dev/null").expect("/dev/null"),
            };
            let mut path = KittyPath::default();
            let mut timed = Vec::new();
            if kitty {
                play(&mut bench, &SPIDAIR, &mut base, &Theme::default(), Some(&mut path)).expect("play");
            } else {
                play(&mut bench, &SPIDAIR, &mut base, &Theme::default(), None).expect("play");
            }
            // Frame i of the boot: its render, then (kitty) its show, the stats in the same order.
            let boot: Vec<Duration> = bench.renders.iter().filter(|(_, c)| !c).map(|(d, _)| *d).collect();
            for (i, render) in boot.iter().enumerate() {
                let extra = path
                    .stats
                    .get(i)
                    .map_or(Duration::ZERO, |s| s.raster + s.compress + s.write);
                timed.push(*render + extra);
            }
            let label = format!("{cols}x{rows} {}", if kitty { "kitty" } else { "text" });
            report(&label, timed);
            if kitty {
                let parts: Vec<FrameStats> = path.stats.iter().take(boot.len()).copied().collect();
                let line = |name: &str, f: fn(&FrameStats) -> Duration| part_line(name, &parts, f);
                let zipped = parts.iter().filter(|s| s.compressed).count();
                let bytes = parts.iter().map(|s| s.bytes).max().unwrap_or(0);
                println!(
                    "    kitty p50/p95/max ms: {}  {}  {}  max bytes {bytes}, deflated {zipped}/{}",
                    line("raster", |s| s.raster),
                    line("compress", |s| s.compress),
                    line("write", |s| s.write),
                    parts.len()
                );
            }
        }
    }
}
