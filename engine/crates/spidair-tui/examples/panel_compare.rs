//! Renders the current Rust run-tree panel (`RunPanel`, `Design::Rail`) from a recorded run timeline, as frames.
//!
//! `cargo run -q -p spidair-tui --example panel_compare -- <timeline.json> [--design rail|inline|spark] [--theme <file>] > rust.jsonl`
//!
//! `--design` picks the panel design (default `rail`). `--theme` is a Pi theme file (default
//! `$HOME/projects/spidair-dev/themes/spidair-minimal.json`), loaded with `Theme::load`; a missing or invalid file is an
//! error.
//!
//! The timeline (see `tools/ui-compare`) holds full run lists at given times: `snapshots[].t` in ms, `startedMs` and
//! `endedMs` in unix ms, `anchorUnixMs` the unix time of the replay's start. The panel is driven on a grid of
//! `frameMs` steps up to `durationMs`: each snapshot is handed to the panel when its time is reached, the panel is
//! ticked at every step, and the rendered rows are written as ANSI text. stdout holds only JSON lines: a `header`,
//! then one `{"t", "rows"}` per frame whose rows differ from the previous emitted frame (the first and the last
//! frame are always emitted). Diagnostics go to stderr.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use serde::Deserialize;
use serde_json::json;
use spidair_subagents::{RunNode, RunStatus};
use spidair_tui::Theme;
use spidair_tui::panel::{Design, RunPanel};
use unicode_width::UnicodeWidthStr;

/// The timeline written by the replay tool (camelCase JSON; unknown fields are ignored).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Timeline {
    panel_cols: u16,
    rows: u16,
    frame_ms: u64,
    anchor_unix_ms: u64,
    duration_ms: u64,
    snapshots: Vec<Snapshot>,
}

#[derive(Deserialize)]
struct Snapshot {
    t: u64,
    runs: Vec<Run>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Run {
    id: String,
    #[serde(default)]
    parent: Option<String>,
    agent: String,
    task: String,
    status: RunStatus,
    activity: String,
    tokens: u64,
    turns: u32,
    tool_calls: u32,
    started_ms: u64,
    #[serde(default)]
    ended_ms: Option<u64>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("panel_compare: {e}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "usage: panel_compare <timeline.json> [--design rail|inline|spark] [--theme <file>]";

/// The command line: the timeline path, the design and the theme file.
struct Args {
    timeline: PathBuf,
    design: Design,
    theme: PathBuf,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, Box<dyn Error>> {
    let mut args = args.into_iter();
    let timeline = args.next().ok_or(USAGE)?;
    let mut design = Design::Rail;
    let mut theme = default_theme();
    while let Some(flag) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        match flag.as_str() {
            "--design" => {
                design = Design::parse(&value).ok_or_else(|| format!("unknown design {value:?}; {USAGE}"))?;
            }
            "--theme" => theme = PathBuf::from(value),
            _ => return Err(format!("unknown argument {flag:?}; {USAGE}").into()),
        }
    }
    Ok(Args {
        timeline: PathBuf::from(timeline),
        design,
        theme,
    })
}

/// The operator's `spidair-minimal` theme in the harness checkout.
fn default_theme() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("projects/spidair-dev/themes/spidair-minimal.json")
}

/// The header's name for a design.
fn design_name(design: Design) -> &'static str {
    match design {
        Design::Rail => "rail",
        Design::Inline => "inline",
        Design::Spark => "spark",
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args = parse_args(std::env::args().skip(1))?;
    let timeline: Timeline = serde_json::from_str(&std::fs::read_to_string(&args.timeline)?)?;
    if timeline.frame_ms == 0 {
        return Err("frameMs must be > 0".into());
    }
    let grid = frame_grid(timeline.duration_ms, timeline.frame_ms)?;

    let theme = Theme::load(&args.theme)?;
    let base = Instant::now();
    let mut panel = RunPanel::new(args.design);
    panel.set_clock(base, timeline.anchor_unix_ms);
    let area = Rect::new(0, 0, timeline.panel_cols, timeline.rows);

    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    writeln!(
        out,
        "{}",
        json!({
            "kind": "header",
            "engine": "rust",
            "panel": design_name(args.design),
            "cols": timeline.panel_cols,
            "rows": timeline.rows,
            "frameMs": timeline.frame_ms,
        })
    )?;

    let last = grid.last().copied().unwrap_or(0);
    let mut next_snapshot = 0;
    let mut previous: Option<Vec<String>> = None;
    let mut emitted = 0_usize;
    for &t in &grid {
        while let Some(snapshot) = timeline.snapshots.get(next_snapshot).filter(|s| s.t <= t) {
            panel.set_runs(&build_tree(&snapshot.runs), base + Duration::from_millis(t));
            next_snapshot += 1;
        }
        panel.tick(base + Duration::from_millis(t));
        let rows = render_rows(&mut panel, area, &theme);
        if previous.as_ref() != Some(&rows) || t == last {
            writeln!(out, "{}", json!({ "t": t, "rows": rows }))?;
            emitted += 1;
            previous = Some(rows);
        }
    }
    out.flush()?;
    eprintln!(
        "panel_compare: {} grid steps, {} snapshots applied, {emitted} frames emitted",
        grid.len(),
        next_snapshot
    );
    Ok(())
}

/// `0, step, 2*step, ...` up to `duration`, then `duration` itself when the grid does not end on it.
fn frame_grid(duration: u64, step: u64) -> Result<Vec<u64>, Box<dyn Error>> {
    let mut grid: Vec<u64> = (0..=duration).step_by(usize::try_from(step)?).collect();
    if grid.last() != Some(&duration) {
        grid.push(duration);
    }
    Ok(grid)
}

/// Builds the nested run tree from the flat, insertion-ordered list. A run whose parent is not in the list is a root.
fn build_tree(runs: &[Run]) -> Vec<RunNode> {
    let ids: HashSet<&str> = runs.iter().map(|r| r.id.as_str()).collect();
    let mut children: HashMap<&str, Vec<&Run>> = HashMap::new();
    let mut roots = Vec::new();
    for run in runs {
        match run.parent.as_deref() {
            Some(parent) if ids.contains(parent) => children.entry(parent).or_default().push(run),
            _ => roots.push(run),
        }
    }
    roots.into_iter().map(|r| node(r, 0, &children)).collect()
}

fn node(run: &Run, depth: u32, children: &HashMap<&str, Vec<&Run>>) -> RunNode {
    RunNode {
        pid: None,
        id: run.id.clone(),
        parent: run.parent.clone(),
        agent: run.agent.clone(),
        model: None,
        thinking: None,
        task: run.task.clone(),
        status: run.status,
        depth,
        cwd: PathBuf::new(),
        worktree: None,
        output: PathBuf::new(),
        started_ms: run.started_ms,
        ended_ms: run.ended_ms,
        turns: run.turns,
        tool_calls: run.tool_calls,
        tokens: run.tokens,
        cache_read: 0,
        cost_usd: 0.0,
        subtree_tokens: 0,
        subtree_cost_usd: 0.0,
        allocation: None,
        activity: run.activity.clone(),
        question: None,
        children: children
            .get(run.id.as_str())
            .map(|kids| kids.iter().map(|k| node(k, depth + 1, children)).collect())
            .unwrap_or_default(),
    }
}

/// Renders the panel into a buffer of `area`'s size and returns its rows as ANSI text.
fn render_rows(panel: &mut RunPanel, area: Rect, theme: &Theme) -> Vec<String> {
    let mut buf = Buffer::empty(area);
    panel.render(area, &mut buf, theme);
    (area.top()..area.bottom()).map(|y| row_ansi(&buf, y)).collect()
}

/// One buffer row as ANSI text. SGR is written only when the style changes; a wide symbol's continuation cell is
/// skipped; the row ends with a reset.
fn row_ansi(buf: &Buffer, y: u16) -> String {
    let mut out = String::new();
    let mut current: Option<(Color, Color, Modifier)> = None;
    let mut x = 0;
    while x < buf.area.width {
        let cell = &buf[(x, y)];
        let style = (cell.fg, cell.bg, cell.modifier);
        if current != Some(style) {
            out.push_str("\x1b[0m");
            out.push_str(&sgr(style.0, style.1, style.2));
            current = Some(style);
        }
        let symbol = cell.symbol();
        out.push_str(symbol);
        x += if UnicodeWidthStr::width(symbol) >= 2 { 2 } else { 1 };
    }
    out.push_str("\x1b[0m");
    out
}

/// The SGR sequence that sets `fg`, `bg` and `modifier` from a reset state (empty when all are default).
fn sgr(fg: Color, bg: Color, modifier: Modifier) -> String {
    let mut codes: Vec<String> = Vec::new();
    let flags = [
        (Modifier::BOLD, "1"),
        (Modifier::DIM, "2"),
        (Modifier::ITALIC, "3"),
        (Modifier::UNDERLINED, "4"),
        (Modifier::REVERSED, "7"),
    ];
    for (flag, code) in flags {
        if modifier.contains(flag) {
            codes.push(code.to_owned());
        }
    }
    codes.extend(color_code(fg, false));
    codes.extend(color_code(bg, true));
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

/// Named colors by palette index: 0-7 normal, 8-15 bright.
const NAMED: [(Color, u8); 16] = [
    (Color::Black, 0),
    (Color::Red, 1),
    (Color::Green, 2),
    (Color::Yellow, 3),
    (Color::Blue, 4),
    (Color::Magenta, 5),
    (Color::Cyan, 6),
    (Color::Gray, 7),
    (Color::DarkGray, 8),
    (Color::LightRed, 9),
    (Color::LightGreen, 10),
    (Color::LightYellow, 11),
    (Color::LightBlue, 12),
    (Color::LightMagenta, 13),
    (Color::LightCyan, 14),
    (Color::White, 15),
];

/// The SGR parameter for a color: basic 16 for named colors, 256 or truecolor for indexed and RGB.
fn color_code(color: Color, background: bool) -> Option<String> {
    let (base, extended) = if background { (40_u8, 48) } else { (30_u8, 38) };
    if let Some((_, index)) = NAMED.iter().find(|(c, _)| *c == color) {
        let code = if *index < 8 { base + index } else { base + 52 + index };
        return Some(code.to_string());
    }
    match color {
        Color::Indexed(n) => Some(format!("{extended};5;{n}")),
        Color::Rgb(r, g, b) => Some(format!("{extended};2;{r};{g};{b}")),
        _ => None,
    }
}
