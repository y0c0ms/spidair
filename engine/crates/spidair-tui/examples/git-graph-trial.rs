//! The Git tab's commit graph as an image, for judging it on a real repository.
//!
//! `cargo run -p spidair-tui --example git-graph-trial -- <repo> [--width N] [--commits N]` opens the graph alone on the
//! alternate screen: the image column at the left (kitty graphics, sixel or half blocks, as the Diagrams tab draws
//! images), the short hash and the subject after it. `q` or `esc` quits, `j`/`k` (or the arrows, page up/down, home/end)
//! scroll. `--width N` draws the trial N columns wide (default: the terminal's width); `--commits N` loads N commits
//! (400 by default). A terminal that shows no image gets the text lanes.
//!
//! `cargo run -p spidair-tui --example git-graph-trial -- <repo> --png <out.png> [--rows N] [--cell WxH]` writes the graph
//! of the first N commits (40 by default) as a PNG instead: one lane of W pixels per column, one row of H pixels per
//! commit (default 10x20, a usual terminal cell).

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use spidair_tui::panel::git::graph_png;
use spidair_tui::panel::git::graph_trial::GraphTrial;
use spidair_tui::panel::image::detect;

/// How long a frame waits for a key before it is drawn again (the image worker's result lands between frames).
const FRAME: Duration = Duration::from_millis(150);

/// What the command line asks for.
struct Options {
    repo: PathBuf,
    png: Option<PathBuf>,
    rows: usize,
    cell: (u32, u32),
    width: Option<u16>,
    commits: usize,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = parse(&args).and_then(|options| match &options.png {
        Some(png) => write_png(&options, png),
        None => interactive(&options).map_err(|err| err.to_string()),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("git-graph-trial: {message}");
            eprintln!(
                "usage: git-graph-trial <repo> [--width N] [--commits N]\n       git-graph-trial <repo> --png <out.png> [--rows N] [--cell WxH]"
            );
            ExitCode::FAILURE
        }
    }
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut repo: Option<PathBuf> = None;
    let mut options = Options {
        repo: PathBuf::new(),
        png: None,
        rows: 40,
        cell: (10, 20),
        width: None,
        commits: 400,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--png" => options.png = Some(rest.next().ok_or("--png needs a file")?.into()),
            "--rows" => options.rows = number(rest.next(), "--rows")?,
            "--commits" => options.commits = number(rest.next(), "--commits")?,
            "--width" => options.width = Some(number(rest.next(), "--width")?),
            "--cell" => {
                let value = rest.next().ok_or("--cell needs WxH")?;
                let (w, h) = value.split_once('x').ok_or("--cell needs WxH")?;
                options.cell = (
                    w.parse().map_err(|_| "--cell width is not a number")?,
                    h.parse().map_err(|_| "--cell height is not a number")?,
                );
            }
            other if repo.is_none() && !other.starts_with("--") => repo = Some(other.into()),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    options.repo = repo.ok_or("no repository given")?;
    Ok(options)
}

fn number<T: std::str::FromStr>(value: Option<&String>, flag: &str) -> Result<T, String> {
    value
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| format!("{flag} needs a number"))
}

fn write_png(options: &Options, png: &std::path::Path) -> Result<(), String> {
    let bytes = graph_png(&options.repo, options.rows, options.cell)?;
    std::fs::write(png, bytes).map_err(|err| format!("{}: {err}", png.display()))?;
    println!(
        "wrote {} ({} commits, cell {}x{})",
        png.display(),
        options.rows,
        options.cell.0,
        options.cell.1
    );
    Ok(())
}

/// The trial on the alternate screen. The picture is removed from the terminal before the screen is left.
fn interactive(options: &Options) -> io::Result<()> {
    let caps = detect();
    let mut trial = GraphTrial::open(&options.repo, options.commits, caps).map_err(io::Error::other)?;
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, Hide)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
    let result = run(&mut terminal, &mut trial, options.width);
    trial.hide();
    flush_pending(&mut terminal, &mut trial)?;
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, Show)?;
    result
}

fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    trial: &mut GraphTrial,
    width: Option<u16>,
) -> io::Result<()> {
    let mut scroll = 0usize;
    loop {
        let size = terminal.size()?;
        let columns = width.unwrap_or(size.width).min(size.width);
        let area = Rect::new(0, 0, columns, size.height);
        terminal.draw(|frame| trial.draw(area, scroll, frame.buffer_mut()))?;
        flush_pending(terminal, trial)?;
        if !event::poll(FRAME)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let page = usize::from(size.height.max(2)) - 1;
        let last = trial.max_scroll();
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('j') | KeyCode::Down => scroll = (scroll + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => scroll = scroll.saturating_sub(1),
            KeyCode::PageDown => scroll = (scroll + page).min(last),
            KeyCode::PageUp => scroll = scroll.saturating_sub(page),
            KeyCode::Home => scroll = 0,
            KeyCode::End => scroll = last,
            _ => {}
        }
    }
}

/// Writes the image escapes queued by the last draw, after the frame.
fn flush_pending(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, trial: &mut GraphTrial) -> io::Result<()> {
    if let Some(bytes) = trial.take_pending_write() {
        terminal.backend_mut().write_all(&bytes)?;
        terminal.backend_mut().flush()?;
    }
    Ok(())
}
