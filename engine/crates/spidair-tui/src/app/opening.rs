//! The first thing on screen while the engine loads: the boot animation, or, where it does not run, the loading bar of a big
//! session. It has the terminal and draws on a thread of its own, so it keeps moving while the main thread works. The app
//! takes the terminal over when it is ready ([`Opening::take`]), on the same buffer: no blank screen comes between them.
//!
//! Every start has one, so that no start is without a picture: until the host says what to show ([`Opening::show`]) nothing is
//! drawn, and a start that is still not there after [`REVEAL`] gets the loading bar, whatever holds it. A start that waits
//! for one thing that does not answer (`spidair_types::startup_steps`) names it, and ctrl+c ends it.

use std::io;
use std::sync::{Arc, OnceLock};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use spidair_theme::{Theme, Token};
use spidair_types::startup_steps::waited_for;

use super::term::Term;
use crate::boot::glyph::GlyphTier;
use crate::boot::kitty_path::{self, KittyPath};
use crate::boot::player::{self, Boot, Show};
use crate::boot::pose;
use crate::boot::scene;

/// A start that is ready sooner and has nothing to show for it goes straight to the app: a bar would only flash.
const REVEAL: Duration = Duration::from_millis(700);
/// The start waits this long for one thing: the screen says what it is and how to give up.
const STUCK: Duration = Duration::from_secs(1);
/// A step takes this long, whatever it does: ctrl+c ends the start from now on, and the screen says so. Before, a ctrl+c is a key
/// like any other, kept for the app.
const LONG: Duration = Duration::from_secs(5);
/// The exit code of a start ended with ctrl+c (128 + SIGINT, as a shell counts).
const INTERRUPTED: i32 = 130;
/// How often the loading bar is drawn: often enough that its elapsed time and its fill move at every look.
const BAR_REDRAW: Duration = Duration::from_millis(50);
/// Longest bar, in columns: a wider one is no easier to read.
const BAR_MAX: u16 = 72;
/// A whole bar, or a whole part of it: shares and fills are counted in thousandths.
const WHOLE: u64 = 1000;
/// The least share of the bar either part gets, so that both are seen.
const PART_MIN: u64 = 150;
/// A session file under this size is not worth naming: it is read in one frame.
const NAMED_MIN_BYTES: u64 = 1 << 20;

/// One step of a start: what it is called on screen, the startup mark that ends it (`spidair_types::startup_mark`), and how
/// long it is expected to take, which is its share of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadStep {
    /// The mark that says the step is done.
    pub ends: &'static str,
    /// What the step does, in the user's words.
    pub label: &'static str,
    /// Its measured time.
    pub expected: Duration,
    /// This step reads the session file: its bytes say how far it is. The first part of the bar ends with it.
    pub reads_file: bool,
}

/// Told what each step took, by the mark that ends it, when the app takes over: the next start's expected times.
pub type StepTimes = Box<dyn FnOnce(Vec<(&'static str, Duration)>) + Send>;

/// How the opening looks: the theme and the glyph tier of the app that follows it.
#[derive(Debug, Clone)]
pub struct Look {
    /// The colours.
    pub theme: Theme,
    /// The glyph set the terminal draws.
    pub tier: GlyphTier,
}

/// Whether the boot animation runs here: the host allows it (`on`), the terminal draws the mascot (the nerd tier; the
/// others show no mascot), and it is one the animation runs in ([`player::enabled_here`]).
pub fn animates(on: bool, tier: GlyphTier) -> bool {
    tier == GlyphTier::Nerd && player::enabled_here(on)
}

/// The start's screen, from the first moment until the app takes the terminal. Dropping it gives the terminal back.
pub struct Opening {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<io::Result<Option<Stage>>>>>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

struct State {
    order: Order,
    /// What to draw, once the host said so: the animation (`true`) or the bar, and its look.
    scene: Option<(bool, Look)>,
    /// The thread gave the terminal back for a question (see [`Opening::pause`]).
    paused: bool,
    progress: Progress,
    done: Option<StepTimes>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    Draw,
    Pause,
    End,
}

/// What the app takes over: the terminal, the animation to end when one plays, and the keys that were read.
pub(super) struct Stage {
    pub(super) term: Term,
    pub(super) show: Option<Show>,
    pub(super) typed: Vec<Event>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Opening {
    /// Starts the thread that draws. It leaves the terminal alone until [`Opening::show`], or until [`REVEAL`] has passed:
    /// then it draws the loading bar in `plain`, a look that needs no file. `steps` are the steps of the start in order.
    /// Entering the terminal can wait for its answer, so that is on the thread too: a terminal that cannot be entered is the
    /// app's error when it takes over. `None` when there is no thread to draw on.
    pub fn start(plain: Look, steps: Vec<LoadStep>) -> Option<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                order: Order::Draw,
                scene: None,
                paused: false,
                progress: Progress::new(steps, Instant::now()),
                done: None,
            }),
            changed: Condvar::new(),
        });
        let drawn = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("spidair-opening".into())
            .spawn(move || {
                let Some((animate, look)) = first_scene(&drawn, plain) else {
                    return Ok(None);
                };
                if animate {
                    // The animation asks the terminal for pictures, which takes what is typed out of its input. The question about
                    // the keyboard comes first: it keeps the keys.
                    animation(Term::enter()?, &drawn, &look).map(Some)
                } else {
                    bar(Term::enter_unasked()?, &drawn, &look, Vec::new(), false).map(Some)
                }
            })
            .ok()?;
        Some(Self {
            shared,
            thread: Mutex::new(Some(thread)),
        })
    }

    /// Takes the terminal now and draws the boot animation (`animate`, see [`animates`]) or the loading bar. No effect once
    /// something is drawn.
    pub fn show(&self, animate: bool, look: Look) {
        let mut state = self.shared.lock();
        if state.scene.is_none() {
            state.scene = Some((animate, look));
        }
        self.shared.changed.notify_all();
    }

    /// The session the start reads: the size of its file, the time each step is expected to take for that size, and who is
    /// told the times they took. The steps are the ones the opening was started with.
    pub fn session(&self, size: u64, steps: Vec<LoadStep>, done: StepTimes) {
        let mut state = self.shared.lock();
        state.progress.session(size, steps);
        state.done = Some(done);
    }

    /// Counts `bytes` more read from the session file.
    pub fn read(&self, bytes: u64) {
        let mut state = self.shared.lock();
        state.progress.read = state.progress.read.saturating_add(bytes);
    }

    /// The startup mark `mark` was reached: the step it ends, and every one before it, is done.
    pub fn reached(&self, mark: &str) {
        self.shared.lock().progress.reached(mark, Instant::now());
    }

    /// Gives the terminal back to the normal screen and cooked mode, for a question the start asks before the app is up (an
    /// external provider to approve). Returns once it is given back. [`Opening::unpause`] takes it again.
    pub fn pause(&self) {
        self.order(Order::Pause, true);
    }

    /// Takes the terminal back after [`Opening::pause`] and draws on.
    pub fn unpause(&self) {
        self.order(Order::Draw, false);
    }

    /// Gives the thread an order and waits until the terminal is (`paused`) or is not given back.
    fn order(&self, order: Order, paused: bool) {
        let mut state = self.shared.lock();
        state.order = order;
        self.shared.changed.notify_all();
        while state.paused != paused && self.running() {
            let wait = self.shared.changed.wait_timeout(state, BAR_REDRAW);
            state = wait.unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn running(&self) -> bool {
        let thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Ends the drawing and hands over the terminal; `None` when it was taken before, or the start was done before anything
    /// was drawn.
    pub(super) fn take(&self) -> Option<io::Result<Stage>> {
        let thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        let done = {
            let mut state = self.shared.lock();
            state.order = Order::End;
            let times = state.progress.times(Instant::now());
            state.done.take().map(|done| (done, times))
        };
        self.shared.changed.notify_all();
        let ended = thread.join();
        if let Some((done, times)) = done {
            done(times);
        }
        ended
            .unwrap_or_else(|_| Err(io::Error::other("the loading screen stopped")))
            .transpose()
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        // The terminal comes back with the stage, whose drop restores it.
        drop(self.take());
    }
}

/// Waits until there is something to draw: what the host shows, or the loading bar in `plain` after [`REVEAL`]. `None` when the
/// start is done first. A question asked meanwhile finds the terminal as it was.
fn first_scene(shared: &Shared, plain: Look) -> Option<(bool, Look)> {
    let mut reveal = Instant::now() + REVEAL;
    let mut state = shared.lock();
    loop {
        match state.order {
            Order::End => return None,
            Order::Pause => {
                state.paused = true;
                shared.changed.notify_all();
                state = shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                reveal = Instant::now() + REVEAL;
            }
            Order::Draw => {
                state.paused = false;
                shared.changed.notify_all();
                if let Some(scene) = state.scene.clone() {
                    return Some(scene);
                }
                let left = reveal.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    // What the host says from now on comes too late: one start has one picture.
                    state.scene = Some((false, plain.clone()));
                    return Some((false, plain));
                }
                let wait = shared.changed.wait_timeout(state, left);
                state = wait.unwrap_or_else(PoisonError::into_inner).0;
            }
        }
    }
}

/// What the start waits for and for how long, once that is [`STUCK`].
fn stuck() -> Option<(String, Duration)> {
    waited_for().filter(|(_, waited)| *waited >= STUCK)
}

fn is_ctrl_c(ev: &Event) -> bool {
    matches!(ev, Event::Key(key) if key.kind == KeyEventKind::Press
        && key.code == KeyCode::Char('c')
        && key.modifiers.contains(KeyModifiers::CONTROL))
}

/// Ctrl+c on a start that waits, for what `why` says: nothing else can end a call that does not answer, so the process ends
/// here. The terminal is given back first.
#[expect(
    clippy::print_stderr,
    clippy::exit,
    reason = "the terminal is back on the normal screen, and the process ends with this line: its main thread cannot"
)]
fn give_up(why: &str) -> ! {
    Term::suspend();
    eprintln!("spidair: stopped while {why}.");
    std::process::exit(INTERRUPTED)
}

/// A step named by its label, as [`give_up`] says it.
fn in_step(label: &str) -> String {
    format!("starting ({label})")
}

/// Keeps what is typed at a start that waits; ctrl+c ends it.
fn read_keys(typed: &mut Vec<Event>, why: &str) -> io::Result<()> {
    while event::poll(Duration::ZERO)? {
        typed.push(event::read()?);
    }
    if typed.iter().any(is_ctrl_c) {
        give_up(why);
    }
    Ok(())
}

/// Handles a pause; `true` when the drawing ends.
fn ordered(shared: &Shared, term: &mut Term) -> io::Result<bool> {
    let mut state = shared.lock();
    if state.order == Order::Pause {
        Term::suspend();
        state.paused = true;
        shared.changed.notify_all();
        while state.order == Order::Pause {
            state = shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        if state.order == Order::Draw {
            term.resume()?;
        }
        state.paused = false;
        shared.changed.notify_all();
    }
    Ok(state.order == Order::End)
}

/// The boot animation in `look`, from now on. The spider is an image when the terminal draws kitty graphics (probed once,
/// here, before the first frame).
pub(super) fn new_show(look: Look) -> Show {
    let kitty = kitty_path::enabled_here().then(KittyPath::default);
    let boot = Boot {
        art: look.tier,
        ..player::SPIDAIR
    };
    Show::new(boot, look.theme, kitty, Instant::now())
}

/// Asks the terminal what its keyboard can do, after the first picture: a terminal that never answers holds the question for 2 s.
pub(super) fn ask_once<W: io::Write>(term: &mut Term<W>, asked: &mut bool) -> io::Result<()> {
    ask_once_with(term, asked, || {
        crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
    })
}

/// Asks the terminal once, the answer to "has it flags" given by `supported` so a test can give both answers.
pub(super) fn ask_once_with<W: io::Write>(
    term: &mut Term<W>,
    asked: &mut bool,
    supported: impl FnOnce() -> bool,
) -> io::Result<()> {
    if *asked {
        return Ok(());
    }
    *asked = true;
    term.ask_keyboard(supported())
}

/// The boot animation: it plays, and holds, until the app is ready. Its label names the step once there is something to wait for.
fn animation(mut term: Term, shared: &Shared, look: &Look) -> io::Result<Stage> {
    let mut show = new_show(look.clone());
    let started = Instant::now();
    while !ordered(shared, &mut term)? {
        let now = Instant::now();
        let holds = now.duration_since(started).as_secs_f64() * 1000.0 >= pose::GRAB_MS;
        // The mascot is for a start that goes on. One that is stuck says what it waits for, in the middle of the screen.
        if stuck().is_some() {
            let typed = show.abandon(&mut term)?;
            return bar(term, shared, look, typed, true);
        }
        let (label, long, step) = {
            let state = shared.lock();
            let progress = &state.progress;
            (progress.label(now, holds), progress.is_long(now), progress.current())
        };
        show.load_frame(&mut term, &label)?;
        if long && show.typed().iter().any(is_ctrl_c) {
            give_up(&in_step(step));
        }
    }
    Ok(Stage {
        term,
        show: Some(show),
        typed: Vec::new(),
    })
}

/// The loading bar, and in its place what the start waits for once it is stuck. `typed` are the keys read so far, and
/// `asked` whether the terminal was asked about its keyboard ([`ask_once`]). The bar reads
/// none: what is typed stays in the terminal for the app.
fn bar(mut term: Term, shared: &Shared, look: &Look, mut typed: Vec<Event>, mut asked: bool) -> io::Result<Stage> {
    while !ordered(shared, &mut term)? {
        if let Some((what, waited)) = stuck() {
            read_keys(&mut typed, &format!("waiting for {what}, which does not answer"))?;
            term.draw_with(false, &mut |frame| draw_wait(frame, &what, waited, look))?;
        } else {
            let view = shared.lock().progress.view(Instant::now());
            if view.long {
                read_keys(&mut typed, &in_step(view.label))?;
            }
            term.draw_with(false, &mut |frame| draw_bar(frame, &view, look))?;
        }
        ask_once(&mut term, &mut asked)?;
        let state = shared.lock();
        if state.order == Order::Draw {
            drop(shared.changed.wait_timeout(state, BAR_REDRAW));
        }
    }
    ask_once(&mut term, &mut asked)?;
    Ok(Stage {
        term,
        show: None,
        typed,
    })
}

/// Where a start is: the steps in order, and the one that runs.
struct Progress {
    steps: Vec<LoadStep>,
    /// The step that runs; `steps.len()` when all are done.
    at: usize,
    since: Instant,
    /// What each step that is done took; a step a later mark ended with its own is not in it.
    took: Vec<(&'static str, Duration)>,
    started: Instant,
    /// The size of the session file, once it is known.
    size: Option<u64>,
    read: u64,
}

/// What the bar shows of a [`Progress`] at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct View {
    title: String,
    label: &'static str,
    /// The first part's share of the bar: the steps up to the session file. In thousandths, as the fills.
    split: u64,
    /// How much of each part is filled.
    file: u64,
    rest: u64,
    elapsed: Duration,
    /// The step takes long: ctrl+c ends the start now (see [`LONG`]).
    long: bool,
}

impl View {
    /// The whole bar in percent. It is never 100: the prompt is what follows.
    fn percent(&self) -> u64 {
        let done = self.split * self.file + (WHOLE - self.split) * self.rest;
        (done * 100 / (WHOLE * WHOLE)).min(99)
    }
}

impl Progress {
    fn new(steps: Vec<LoadStep>, now: Instant) -> Self {
        Self {
            steps,
            at: 0,
            since: now,
            took: Vec::new(),
            started: now,
            size: None,
            read: 0,
        }
    }

    fn session(&mut self, size: u64, steps: Vec<LoadStep>) {
        self.size = Some(size);
        self.steps = steps;
    }

    /// The step `mark` ends is done, and so is every one before it. A mark that ends no step changes nothing.
    fn reached(&mut self, mark: &str, now: Instant) {
        if let Some(step) = self.steps.iter().position(|step| step.ends == mark)
            && step >= self.at
        {
            self.took
                .push((self.steps[step].ends, now.saturating_duration_since(self.since)));
            self.at = step + 1;
            self.since = now;
        }
    }

    /// What each step took when the app takes over at `now`, which ends the last one.
    fn times(&self, now: Instant) -> Vec<(&'static str, Duration)> {
        let mut took = self.took.clone();
        if let Some(step) = self.steps.get(self.at) {
            took.push((step.ends, now.saturating_duration_since(self.since)));
        }
        took
    }

    /// The name of the step that runs; after the last one, the last one's.
    fn current(&self) -> &'static str {
        self.steps
            .get(self.at)
            .or(self.steps.last())
            .map_or("Loading", |step| step.label)
    }

    /// How much of step `i` is done, in thousandths. The file's read is known by its bytes; any other step is taken by its
    /// expected time, evenly until most of it is done and then ever slower, so that a slow one still moves and never looks
    /// finished.
    fn part(&self, i: usize, now: Instant) -> u64 {
        if i != self.at {
            return if i < self.at { WHOLE } else { 0 };
        }
        let expected = micros(self.steps[i].expected).max(1);
        let spent = micros(now.saturating_duration_since(self.since));
        let by_time = if spent < expected {
            share(spent, expected) * 85 / 100
        } else {
            850 + share(spent - expected, spent) * 14 / 100
        };
        let by_bytes = match self.size {
            Some(size) if self.steps[i].reads_file => share(self.read, size).min(990),
            _ => 0,
        };
        by_time.max(by_bytes)
    }

    fn view(&self, now: Instant) -> View {
        // The time of a part of the steps, and how much of it is done.
        let part = |steps: std::ops::Range<usize>| {
            steps.fold((0, 0), |(all, done), i| {
                let time = micros(self.steps[i].expected);
                (all + time, done + time * self.part(i, now) / WHOLE)
            })
        };
        let after_file = self.steps.iter().position(|step| step.reads_file).map_or(0, |i| i + 1);
        let (file_time, file_done) = part(0..after_file);
        let (rest_time, rest_done) = part(after_file..self.steps.len());
        View {
            title: self.size.map_or_else(
                || "Starting spidair".to_owned(),
                |size| format!("Loading session ({})", size_label(size)),
            ),
            label: self.current(),
            split: share(file_time, file_time + rest_time).clamp(PART_MIN, WHOLE - PART_MIN),
            file: share(file_done, file_time),
            rest: share(rest_done, rest_time),
            elapsed: now.saturating_duration_since(self.started),
            long: self.is_long(now),
        }
    }

    /// Whether the step that runs takes long (see [`LONG`]).
    fn is_long(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= LONG
    }

    /// The animation's label: the launcher's own while the start is short, the step that runs once the spider `holds` or
    /// when a big session is read. It counts the time, so it moves also while the spider rests between two heaves.
    fn label(&self, now: Instant, holds: bool) -> String {
        let mut elapsed = seconds(now.saturating_duration_since(self.started));
        if self.is_long(now) {
            elapsed.push_str(" \u{b7} ctrl+c quits");
        }
        if self.size.is_some_and(|size| size >= NAMED_MIN_BYTES) {
            format!(
                "{}\u{2026} {} % \u{b7} {elapsed}",
                self.current(),
                self.view(now).percent()
            )
        } else if holds {
            format!("{}\u{2026} {elapsed}", self.current())
        } else {
            scene::LABEL.to_owned()
        }
    }
}

/// `part` of `whole` in thousandths, at most all of it; nothing of nothing.
fn share(part: u64, whole: u64) -> u64 {
    part.min(whole).saturating_mul(WHOLE).checked_div(whole).unwrap_or(0)
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX / WHOLE)
}

/// The time so far, in tenths of a second.
fn seconds(elapsed: Duration) -> String {
    format!("{:.1} s", elapsed.as_secs_f64())
}

/// A file size as the loading screen names it: whole megabytes, or gigabytes to one decimal.
fn size_label(bytes: u64) -> String {
    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;
    if bytes >= GB {
        format!("{}.{} GB", bytes / GB, (bytes % GB) * 10 / GB)
    } else {
        format!("{} MB", bytes.div_ceil(MB))
    }
}

/// The bar: a title, the two parts (the file, then the steps after it) with a gap between them, the step that runs with the
/// percentage, and the time so far.
fn draw_bar(frame: &mut Frame<'_>, view: &View, look: &Look) {
    let area = frame.area();
    let width = area.width.saturating_sub(4).min(BAR_MAX);
    let [_, middle, _] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(5), Constraint::Fill(1)]).areas(area);
    let left = area.x + (area.width - width) / 2;
    let row = |n: u16| Rect::new(left, middle.y + n, width, 1).intersection(middle);
    let (dim, text) = (look.theme.fg(Token::Dim), look.theme.fg(Token::Text));
    frame.render_widget(
        Paragraph::new(Line::styled(view.title.as_str(), text)).centered(),
        row(0),
    );
    frame.render_widget(Paragraph::new(bar_line(view, width, look)), row(2));
    let percent = format!("{} %", view.percent());
    frame.render_widget(Paragraph::new(Line::styled(view.label, text)), row(3));
    frame.render_widget(Paragraph::new(Line::styled(percent, text)).right_aligned(), row(3));
    let elapsed = seconds(view.elapsed);
    if view.long {
        frame.render_widget(Paragraph::new(Line::styled("ctrl+c quits", dim)), row(4));
    }
    frame.render_widget(Paragraph::new(Line::styled(elapsed, dim)).right_aligned(), row(4));
}

/// What the start waits for, how long it has, and what the user can do.
fn draw_wait(frame: &mut Frame<'_>, what: &str, waited: Duration, look: &Look) {
    let area = frame.area();
    let width = area.width.saturating_sub(4).min(BAR_MAX);
    let (dim, text) = (look.theme.fg(Token::Dim), look.theme.fg(Token::Text));
    let lines = vec![
        Line::styled("Starting spidair", text),
        Line::default(),
        Line::styled(format!("Waiting for {what}"), look.theme.fg(Token::Warning)),
        Line::default(),
        Line::styled(
            format!("No answer for {}. It goes on when one comes.", seconds(waited)),
            dim,
        ),
        Line::styled("ctrl+c quits", text),
    ];
    // A long path takes more than one row: the block is centred by the rows it needs.
    let rows = |line: &Line<'_>| line.width().div_ceil(usize::from(width.max(1))).max(1);
    let height = u16::try_from(lines.iter().map(rows).sum::<usize>()).unwrap_or(area.height);
    let top = area.y + area.height.saturating_sub(height) / 2;
    let left = area.x + (area.width - width) / 2;
    let block = Rect::new(left, top, width, area.bottom().saturating_sub(top));
    frame.render_widget(Paragraph::new(lines).centered().wrap(Wrap { trim: true }), block);
}

/// The two parts of the bar in `width` columns, one column of space between them.
fn bar_line(view: &View, width: u16, look: &Look) -> Line<'static> {
    let (full, empty) = if look.tier == GlyphTier::Ascii {
        ("=", "-")
    } else {
        ("━", "─")
    };
    let (done, left) = (look.theme.fg(Token::Accent), look.theme.fg(Token::Dim));
    let columns = u64::from(width.saturating_sub(1));
    let first = columns * view.split / WHOLE;
    let part = |columns: u64, filled: u64| {
        let on = columns * filled / WHOLE;
        let cells = |glyph: &str, n: u64| glyph.repeat(usize::try_from(n).unwrap_or(0));
        [
            Span::styled(cells(full, on), done),
            Span::styled(cells(empty, columns - on), left),
        ]
    };
    let [a, b] = part(first, view.file);
    let [c, d] = part(columns - first, view.rest);
    Line::from(vec![a, b, Span::raw(" "), c, d])
}

/// Sends every startup mark to `opening` until it is dropped (one start per process).
pub fn follow_marks(opening: &Arc<Opening>) {
    static FOLLOWED: OnceLock<()> = OnceLock::new();
    let opening = Arc::downgrade(opening);
    if FOLLOWED.set(()).is_ok() {
        spidair_types::watch_startup_marks(Box::new(move |mark| {
            if let Some(opening) = opening.upgrade() {
                opening.reached(mark);
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    const MB: u64 = 1 << 20;

    fn steps() -> Vec<LoadStep> {
        let step = |ends, label, ms| LoadStep {
            ends,
            label,
            expected: Duration::from_millis(ms),
            reads_file: ends == "file",
        };
        vec![
            step("file", "Loading file", 500),
            step("tools", "Preparing the tools", 200),
            step("screen", "Showing the conversation", 300),
        ]
    }

    fn after(progress: &Progress, ms: u64) -> View {
        progress.view(progress.started + Duration::from_millis(ms))
    }

    fn progress() -> Progress {
        let mut progress = Progress::new(Vec::new(), Instant::now());
        progress.session(153 * MB, steps());
        progress
    }

    /// The first part is the bytes of the file, the second the steps after it by their time; the bar moves at every
    /// moment, never back, and is not full before the prompt.
    #[test]
    fn the_bar_always_moves_and_is_never_full_while_it_loads() {
        let mut progress = progress();
        let at = |progress: &Progress, ms| {
            let view = after(progress, ms);
            (view.label, view.file + view.rest, view.percent())
        };
        assert_eq!(after(&progress, 0).percent(), 0);
        progress.read = 77 * MB;
        let half = after(&progress, 10);
        assert_eq!((half.file, half.rest), (503, 0), "{half:?}");
        let mut last = at(&progress, 10);
        assert_eq!(last.0, "Loading file");
        let start = progress.started;
        for (mark, from) in [("file", 400), ("tools", 900), ("screen", 9000)] {
            progress.reached(mark, start + Duration::from_millis(from));
            for ms in (from..from + 5000).step_by(300) {
                let now = at(&progress, ms);
                assert!(now.1 >= last.1, "{mark}, {ms}: {last:?} to {now:?}");
                assert!(now.2 < 100, "{now:?}");
                last = now;
            }
        }
        assert_eq!(last.0, "Showing the conversation");
        // A step far over its time still moves.
        let mut slow = self::progress();
        slow.reached("file", slow.started);
        let (a, b) = (after(&slow, 600), after(&slow, 900));
        assert!(b.rest > a.rest && b.rest < 400, "{a:?} {b:?}");
    }

    #[test]
    fn a_mark_ends_its_step_and_those_before_it_and_never_goes_back() {
        let mut progress = progress();
        let now = progress.started;
        progress.reached("tools", now);
        assert_eq!(progress.current(), "Showing the conversation");
        progress.reached("file", now);
        progress.reached("another mark", now);
        assert_eq!(progress.current(), "Showing the conversation");
        let times = progress.times(now + Duration::from_millis(40));
        assert_eq!(
            times,
            [("tools", Duration::ZERO), ("screen", Duration::from_millis(40))]
        );
    }

    fn screen(cols: u16, view: &View, tier: GlyphTier) -> Vec<String> {
        let look = Look {
            theme: Theme::default(),
            tier,
        };
        let mut term = Terminal::new(TestBackend::new(cols, 9)).unwrap();
        term.draw(|frame| draw_bar(frame, view, &look)).unwrap();
        let buf = term.backend().buffer();
        let row = |y| {
            (0..cols)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        (0..9).map(row).collect()
    }

    /// Both parts are drawn with one gap between them, on a wide and on a narrow screen; the step and the percentage fit.
    #[test]
    fn the_two_parts_of_the_bar_wide_and_narrow() {
        let view = View {
            title: "Loading session (153 MB)".into(),
            label: "Preparing the tools",
            split: 500,
            file: WHOLE,
            rest: 500,
            elapsed: Duration::from_millis(1250),
            long: false,
        };
        for (cols, bar) in [(120, 72), (40, 36)] {
            let rows = screen(cols, &view, GlyphTier::Unicode);
            let line = rows[4].trim();
            assert_eq!(line.chars().count(), bar, "{rows:#?}");
            let [file, rest] = line.split(' ').collect::<Vec<_>>()[..] else {
                panic!("two parts: {line}");
            };
            assert!(file.chars().all(|c| c == '━'), "{file}");
            assert!(rest.starts_with('━') && rest.ends_with('─'), "{rest}");
            assert!(rows[2].contains("Loading session (153 MB)"), "{rows:#?}");
            assert!(
                rows[5].contains("Preparing the tools") && rows[5].ends_with("75 %"),
                "{rows:#?}"
            );
            assert!(rows[6].ends_with("1.2 s"), "{rows:#?}");
        }
        let ascii = screen(40, &view, GlyphTier::Ascii);
        assert!(ascii[4].trim().bytes().all(|b| b"=- ".contains(&b)), "{}", ascii[4]);
    }

    #[test]
    fn the_animation_names_the_step_only_when_there_is_a_wait() {
        let mut small = Progress::new(steps(), Instant::now());
        let now = small.started;
        assert_eq!(small.label(now, false), scene::LABEL);
        assert_eq!(
            small.label(now + Duration::from_millis(2700), true),
            "Loading file… 2.7 s"
        );
        small.session(153 * MB, steps());
        assert_eq!(small.label(now, false), "Loading file… 0 % · 0.0 s");
    }

    #[test]
    fn a_size_is_named_in_whole_megabytes() {
        assert_eq!(size_label(273 << 20), "273 MB");
        assert_eq!(size_label((273 << 20) - 1), "273 MB", "a part megabyte is rounded up");
        assert_eq!(size_label(3 << 30), "3.0 GB");
    }
}
