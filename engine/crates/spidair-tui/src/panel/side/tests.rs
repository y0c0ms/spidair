//! Unit tests of [`SidePanel`]: keys, width, focus, mouse, badges, motion.

use std::any::Any;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use super::*;
use crate::panel::motion;
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// A view that records the keys and clicks it gets.
struct Fake {
    id: &'static str,
    icon: ViewIcon,
    badge: Badge,
    loading: bool,
    wanted: Option<u16>,
    keys: Vec<KeyCode>,
    mouse: usize,
    eats_mouse: bool,
    eats_keys: bool,
    help: &'static [KeyHelp],
    /// What the view does with `Esc` (see [`SideView::modal`] and [`SideView::takes_esc`]).
    esc: EscMode,
}

/// The `Esc` a [`Fake`] takes: the panel's own, every key (a box), or an inner focus of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EscMode {
    #[default]
    Panel,
    Modal,
    Inner,
}

impl Fake {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            icon: ViewIcon::Agents,
            badge: Badge::None,
            loading: false,
            wanted: None,
            keys: Vec::new(),
            mouse: 0,
            eats_mouse: true,
            eats_keys: true,
            help: &[],
            esc: EscMode::Panel,
        }
    }
}

impl SideView for Fake {
    fn id(&self) -> &'static str {
        self.id
    }
    fn title(&self) -> &str {
        self.id
    }
    fn icon(&self) -> ViewIcon {
        self.icon
    }
    fn badge(&self) -> Badge {
        self.badge
    }
    fn loading(&self) -> bool {
        self.loading
    }
    fn wanted_width(&self, _total: u16) -> Option<u16> {
        self.wanted
    }
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCtx<'_>) {
        buf.set_stringn(
            area.x,
            area.y,
            self.id,
            usize::from(area.width),
            ratatui::style::Style::default(),
        );
    }
    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.keys.push(key.code);
        self.eats_keys
    }
    fn key_help(&self) -> &'static [KeyHelp] {
        self.help
    }
    fn modal(&self) -> bool {
        self.esc == EscMode::Modal
    }
    fn takes_esc(&self) -> bool {
        self.esc == EscMode::Inner
    }
    fn on_mouse(&mut self, _ev: MouseEvent, _area: Rect, _wheel: Wheel) -> bool {
        self.mouse += 1;
        self.eats_mouse
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Applies `f` to the view at `i` when it is a [`Fake`].
fn tweak(v: &mut Box<dyn SideView>, f: impl FnOnce(&mut Fake)) {
    if let Some(fake) = v.as_any_mut().downcast_mut::<Fake>() {
        f(fake);
    }
}

/// A view type the panel does not hold.
struct Other;

fn boxed(ids: &[&'static str]) -> Vec<Box<dyn SideView>> {
    ids.iter()
        .map(|id| Box::new(Fake::new(id)) as Box<dyn SideView>)
        .collect()
}

fn five() -> SidePanel {
    SidePanel::new(boxed(&["a", "b", "c", "d", "e"]), false)
}

/// Five tabs and the Settings tab (`alt+0`) last.
fn five_and_settings() -> SidePanel {
    SidePanel::new(boxed(&["a", "b", "c", "d", "settings"]), false)
}

fn alt(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

fn plain(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// Column of the panel's divider on the 60-column test screen.
const DIVIDER: u16 = 30;

/// Renders into a 60x10 screen; the panel (divider included) sits at columns 30..60.
fn rendered(panel: &mut SidePanel) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, 60, 10));
    panel.render(
        Rect::new(DIVIDER, 0, 30, 10),
        &mut buf,
        &Theme::default(),
        Instant::now(),
    );
    buf
}

#[test]
fn register_appends_after_the_built_ins_and_keeps_their_numbers() {
    let mut p = five();
    assert_eq!(p.register(Box::new(Fake::new("ext"))), Some(5), "the sixth tab");
    assert!(p.handle_key(alt(KeyCode::Char('1'))));
    assert_eq!(p.current_id(), Some("a"), "alt+1 is still the first built-in");
    assert!(p.handle_key(alt(KeyCode::Char('6'))));
    assert_eq!(p.current_id(), Some("ext"), "alt+6 selects the registered view");
    assert_eq!(p.register(Box::new(Fake::new("a"))), None, "a duplicate id is refused");
    assert_eq!(p.view_ids(), ["a", "b", "c", "d", "e", "ext"], "and not added");
    assert!(p.step(1));
    assert_eq!(
        p.current_id(),
        Some("a"),
        "the duplicate was not added: right wraps to the first"
    );
}

#[test]
fn a_tab_asked_for_before_its_view_registers_is_selected_when_it_registers() {
    let mut p = five();
    assert!(!p.select_when_registered("wanted"), "no such view yet");
    assert_eq!(
        p.current_id(),
        Some("a"),
        "the first tab shows until the wanted one registers"
    );
    assert_eq!(p.register(Box::new(Fake::new("ext"))), Some(5));
    assert_eq!(p.current_id(), Some("a"), "another view's registration does not select");
    assert_eq!(p.register(Box::new(Fake::new("wanted"))), Some(6));
    assert_eq!(p.current_id(), Some("wanted"), "the wanted tab shows once it registers");
}

#[test]
fn a_pick_before_the_late_registration_wins() {
    let mut p = five();
    assert!(!p.select_when_registered("wanted"));
    assert!(p.select("c"), "the operator picks another tab");
    assert_eq!(p.register(Box::new(Fake::new("wanted"))), Some(5));
    assert_eq!(p.current_id(), Some("c"), "the late view does not steal the tab");
}

#[test]
fn a_wanted_tab_that_exists_is_selected_at_once() {
    let mut p = five();
    assert!(p.select_when_registered("d"));
    assert_eq!(p.current_id(), Some("d"));
}

#[test]
fn alt_digits_select_and_out_of_range_is_not_used() {
    let mut p = five();
    assert!(p.handle_key(alt(KeyCode::Char('3'))));
    assert_eq!(p.current_id(), Some("c"));
    assert!(p.handle_key(alt(KeyCode::Char('1'))));
    assert_eq!(p.current_id(), Some("a"));
    assert!(!p.handle_key(alt(KeyCode::Char('9'))), "no ninth view");
    assert_eq!(p.current_id(), Some("a"));
    // Choosing a tab hands it the keys (the Notes tab needs `n`, Files `/`), so a plain digit belongs to the view
    // until Esc gives the keys back.
    assert!(p.focused(), "alt+1 focused the chosen tab");
    assert!(
        p.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        "Esc is the panel's, it gives the keys back"
    );
    assert!(!p.focused(), "Esc returns the keys");
    assert!(
        !p.handle_key(plain(KeyCode::Char('2'))),
        "digits without alt are not the panel's"
    );
}

#[test]
fn alt_arrows_are_not_the_panels() {
    // Alt+Left/Right are the editor's word movement (the operator uses them constantly): the panel leaves them alone.
    let mut p = five();
    assert!(!p.handle_key(alt(KeyCode::Left)));
    assert!(!p.handle_key(alt(KeyCode::Right)));
    assert_eq!(p.current_id(), Some("a"), "no tab step");
    assert!(p.step(-1), "the step itself stays (the wheel over the header uses it)");
    assert_eq!(p.current_id(), Some("e"), "back from the first wraps to the last");
}

#[test]
fn select_by_id_and_step_on_empty_panel() {
    let mut p = five();
    assert!(p.select("d"));
    assert_eq!(p.current_id(), Some("d"));
    assert!(!p.select("zzz"));
    let mut empty = SidePanel::new(Vec::new(), true);
    assert!(!empty.step(1));
    assert_eq!(empty.current_id(), None);
    assert!(!empty.select_index(0));
}

#[test]
fn alt_minus_and_equals_change_width_in_steps_and_clamp() {
    let mut p = five();
    assert_eq!(p.width_pct(), DEFAULT_WIDTH_PCT);
    assert!(p.handle_key(alt(KeyCode::Char('-'))));
    assert_eq!(p.width_pct(), 26);
    assert!(p.handle_key(alt(KeyCode::Char('='))));
    assert_eq!(p.width_pct(), 30);
    for _ in 0..20 {
        p.handle_key(alt(KeyCode::Char('-')));
    }
    assert_eq!(p.width_pct(), WIDTH_MIN_PCT);
    for _ in 0..20 {
        p.handle_key(alt(KeyCode::Char('=')));
    }
    assert_eq!(p.width_pct(), WIDTH_MAX_PCT);
    p.set_width_pct(5);
    assert_eq!(p.width_pct(), 26, "the floor is a whole legible column");
}

#[test]
fn alt_zero_shows_the_settings_tab_and_esc_or_alt_zero_gives_the_keys_back() {
    let mut p = five_and_settings();
    assert!(!p.focused());
    assert!(p.handle_key(alt(KeyCode::Char('0'))));
    assert!(p.focused());
    assert_eq!(p.current_id(), Some("settings"));
    // Focused, alt+digits still switch tabs (they are the panel's own chrome), and the new tab keeps the keys.
    assert!(p.handle_key(alt(KeyCode::Char('2'))));
    assert_eq!(p.current_id(), Some("b"), "alt+2 selects the second tab");
    assert!(p.focused(), "the chosen tab keeps the keys");
    assert!(
        p.handle_key(plain(KeyCode::Char('x'))),
        "the focused tab's view uses a plain key"
    );
    assert!(p.handle_key(plain(KeyCode::Esc)));
    assert!(!p.focused());
    assert!(
        !p.handle_key(plain(KeyCode::Char('y'))),
        "unfocused plain keys are not the panel's"
    );
}

#[test]
fn alt_zero_from_another_tab_selects_the_settings_tab_and_again_gives_the_keys_back() {
    let mut p = five_and_settings();
    assert!(p.handle_key(alt(KeyCode::Char('2'))));
    assert!(p.handle_key(alt(KeyCode::Char('0'))));
    assert_eq!(
        p.current_id(),
        Some("settings"),
        "alt+0 selects the Settings tab from any tab"
    );
    assert!(p.focused());
    assert!(p.handle_key(alt(KeyCode::Char('0'))));
    assert!(!p.focused(), "alt+0 with the keys gives them back");
}

#[test]
fn view_downcast_and_mark_unseen_visit_rules() {
    let mut p = five();
    assert!(p.view::<Fake>().is_some());
    assert!(p.view_mut::<Fake>().is_some());
    assert!(p.view::<Other>().is_none());
    p.mark_unseen("c");
    p.mark_unseen("a");
    p.mark_unseen("zzz");
    assert!(p.unseen.contains("c"));
    assert!(!p.unseen.contains("a"), "the current view is never unseen");
    p.select("c");
    assert!(!p.unseen.contains("c"), "visiting clears the mark");
}

#[test]
fn badge_rule() {
    let mut views = boxed(&["a", "b", "c"]);
    tweak(&mut views[1], |f| f.badge = Badge::Dot);
    tweak(&mut views[2], |f| f.badge = Badge::Count(0));
    let mut p = SidePanel::new(views, true);
    assert_eq!(p.shown_badge(1), Badge::None, "a dot needs unseen content");
    p.mark_unseen("b");
    assert_eq!(p.shown_badge(1), Badge::Dot);
    assert_eq!(p.shown_badge(2), Badge::None, "a zero count shows nothing");
    p.select_index(1);
    assert_eq!(p.shown_badge(1), Badge::None, "the current view shows no dot");
    p.set_low_motion(false);
    assert!(!p.animating(Instant::now()));
}

#[test]
fn count_badges_show_without_unseen_and_pulse_only_for_dots() {
    let mut views = boxed(&["a", "b"]);
    tweak(&mut views[1], |f| f.badge = Badge::Count(4));
    let p = SidePanel::new(views, false);
    assert_eq!(p.shown_badge(1), Badge::Count(4));
    assert!(!p.animating(Instant::now()), "a count does not pulse");
}

#[test]
fn icon_click_selects_and_header_wheel_steps() {
    let mut p = five();
    let _ = rendered(&mut p);
    let (_, slot3) = p.hits[2];
    let out = p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), slot3.x + 1, slot3.y));
    assert_eq!(out, MouseOutcome::Consumed);
    assert_eq!(p.current_id(), Some("c"));

    let header_col = p.hits[0].1.x;
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::ScrollDown, header_col, 0)),
        MouseOutcome::Consumed
    );
    assert_eq!(p.current_id(), Some("d"));
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::ScrollUp, header_col, 0)),
        MouseOutcome::Consumed
    );
    assert_eq!(p.current_id(), Some("c"));
}

#[test]
fn divider_press_starts_resize_and_drag_follows() {
    let mut p = five();
    let _ = rendered(&mut p);
    // The panel is columns 30..60 of a 60-column screen: column 30 is the divider.
    let out = p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), DIVIDER, 4));
    assert_eq!(
        out,
        MouseOutcome::Resize(48),
        "(60 - 30 - 1) * 100 / 60 is 48: the divider's second column is not the panel's width"
    );
    assert_eq!(p.width_pct(), 48);
    let out = p.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 40, 4));
    assert_eq!(out, MouseOutcome::Resize(31), "(60 - 40 - 1) * 100 / 60 is 31");
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 40, 4)),
        MouseOutcome::Consumed
    );
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 20, 4)),
        MouseOutcome::Ignored
    );
}

#[test]
fn both_divider_columns_start_a_drag() {
    let mut p = five();
    let _ = rendered(&mut p);
    let out = p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), DIVIDER + 1, 4));
    assert_eq!(
        out,
        MouseOutcome::Resize(48),
        "the divider's second column grabs the same drag"
    );
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), DIVIDER + 1, 4)),
        MouseOutcome::Consumed
    );
}

#[test]
fn dragging_draws_the_divider_lit_in_both_columns() {
    let mut p = five();
    p.set_dragging(true);
    let buf = rendered(&mut p);
    let accent = Theme::default().color(Token::Accent);
    for (x, glyph) in [(DIVIDER, "┃"), (DIVIDER + 1, " ")] {
        assert_eq!(buf[(x, 4)].symbol(), glyph, "column {x} is the double line or blank");
        assert_eq!(buf[(x, 4)].fg, accent, "column {x} is the accent blue");
        assert!(buf[(x, 4)].modifier.contains(Modifier::BOLD), "column {x} is bold");
    }
    p.set_dragging(false);
    let buf = rendered(&mut p);
    assert_eq!(
        buf[(DIVIDER, 4)].symbol(),
        "┃",
        "the divider is a plain line once the drag is over"
    );
    assert_ne!(buf[(DIVIDER, 4)].fg, accent);
}

#[test]
fn body_gets_press_and_wheel() {
    let mut p = five();
    let _ = rendered(&mut p);
    let body = mouse(MouseEventKind::ScrollDown, 45, 5);
    assert_eq!(p.handle_mouse(body), MouseOutcome::Consumed);
    assert_eq!(p.view::<Fake>().map(|f| f.mouse), Some(1));
    if let Some(f) = p.view_mut::<Fake>() {
        f.eats_mouse = false;
    }
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 45, 5)),
        MouseOutcome::Ignored
    );
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, 5)),
        MouseOutcome::Ignored
    );
}

#[test]
fn mouse_before_first_render_is_ignored() {
    let mut p = five();
    assert_eq!(
        p.handle_mouse(mouse(MouseEventKind::ScrollDown, 45, 0)),
        MouseOutcome::Ignored
    );
}

#[test]
fn low_motion_switch_is_instant_and_has_no_deadline() {
    let mut p = SidePanel::new(boxed(&["a", "b"]), true);
    let now = Instant::now();
    p.select_index(1);
    assert!(p.slide.is_none(), "no slide with low motion");
    assert!(p.next_deadline(now).is_none());
    assert!(!p.tick(now + Duration::from_secs(1)));
}

#[test]
fn low_motion_still_has_no_deadline_for_dots_or_loading() {
    let mut views = boxed(&["a", "b"]);
    tweak(&mut views[1], |f| {
        f.badge = Badge::Dot;
        f.loading = true;
    });
    let mut p = SidePanel::new(views, true);
    p.mark_unseen("b");
    assert!(p.next_deadline(Instant::now()).is_none());
    assert!(!p.tick(Instant::now() + Duration::from_secs(5)));
}

#[test]
fn slide_runs_for_200_ms_then_stops() {
    let mut p = SidePanel::new(boxed(&["a", "b", "c"]), false);
    let t0 = Instant::now();
    p.select_index(2);
    assert!(p.slide.is_some());
    assert!(p.next_deadline(t0).is_some());
    assert!(p.tick(t0 + Duration::from_millis(50)), "a frame of the slide moved");
    assert!(p.slide.is_some());
    assert!(p.tick(t0 + Duration::from_millis(300)), "the last frame moved too");
    assert!(p.slide.is_none());
    assert!(p.next_deadline(t0 + Duration::from_millis(300)).is_none());
    assert!(!p.tick(t0 + Duration::from_millis(400)), "nothing moves");
}

#[test]
fn slide_direction_follows_the_new_side() {
    let mut p = SidePanel::new(boxed(&["a", "b", "c"]), false);
    p.select_index(1);
    assert_eq!(p.slide.map(|s| (s.from, s.dir)), Some((0, 1)));
    p.select_index(0);
    assert_eq!(p.slide.map(|s| (s.from, s.dir)), Some((1, -1)));
}

#[test]
fn dot_pulse_has_deadlines_only_while_visible() {
    let mut views = boxed(&["a", "b"]);
    tweak(&mut views[1], |f| f.badge = Badge::Dot);
    let mut p = SidePanel::new(views, false);
    let now = Instant::now();
    assert!(p.next_deadline(now).is_none(), "no unseen dot yet");
    p.mark_unseen("b");
    let due = p.next_deadline(now).expect("a pulsing dot wakes the panel");
    // At the next half of the pulse, not every animation frame: the halves are still, so 20 frames a second drew an
    // unchanged screen.
    let half = Duration::from_millis(motion::PULSE_PERIOD_MS / 2);
    assert!(due > now && due <= now + half, "{:?}", due - now);
    assert!(due - now > Duration::from_millis(motion::FRAME_MS), "{:?}", due - now);
    p.select_index(1);
    let settled = now + Duration::from_millis(300);
    assert!(p.tick(settled), "the slide ends");
    assert!(
        p.next_deadline(settled).is_none(),
        "visiting clears the dot and stops the pulse"
    );
}

#[test]
fn width_rule_with_a_fake_view() {
    let mut views = boxed(&["a", "b"]);
    tweak(&mut views[1], |f| f.wanted = Some(60));
    let mut p = SidePanel::new(views, true);
    assert_eq!(
        p.width(100, 65),
        31,
        "current view wants nothing: the user's width and the divider's extra column"
    );
    p.select_index(1);
    assert_eq!(p.width(100, 65), 60, "max(user 30, wanted 60)");
    assert_eq!(p.width(100, 50), 50, "capped at the maxWidthPct");
    p.set_width_pct(45);
    assert_eq!(p.width(100, 65), 60);
    p.select_index(0);
    assert_eq!(
        p.width(100, 65),
        46,
        "back to the user's width: 45 percent plus the divider's extra column"
    );
}

#[test]
fn render_draws_the_divider_and_the_current_body() {
    let mut p = SidePanel::new(boxed(&["a", "b", "c", "d", "e"]), true);
    p.select_index(1);
    let buf = rendered(&mut p);
    assert_eq!(buf[(DIVIDER, 5)].symbol(), "┃");
    assert_eq!(buf[(DIVIDER + 1, 5)].symbol(), " ", "the divider takes two columns");
    assert_eq!(
        buf[(DIVIDER + 2, 2)].symbol(),
        "b",
        "the body starts after the divider, under the header and its rule (rows 0 and 1)"
    );
    assert_eq!(
        p.hits.len(),
        5,
        "five 3-cell slots fit beside the left part of a 30-column panel"
    );
}

/// Renders a panel `width` columns wide (from column 0) and `height` rows tall; returns the rows as text.
fn screen_rows(width: u16, height: u16) -> Vec<String> {
    let mut p = SidePanel::new(boxed(&["a", "b", "c"]), true);
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    p.render(
        Rect::new(0, 0, width, height),
        &mut buf,
        &Theme::default(),
        Instant::now(),
    );
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn chrome_puts_the_header_rule_on_row_1_and_the_hint_on_the_last_row_at_60_and_36_columns() {
    for width in [60u16, 36] {
        let rows = screen_rows(width, 10);
        let rule = "─".repeat(usize::from(width - DIVIDER_COLS));
        assert!(rows[0].contains('a'), "header row at {width}");
        assert!(
            rows[1].ends_with(&rule) && rows[1].starts_with('┃'),
            "header rule is row 1 at {width}: {:?}",
            rows[1]
        );
        assert!(rows[2].contains('a'), "body starts under the rule at {width}");
        assert_eq!(rows[8], format!("┃ {rule}"), "foot rule above the hint at {width}");
        let hint: String = rows[9].chars().skip(usize::from(DIVIDER_COLS)).collect();
        assert!(
            hint.starts_with("alt+0 settings"),
            "hint is the last row at {width}: {hint:?}"
        );
        assert_eq!(
            hint.trim_end().ends_with('…'),
            width < 60,
            "the hint is cut with an ellipsis only where it does not fit ({width}): {hint:?}"
        );
        assert_eq!(
            hint.chars().count(),
            usize::from(width - DIVIDER_COLS),
            "the hint fills the column, never more at {width}"
        );
    }
}

#[test]
fn chrome_shows_the_whole_hint_when_the_column_is_wide_enough() {
    let rows = screen_rows(90, 10);
    let hint: String = rows[9]
        .chars()
        .skip(usize::from(DIVIDER_COLS))
        .collect::<String>()
        .trim_end()
        .to_owned();
    assert_eq!(hint, "alt+0 settings · alt+1-9 tabs · alt+\\ hide");
}

#[test]
fn a_short_column_drops_the_rules_and_the_hint_and_keeps_the_header_and_a_body_row() {
    for height in [2u16, 4] {
        let rows = screen_rows(36, height);
        assert!(rows[0].contains('a'), "header kept at height {height}");
        assert!(rows[1].contains('a'), "body row kept at height {height}");
        assert!(
            rows.iter().all(|r| !r.contains('─') && !r.contains("alt+")),
            "no chrome at height {height}"
        );
    }
}

/// Renders the panel (30 columns from [`DIVIDER`]) at clock time `now`.
fn render_at(p: &mut SidePanel, now: Instant) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, 60, 10));
    p.render(Rect::new(DIVIDER, 0, 30, 10), &mut buf, &Theme::default(), now);
    buf
}

/// The text of the first body row (row 2: under the header and its rule) at body column `x`.
fn body_cell(buf: &Buffer, x: u16) -> String {
    buf[(DIVIDER + DIVIDER_COLS + x, 2)].symbol().to_string()
}

#[test]
fn low_motion_is_still_everywhere_and_the_switch_is_instant() {
    let mut views = boxed(&["a", "b", "c"]);
    tweak(&mut views[1], |f| {
        f.badge = Badge::Dot;
        f.loading = true;
    });
    let mut p = SidePanel::new(views, true);
    p.mark_unseen("b");
    let epoch = p.epoch;
    let first = render_at(&mut p, epoch);
    for ms in [50, 333, 700, 1400, 5000] {
        let now = epoch + Duration::from_millis(ms);
        assert_eq!(render_at(&mut p, now), first, "no pulse, no shimmer at {ms} ms");
        assert!(!p.tick(now), "nothing moves at {ms} ms");
        assert!(p.next_deadline(now).is_none(), "no deadline at {ms} ms");
    }
    let t0 = epoch + Duration::from_millis(10);
    assert!(p.go_at(2, t0), "select c");
    assert!(p.slide.is_none(), "no slide with low motion");
    assert_eq!(
        body_cell(&render_at(&mut p, t0), 0),
        "c",
        "the new view is drawn at once"
    );
    assert!(!p.tick(t0), "the switch is done");
    assert!(p.next_deadline(t0).is_none());
}

#[test]
fn motion_moves_the_shimmer_and_the_dot_and_the_frames_stop_when_they_end() {
    let mut views = boxed(&["a", "b"]);
    tweak(&mut views[1], |f| {
        f.badge = Badge::Dot;
        f.loading = true;
    });
    let mut p = SidePanel::new(views, false);
    p.mark_unseen("b");
    let epoch = p.epoch;
    // Whether the header's status dot is drawn dim at `now`.
    let dot_is_dim = |p: &mut SidePanel, now| {
        let buf = render_at(p, now);
        let x = (DIVIDER..60)
            .find(|&x| buf[(x, 0)].symbol() == "•")
            .expect("the dot of the unseen tab");
        buf[(x, 0)].modifier.contains(Modifier::DIM)
    };
    let dim_half = epoch + Duration::from_millis(motion::PULSE_PERIOD_MS * 3 / 4);
    assert!(dot_is_dim(&mut p, dim_half), "the dot's dim half");
    assert!(!dot_is_dim(&mut p, epoch), "its bright half");
    let at_0 = render_at(&mut p, epoch);
    let at_500 = render_at(&mut p, epoch + Duration::from_millis(500));
    assert_ne!(at_0, at_500, "the shimmer and the pulse moved");
    assert!(
        p.tick(epoch + Duration::from_millis(motion::FRAME_MS)),
        "a frame is due"
    );
    let now = epoch + Duration::from_millis(100);
    let due = p.next_deadline(now).expect("a shimmer and a dot keep frames coming");
    assert!(due > now && due <= now + Duration::from_millis(motion::FRAME_MS));
    // The shimmer ends with the load and the pulse with the visit: no more frames.
    tweak(&mut p.views[1], |f| f.loading = false);
    assert!(p.go_at(1, epoch), "visit b: the dot clears and the slide starts");
    let end = epoch + Duration::from_millis(400);
    assert!(p.tick(end), "the slide's last frame");
    assert!(p.next_deadline(end).is_none(), "nothing moves: no deadline");
    assert!(!p.tick(end + Duration::from_millis(500)), "nothing moves: no frame");
}

#[test]
fn a_switch_slides_the_body_and_stops_after_200_ms() {
    let mut p = SidePanel::new(boxed(&["a", "b", "c"]), false);
    let t0 = p.epoch + Duration::from_millis(1000);
    assert!(p.go_at(1, t0), "select b: a later tab, so it comes from the right");
    // The new view starts 30 % of the body width (29 columns: 8) to the right; the old one is at 0.
    let start = render_at(&mut p, t0);
    assert_eq!(body_cell(&start, 0), "a", "the old view is still at the left edge");
    assert_eq!(body_cell(&start, 8), "b", "the new view starts 8 columns right");
    let mid = render_at(&mut p, t0 + Duration::from_millis(100));
    assert_eq!(body_cell(&mid, 0), " ", "both views are moving: the old one has left");
    let rest = render_at(&mut p, t0 + Duration::from_millis(200));
    assert_eq!(body_cell(&rest, 0), "b", "at rest the new view fills the body");
    assert!(p.tick(t0 + Duration::from_millis(50)), "a frame of the slide");
    assert!(p.next_deadline(t0 + Duration::from_millis(50)).is_some());
    assert!(p.tick(t0 + Duration::from_millis(200)), "the last frame");
    assert!(p.slide.is_none());
    assert!(p.next_deadline(t0 + Duration::from_millis(200)).is_none());
}

#[test]
fn an_elapsed_slide_gives_no_deadline_even_before_the_tick() {
    let mut p = SidePanel::new(boxed(&["a", "b"]), false);
    let t0 = p.epoch + Duration::from_millis(1000);
    p.go_at(1, t0);
    assert!(
        p.next_deadline(t0 + Duration::from_millis(250)).is_none(),
        "past the end the slide asks for nothing, even though no tick has ended it"
    );
}

/// The rail's area on the 60-column test screen (3 columns at the right edge, unicode icons).
const RAIL: Rect = Rect::new(57, 0, 3, 10);

/// Renders the rail of `p` (at [`RAIL`]); the icon mode is the panel's.
fn rail_rendered(p: &mut SidePanel) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, 60, 10));
    p.render(RAIL, &mut buf, &Theme::default(), Instant::now());
    buf
}

fn click(col: u16, row: u16) -> MouseEvent {
    mouse(MouseEventKind::Down(MouseButton::Left), col, row)
}

/// A collapsed low-motion five-view panel, rendered once.
fn collapsed_five_and_settings() -> SidePanel {
    let mut p = SidePanel::new(boxed(&["a", "b", "c", "d", "settings"]), true);
    p.set_collapsed(true);
    rail_rendered(&mut p);
    p
}

fn collapsed_five() -> SidePanel {
    let mut p = SidePanel::new(boxed(&["a", "b", "c", "d", "e"]), true);
    p.set_collapsed(true);
    rail_rendered(&mut p);
    p
}

#[test]
fn toggle_collapse_and_expand_state_rules() {
    let mut p = five();
    assert!(!p.collapsed() && !p.shows_rail());
    p.set_focused(true);
    assert!(p.toggle_collapsed(), "toggle returns the new state: collapsed");
    assert!(p.collapsed() && p.shows_rail());
    assert!(!p.focused(), "collapsing takes the focus away");
    assert!(!p.toggle_collapsed(), "toggle again expands");
    assert!(!p.shows_rail());
    p.set_narrow(true);
    assert!(
        p.takes_over() && !p.shows_rail() && !p.collapsed(),
        "narrow takes the body over once expanded is asked for"
    );
    p.set_narrow(false);
    assert!(!p.shows_rail());
    p.set_collapsed(true);
    p.set_narrow(true);
    p.set_narrow(false);
    assert!(p.shows_rail(), "collapsed stays on the rail when the screen widens");
}

#[test]
fn a_narrow_screen_takes_the_body_over_once_the_column_is_expanded() {
    let mut p = five();
    p.set_narrow(true);
    assert!(p.shows_rail() && !p.takes_over(), "nothing asked for: the rail");
    assert!(!p.toggle_collapsed(), "the key expands the column");
    assert!(
        p.takes_over() && !p.shows_rail(),
        "on a narrow screen that is the takeover"
    );
    assert!(p.focused(), "the takeover has the keys");
    p.set_narrow(false);
    assert!(!p.takes_over() && !p.shows_rail(), "wide again: the normal column");
    p.set_narrow(true);
    assert!(p.takes_over(), "narrow again: the takeover again");
    assert!(p.handle_key(plain(KeyCode::Esc)), "Esc is the panel's");
    assert!(
        p.takes_over() && !p.collapsed() && !p.focused(),
        "Esc gives the keys back and keeps the takeover on screen"
    );
}

/// The foot row of a takeover drawn over 48 columns.
fn takeover_foot(p: &mut SidePanel) -> String {
    let area = Rect::new(0, 0, 48, 10);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), Instant::now());
    (0..48).map(|x| buf[(x, 9)].symbol()).collect()
}

#[test]
fn a_takeover_without_the_keys_shows_esc_back_to_chat() {
    let mut p = five();
    p.set_narrow(true);
    p.toggle_collapsed();
    p.set_focused(false);
    let foot = takeover_foot(&mut p);
    assert!(foot.starts_with("esc back to chat"), "{foot:?}");
}

#[test]
fn a_takeover_while_the_view_takes_esc_shows_the_views_own_hint() {
    let mut p = five();
    tweak(&mut p.views[0], |f| f.esc = EscMode::Inner);
    p.set_narrow(true);
    p.toggle_collapsed();
    let foot = takeover_foot(&mut p);
    assert!(foot.starts_with("esc closes it, esc again back to prompt"), "{foot:?}");
}

#[test]
fn a_tab_with_key_rows_names_the_way_back_before_them() {
    let mut p = five();
    tweak(&mut p.views[0], |f| f.help = FAKE_KEYS);
    let _ = rendered(&mut p);
    p.set_focused(true);
    let buf = rendered(&mut p);
    let foot = panel_row(&buf, 9);
    assert!(
        foot.contains("esc back to prompt · …"),
        "the way back comes first, and no key is cut mid-word: {foot:?}"
    );
}

#[test]
fn a_tab_that_keeps_every_key_names_no_way_back_to_the_prompt() {
    let mut p = five();
    tweak(&mut p.views[0], |f| {
        f.help = FAKE_KEYS;
        f.esc = EscMode::Modal;
    });
    let _ = rendered(&mut p);
    p.set_focused(true);
    let buf = rendered(&mut p);
    let foot: String = (DIVIDER..DIVIDER + 30).map(|x| buf[(x, 9)].symbol()).collect();
    assert!(!foot.contains("esc back to prompt"), "Esc is the view's here: {foot:?}");
    assert!(foot.contains("j k"), "{foot:?}");
}

#[test]
fn a_takeover_has_the_whole_width_and_no_divider() {
    let mut p = five();
    p.set_narrow(true);
    p.toggle_collapsed();
    let area = Rect::new(0, 0, 48, 10);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), Instant::now());
    assert_eq!(
        p.layout.map(|l| l.header.x),
        Some(0),
        "the header starts at the screen's edge"
    );
    assert_ne!(buf[(0, 3)].symbol(), "┃", "no divider on the left");
    let outcome = p.handle_mouse(click(0, 3));
    assert!(
        !matches!(outcome, MouseOutcome::Resize(_)),
        "no divider drag on a takeover: {outcome:?}"
    );
}

#[test]
fn narrow_keeps_the_focus_of_an_asked_column_as_a_takeover() {
    let mut p = five();
    p.set_focused(true);
    p.set_narrow(true);
    assert!(
        p.takes_over() && p.focused(),
        "an asked-for column takes the body over, keys and all"
    );
}

#[test]
fn width_is_the_rail_width_while_collapsed_or_narrow() {
    let mut p = five();
    assert_eq!(p.width(100, 65), 31);
    p.set_collapsed(true);
    assert_eq!(p.rail_width(), 3);
    assert_eq!(p.width(100, 65), 3);
    p.set_collapsed(false);
    p.set_narrow(true);
    assert_eq!(p.width(100, 65), 3);
    p.set_narrow(false);
    assert_eq!(p.width(100, 65), 31);
    p.set_icon_mode(IconMode::Ascii);
    p.set_collapsed(true);
    assert_eq!(p.rail_width(), 4);
    assert_eq!(p.width(100, 65), 4);
}

#[test]
fn expanding_clears_the_current_views_unseen_mark() {
    let mut p = five();
    p.set_collapsed(true);
    p.mark_unseen("a");
    assert!(p.is_unseen("a"), "the current view is marked while the rail shows");
    p.set_collapsed(false);
    assert!(!p.is_unseen("a"));
}

#[test]
fn select_and_mark_unseen_while_collapsed_keep_it_collapsed_and_the_rail_shows_the_dot() {
    let mut p = SidePanel::new(boxed(&["a", "b", "c"]), true);
    if let Some(v) = p.views.get_mut(0) {
        tweak(v, |f| f.badge = Badge::Dot);
    }
    if let Some(v) = p.views.get_mut(1) {
        tweak(v, |f| f.badge = Badge::Dot);
    }
    p.set_collapsed(true);
    assert!(p.select("b"));
    assert!(p.collapsed(), "select never expands");
    p.mark_unseen("b");
    p.mark_unseen("a");
    let buf = rail_rendered(&mut p);
    assert_eq!(buf[(59, 1)].symbol(), "•", "a, not current, shows the dot");
    assert_eq!(
        buf[(59, 2)].symbol(),
        "•",
        "the current view shows it too: it is not visible"
    );
    assert!(p.select_index(0) && p.collapsed());
}

#[test]
fn rail_renders_the_icons_and_the_expand_button() {
    let mut p = collapsed_five();
    let buf = rail_rendered(&mut p);
    assert_eq!(buf[(57, 4)].symbol(), "┃");
    // The expand button is the rail's first row; the icons stack under it.
    assert_eq!(buf[(58, 0)].symbol(), "«");
    assert_eq!(buf[(58, 1)].symbol(), "A");
    assert_eq!(p.hits.len(), 5);
}

#[test]
fn click_on_the_header_button_collapses() {
    let mut p = five();
    p.set_focused(true);
    rendered(&mut p);
    // The button is the last three columns of the header row: columns 57..60.
    assert_eq!(p.handle_mouse(click(58, 0)), MouseOutcome::Consumed);
    assert!(p.collapsed() && !p.focused());
}

#[test]
fn click_on_a_rail_icon_expands_on_that_tab() {
    let mut p = collapsed_five();
    // Row 1 is the first icon: row 0 is the expand button.
    assert_eq!(p.handle_mouse(click(58, 3)), MouseOutcome::Consumed);
    assert!(!p.collapsed());
    assert_eq!(p.current_id(), Some("c"));
}

#[test]
fn click_on_the_expand_button_expands_on_the_current_tab() {
    let mut p = collapsed_five();
    p.select("d");
    rail_rendered(&mut p);
    assert_eq!(p.handle_mouse(click(58, 0)), MouseOutcome::Consumed);
    assert!(!p.collapsed());
    assert_eq!(p.current_id(), Some("d"));
}

#[test]
fn wheel_and_divider_press_on_the_rail_do_nothing() {
    let mut p = collapsed_five();
    for kind in [MouseEventKind::ScrollUp, MouseEventKind::ScrollDown] {
        for row in [1, 5] {
            assert_eq!(p.handle_mouse(mouse(kind, 58, row)), MouseOutcome::Consumed);
            assert_eq!(p.current_id(), Some("a"), "no tab step: {kind:?} on row {row}");
        }
    }
    assert_eq!(p.handle_mouse(click(57, 3)), MouseOutcome::Consumed, "no resize drag");
    assert!(p.collapsed() && !p.dragging);
    assert_eq!(p.handle_mouse(click(10, 3)), MouseOutcome::Ignored, "outside the rail");
}

#[test]
fn alt_digits_expand_then_select_on_a_collapsed_panel() {
    let mut p = collapsed_five();
    assert!(p.handle_key(alt(KeyCode::Char('3'))));
    assert!(!p.collapsed());
    assert_eq!(p.current_id(), Some("c"));
    let mut p = collapsed_five();
    assert!(!p.handle_key(alt(KeyCode::Char('9'))), "no ninth view: not used");
    assert!(p.collapsed(), "and it does not expand");
}

#[test]
fn alt_zero_expands_then_focuses() {
    let mut p = collapsed_five_and_settings();
    assert!(p.handle_key(alt(KeyCode::Char('0'))));
    assert!(!p.collapsed() && p.focused());
    let mut p = collapsed_five_and_settings();
    p.set_narrow(true);
    assert!(p.handle_key(alt(KeyCode::Char('0'))));
    assert!(
        !p.collapsed() && p.focused() && p.takes_over(),
        "narrow: the key opens the takeover, which has the keys"
    );
}

#[test]
fn alt_arrows_leave_a_collapsed_panel_collapsed() {
    let mut p = collapsed_five();
    assert!(!p.handle_key(alt(KeyCode::Right)));
    assert!(p.collapsed(), "an editor key must not open the panel");
}

#[test]
fn alt_minus_and_equals_change_the_width_and_stay_collapsed_and_other_keys_are_not_used() {
    let mut p = collapsed_five();
    assert!(p.handle_key(alt(KeyCode::Char('='))));
    assert_eq!(p.width_pct(), DEFAULT_WIDTH_PCT + 4);
    assert!(p.handle_key(alt(KeyCode::Char('-'))));
    assert_eq!(p.width_pct(), DEFAULT_WIDTH_PCT);
    assert!(p.collapsed());
    assert!(!p.handle_key(plain(KeyCode::Char('x'))));
    assert!(!p.handle_key(alt(KeyCode::Char('\\'))), "the toggle key is the app's");
    assert!(p.collapsed());
}

#[test]
fn the_rail_has_no_deadline_with_low_motion_and_pulses_a_dot_otherwise() {
    let mut p = SidePanel::new(boxed(&["a", "b"]), false);
    if let Some(v) = p.views.get_mut(0) {
        tweak(v, |f| f.badge = Badge::Dot);
    }
    p.set_collapsed(true);
    p.mark_unseen("a");
    let now = Instant::now();
    assert!(p.animating(now), "a dot on the rail pulses");
    assert!(p.next_deadline(now).is_some());
    p.set_low_motion(true);
    assert!(p.next_deadline(now).is_none());
}

#[test]
fn a_stale_layout_is_ignored_after_the_shape_changes() {
    let mut p = five();
    rendered(&mut p);
    p.set_collapsed(true);
    assert_eq!(
        p.handle_mouse(click(58, 0)),
        MouseOutcome::Ignored,
        "no render of the rail yet"
    );
}

/// A view with a box open: it says it is modal, records the keys and pastes it gets, leaves one request for the app
/// and offers an overlay. `uses` is what [`SideView::on_key`] answers, so the fall-through can be pinned too.
struct Modal {
    id: &'static str,
    box_open: bool,
    uses: bool,
    keys: Vec<KeyCode>,
    pastes: Vec<String>,
    request: Option<ViewRequest>,
    overlay: BoxOf,
}

impl Modal {
    /// A view whose box is open and which takes every key.
    fn open(id: &'static str) -> Self {
        Self {
            id,
            box_open: true,
            uses: true,
            keys: Vec::new(),
            pastes: Vec::new(),
            request: Some(ViewRequest::CopyText(id.to_owned())),
            overlay: BoxOf,
        }
    }

    fn boxed(self) -> Box<dyn SideView> {
        Box::new(self)
    }
}

/// The box of a [`Modal`]: it writes one `*` at the top left of the screen, so a draw is visible in the buffer.
struct BoxOf;

impl ViewOverlay for BoxOf {
    fn render(&mut self, area: Rect, buf: &mut Buffer, _cx: &RenderCtx<'_>) {
        buf.set_stringn(area.x, area.y, "*", 1, ratatui::style::Style::default());
    }
}

impl SideView for Modal {
    fn id(&self) -> &'static str {
        self.id
    }
    fn title(&self) -> &str {
        self.id
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Notes
    }
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCtx<'_>) {}
    fn on_key(&mut self, key: KeyEvent) -> bool {
        self.keys.push(key.code);
        self.uses
    }
    fn take_request(&mut self) -> Option<ViewRequest> {
        self.request.take()
    }
    fn on_paste(&mut self, text: &str) -> bool {
        self.pastes.push(text.to_owned());
        true
    }
    fn modal(&self) -> bool {
        self.box_open
    }
    fn overlay(&mut self) -> Option<&mut dyn ViewOverlay> {
        self.box_open.then_some(&mut self.overlay as &mut dyn ViewOverlay)
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// A one-view panel holding `view`, not focused.
fn with(view: Box<dyn SideView>) -> SidePanel {
    SidePanel::new(vec![view], false)
}

/// The keys the [`Fake`] at `i` got.
fn fake_keys(p: &SidePanel, i: usize) -> Vec<KeyCode> {
    p.views[i]
        .as_any()
        .downcast_ref::<Fake>()
        .expect("a Fake view")
        .keys
        .clone()
}

#[test]
fn a_modal_view_takes_esc_and_alt_zero_and_the_panel_keeps_the_focus() {
    let mut p = with(Modal::open("git").boxed());
    p.set_focused(true);
    assert!(p.modal());
    assert!(p.handle_key(plain(KeyCode::Esc)), "the view used Esc");
    assert!(p.focused(), "the panel does not unfocus while the box is open");
    assert!(p.handle_key(alt(KeyCode::Char('0'))), "the view used alt+0");
    assert!(p.focused(), "alt+0 goes to the view too");
    let modal = p.view::<Modal>().expect("the modal view");
    assert_eq!(modal.keys, [KeyCode::Esc, KeyCode::Char('0')]);
}

#[test]
fn a_view_that_is_not_modal_does_not_get_esc() {
    let mut p = five();
    p.set_focused(true);
    assert!(!p.modal());
    assert!(p.handle_key(plain(KeyCode::Esc)));
    assert!(!p.focused(), "Esc unfocuses the panel as before");
    assert!(fake_keys(&p, 0).is_empty(), "the view never saw the key");
}

#[test]
fn a_modal_view_that_does_not_use_a_key_lets_the_panel_have_it() {
    let mut p = with(
        Modal {
            uses: false,
            ..Modal::open("git")
        }
        .boxed(),
    );
    p.set_focused(true);
    assert!(p.handle_key(plain(KeyCode::Esc)), "the panel used it");
    assert!(!p.focused(), "the view let Esc go: the panel unfocuses");
    assert_eq!(
        p.view::<Modal>().expect("the modal view").keys,
        [KeyCode::Esc],
        "the view saw it first"
    );
}

#[test]
fn take_request_returns_the_current_views_request_once() {
    let mut p = SidePanel::new(vec![Modal::open("a").boxed(), Modal::open("b").boxed()], false);
    assert_eq!(p.take_request(), Some(ViewRequest::CopyText("a".to_owned())));
    assert_eq!(p.take_request(), None, "taken once");
    assert!(p.select("b"));
    assert_eq!(p.take_request(), Some(ViewRequest::CopyText("b".to_owned())));
    let mut plain = five();
    assert_eq!(plain.take_request(), None, "a view that asks nothing");
}

#[test]
fn paste_reaches_the_current_view_only() {
    let mut p = SidePanel::new(vec![Modal::open("a").boxed(), Modal::open("b").boxed()], false);
    assert!(p.paste("hello"));
    assert!(p.select("b"));
    assert!(p.paste("world"));
    let a = &p.views[0].as_any().downcast_ref::<Modal>().expect("a Modal").pastes;
    let b = &p.views[1].as_any().downcast_ref::<Modal>().expect("a Modal").pastes;
    assert_eq!(a, &["hello".to_owned()]);
    assert_eq!(b, &["world".to_owned()]);
    let mut quiet = five();
    assert!(!quiet.paste("x"), "a view that does not take pastes says so");
}

#[test]
fn overlay_is_the_current_views_and_none_on_the_rail() {
    let mut p = with(Modal::open("git").boxed());
    let theme = Theme::default();
    let cx = RenderCtx {
        theme: &theme,
        low_motion: true,
        now: Instant::now(),
        icons: IconMode::Unicode,
    };
    let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
    p.overlay().expect("a box").render(buf.area, &mut buf, &cx);
    assert_eq!(buf[(0, 0)].symbol(), "*");
    p.set_collapsed(true);
    assert!(p.overlay().is_none(), "the rail shows no view, so no box");
    let mut plain = five();
    assert!(plain.overlay().is_none(), "a view without a box");
}

#[test]
fn modal_is_false_while_the_panel_is_not_focused() {
    let mut p = with(Modal::open("git").boxed());
    assert!(p.view::<Modal>().expect("the modal view").modal(), "the box is open");
    assert!(!p.modal(), "but the panel does not have the keys");
    assert!(!p.handle_key(plain(KeyCode::Char('x'))), "no alt: not a panel key");
    assert!(
        p.view::<Modal>().expect("the modal view").keys.is_empty(),
        "the view got nothing while the panel was unfocused"
    );
    p.set_focused(true);
    assert!(p.modal());
    p.set_narrow(true);
    assert!(p.modal(), "a takeover keeps the focus, so the open box keeps the keys");
}

#[test]
fn the_foot_hint_follows_the_focus() {
    let mut p = five();
    let foot = |p: &mut SidePanel| -> String {
        let buf = rendered(p);
        (DIVIDER..DIVIDER + 30).map(|x| buf[(x, 9)].symbol()).collect()
    };
    let unfocused = foot(&mut p);
    assert!(unfocused.contains("alt+0 settings"), "{unfocused:?}");
    assert!(!unfocused.contains("esc back"), "{unfocused:?}");
    p.set_focused(true);
    let focused = foot(&mut p);
    assert!(focused.contains("esc back to prompt"), "{focused:?}");
    assert!(
        focused.trim_end().ends_with("…"),
        "the hint is cut with an ellipsis in a 29-column column: {focused:?}"
    );
}

/// The keys a fake view lists for its focused pane.
const FAKE_KEYS: &[KeyHelp] = &[
    KeyHelp {
        key: "j k",
        action: "move",
    },
    KeyHelp {
        key: "esc",
        action: "back",
    },
];

/// Row `y` of the 60x10 test screen over the panel's columns.
fn panel_row(buf: &Buffer, y: u16) -> String {
    (DIVIDER..DIVIDER + 30).map(|x| buf[(x, y)].symbol()).collect()
}

#[test]
fn question_mark_opens_the_tabs_key_list_and_esc_closes_it_before_leaving() {
    let mut p = five();
    tweak(&mut p.views[0], |f| {
        f.eats_keys = false;
        f.help = FAKE_KEYS;
    });
    let _ = rendered(&mut p);
    p.set_focused(true);
    assert!(p.handle_key(plain(KeyCode::Char('?'))), "the panel opens its list");
    let buf = rendered(&mut p);
    assert!(panel_row(&buf, 2).contains("a keys"), "{:?}", panel_row(&buf, 2));
    assert!(panel_row(&buf, 4).contains("j k") && panel_row(&buf, 4).contains("move"));
    assert!(
        p.handle_key(plain(KeyCode::Char('j'))),
        "the open list keeps the other keys"
    );
    assert_eq!(
        fake_keys(&p, 0),
        vec![KeyCode::Char('?')],
        "the view was offered `?` (and declined it), and nothing while the list is open"
    );
    assert!(p.handle_key(plain(KeyCode::Esc)));
    assert!(p.focused(), "Esc closed the list and kept the focus");
    assert!(!p.help_open());
}

#[test]
fn a_question_mark_the_view_uses_is_the_views() {
    let mut p = five();
    p.set_focused(true);
    assert!(p.handle_key(plain(KeyCode::Char('?'))));
    assert_eq!(fake_keys(&p, 0), vec![KeyCode::Char('?')]);
    assert!(!p.help_open(), "a view that eats `?` gets it and no list opens");
}

#[test]
fn the_foot_hint_names_the_focused_panes_keys_when_the_view_lists_them() {
    let mut p = five();
    tweak(&mut p.views[0], |f| f.help = FAKE_KEYS);
    let _ = rendered(&mut p);
    p.set_focused(true);
    let buf = rendered(&mut p);
    assert!(
        panel_row(&buf, 9).contains("esc back to prompt · …"),
        "{:?}",
        panel_row(&buf, 9)
    );
    let unfocused = {
        p.set_focused(false);
        panel_row(&rendered(&mut p), 9)
    };
    assert!(unfocused.contains("alt+0 settings"), "{unfocused:?}");
}

#[test]
fn focus_colours_the_header_rule_and_the_divider_by_the_keys() {
    let theme = Theme::default();
    let mut p = five();
    let buf = rendered(&mut p);
    assert_eq!(
        buf[(DIVIDER + 2, 1)].fg,
        theme.color(Token::BorderMuted),
        "the prompt has the keys"
    );
    assert_eq!(buf[(DIVIDER, 4)].fg, theme.color(Token::BorderMuted), "the divider too");
    p.set_focused(true);
    let buf = rendered(&mut p);
    assert_eq!(
        buf[(DIVIDER + 2, 1)].fg,
        theme.color(Token::BorderAccent),
        "the column has the keys"
    );
    assert_eq!(
        buf[(DIVIDER, 4)].fg,
        theme.color(Token::BorderAccent),
        "the divider too"
    );
}

#[test]
fn click_on_the_overflow_count_selects_the_nearest_hidden_tab() {
    let mut p = SidePanel::new(boxed(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]), false);
    let _ = rendered(&mut p);
    let (index, count) = *p.hits.last().expect("the count is drawn");
    assert_eq!(index, 4, "the first view the strip hides");
    let out = p.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), count.x + 1, count.y));
    assert_eq!(out, MouseOutcome::Consumed);
    assert_eq!(p.current_id(), Some("e"));
    let _ = rendered(&mut p);
    assert!(
        p.hits.iter().any(|&(i, _)| i == 4),
        "the chosen tab is on the strip now"
    );
}

#[test]
fn a_key_to_a_hidden_tab_puts_it_on_the_strip() {
    let mut p = SidePanel::new(boxed(&["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"]), false);
    let _ = rendered(&mut p);
    assert!(p.handle_key(alt(KeyCode::Char('9'))));
    let _ = rendered(&mut p);
    assert!(
        p.hits.iter().any(|&(i, _)| i == 8),
        "alt+9's tab is drawn: {:?}",
        p.hits
    );
}

/// A view whose body is a picture under the text (see [`SideView::is_picture`]).
#[derive(Default)]
struct Picture {
    shown: bool,
}

impl SideView for Picture {
    fn id(&self) -> &'static str {
        "picture"
    }
    fn title(&self) -> &'static str {
        "Picture"
    }
    fn icon(&self) -> ViewIcon {
        ViewIcon::Browser
    }
    fn is_picture(&self) -> bool {
        true
    }
    fn render(&mut self, _area: Rect, _buf: &mut Buffer, _cx: &RenderCtx<'_>) {
        self.shown = true;
    }
    fn hide_images(&mut self) {
        self.shown = false;
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[test]
fn no_other_text_is_written_over_a_picture() {
    let mut panel = SidePanel::new(vec![Box::new(Fake::new("text")), Box::new(Picture::default())], false);
    let area = Rect::new(0, 0, 60, 20);
    let draw = |panel: &mut SidePanel| {
        let mut buf = Buffer::empty(area);
        panel.render(area, &mut buf, &Theme::default(), Instant::now());
        panel.view::<Picture>().unwrap().shown
    };
    assert!(panel.select("picture"));
    assert!(panel.slide.is_none(), "no text slides out over it");
    assert!(draw(&mut panel));
    panel.set_focused(true);
    panel.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(!draw(&mut panel), "the key list has the body for itself");
    panel.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(draw(&mut panel), "and the picture comes back");
    assert!(panel.select("text"));
    assert!(panel.slide.is_none(), "no text slides in over it");
}

/// A column the user made wider than the cap stays that wide on a tab that asks for a width.
#[test]
fn a_wanted_width_never_narrows_the_users() {
    let mut views = boxed(&["a", "b"]);
    tweak(&mut views[1], |f| f.wanted = Some(40));
    let mut p = SidePanel::new(views, true);
    p.set_width_pct(65);
    p.select_index(1);
    assert_eq!(p.width(100, 60), 66);
    p.set_width_pct(30);
    assert_eq!(p.width(100, 35), 35, "what the view asks is capped");
    assert_eq!(p.width(100, 20), 31, "and the cap does not take the user's columns");
}
