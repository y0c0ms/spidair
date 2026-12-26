//! The Browser view of the side panel: a [`SideView`] over one [`BrowserView`] (the live page of the browser stream).
//!
//! The header shows `Browser` with the page's host as meta. While a navigation is in flight on the stream and no frame has
//! arrived, the body is a skeleton: four dim bars, with a brighter run sweeping across them (see
//! [`motion::shimmer_column`]); with low motion the bars stay still. Otherwise the body is the page or, with no page
//! requested, the view's idle hint (`BrowserView::render_body`). The app owns the
//! feed: it applies the stream's events through [`BrowserSide::view_mut`] and takes the kitty writes from there too.
//! The stop key (Ctrl+X) stays in the app, so the view takes no keys and no mouse events but the one that opens the
//! URL row.
//!
//! **The URL row.** `p` on the tab turns the header's URL row into an input, as the Files tab's `p` does for its path
//! row: the row then takes every printable key, `backspace`, the arrows and Ctrl+U until `enter` opens the URL or `esc`
//! drops the edit ([`BrowserView::focus_url`] already had the row and its keys; nothing could reach it from the tab).
//! Only that first key is this view's: the keys typed in the row are the app's, which sends what they produce on the
//! feed (`App::browser_key`), because a view never touches the host. F6, Ctrl+L and a click on the field do the same.

use std::any::Any;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{Badge, RenderCtx, SideView, ViewIcon};
use crate::panel::browser::{BrowserView, Focus, Look};
use crate::panel::motion;
use crate::panel::wheel::Wheel;
use crate::prompt_frame::icons::IconMode;
use crate::theme::{Theme, Token};

/// Each skeleton bar's width in percent of the body, top to bottom.
const BAR_PCT: [u32; 4] = [100, 78, 90, 56];
/// Rows between two skeleton bars (a bar takes one row).
const BAR_PITCH: u16 = 2;
/// Columns either side of the shimmer column that draw brighter.
const SHINE: u16 = 2;
/// The glyph of a skeleton bar.
const BAR: char = '█';
/// The key that turns the URL row into an input (the Files tab's `p` does the same for its path row).
const URL_KEY: char = 'p';

/// The Browser side view: the live page of one browser tab. See the [module docs](self).
pub struct BrowserSide {
    view: BrowserView,
    /// The glyph set of the view's buttons (kept here: the app replaces the view when settings change).
    icons: IconMode,
    /// The clock's zero: the shimmer's time counts from here.
    epoch: Instant,
}

impl BrowserSide {
    /// The side view of `view`.
    #[must_use]
    pub fn new(view: BrowserView) -> Self {
        Self {
            view,
            icons: IconMode::Unicode,
            epoch: Instant::now(),
        }
    }

    /// Sets the glyph set of the view's toolbar (the app's icon mode).
    pub fn set_icon_mode(&mut self, mode: IconMode) {
        self.icons = mode;
    }

    /// The browser view, to read its state.
    #[must_use]
    pub fn view(&self) -> &BrowserView {
        &self.view
    }

    /// The browser view, mutably: the app applies feed events and takes kitty writes through it.
    pub fn view_mut(&mut self) -> &mut BrowserView {
        &mut self.view
    }

    /// The skeleton shows while a navigation is in flight on the stream and no frame has come: an idle stream (no page
    /// requested) shows the view's hint instead, an open with no stream yet shows its notice, and a refused open ends the
    /// wait (no frame is coming; the foot says why).
    fn waiting(&self) -> bool {
        self.view.is_loading() && self.view.last_frame_at().is_none() && self.view.refusal().is_none()
    }

    /// Draws the skeleton into `area`: [`BAR_PCT`] bars, dim, with the columns near the shimmer column in accent.
    fn skeleton(&self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let elapsed = u64::try_from(cx.now.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX);
        let shine = motion::shimmer_column(elapsed, area.width, cx.low_motion);
        for (i, pct) in BAR_PCT.iter().enumerate() {
            let Ok(i) = u16::try_from(i) else { break };
            let y = area.y.saturating_add(i.saturating_mul(BAR_PITCH));
            if y >= area.bottom() {
                break;
            }
            let width = u32::from(area.width) * pct / 100;
            let width = u16::try_from(width.max(1)).unwrap_or(area.width).min(area.width);
            for dx in 0..width {
                put_bar(
                    buf,
                    area.x + dx,
                    y,
                    shine.is_some_and(|c| c.abs_diff(dx) <= SHINE),
                    cx.theme,
                );
            }
        }
    }
}

/// Draws one skeleton cell at (`x`, `y`): accent when `lit` (inside the shimmer), dim otherwise.
fn put_bar(buf: &mut Buffer, x: u16, y: u16, lit: bool, theme: &Theme) {
    let token = if lit { Token::Accent } else { Token::Dim };
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_char(BAR).set_style(theme.fg(token));
    }
}

impl SideView for BrowserSide {
    fn id(&self) -> &'static str {
        "browser"
    }

    /// The URL line is the browser's own inner focus: `Esc` leaves the field first, and the next one gives the panel's
    /// keys back to the prompt.
    fn takes_esc(&self) -> bool {
        matches!(self.view.focus(), Focus::Url(_))
    }

    /// The page and the URL line are text fields: a `/` typed while the view has the keys is theirs.
    fn takes_text(&self) -> bool {
        !matches!(self.view.focus(), Focus::Prompt)
    }

    fn title(&self) -> &'static str {
        "Browser"
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Browser
    }

    /// The page's host. The header carries no driving or takeover text: the agent's state is the tab's badge.
    fn meta(&self) -> String {
        self.view.tab_meta()
    }

    /// The skeleton shows, or the toolbar's reload button spins (a navigation or an open is in flight).
    fn loading(&self) -> bool {
        self.waiting() || self.view.is_spinning()
    }

    /// The strip's mark is the navigation or open in flight only. A stream that waits for its first frame is the body's
    /// skeleton: it must not leave a white underline under the Browser icon (the other tabs have none while idle).
    fn icon_loading(&self) -> bool {
        self.view.is_spinning()
    }

    /// A dot while the tab is not current and the stream started, or the agent drives or took over (the app marks the
    /// tab, see `App::poll_browser`). The panel shows the dot only while the tab is marked and not current.
    fn badge(&self) -> Badge {
        Badge::Dot
    }

    /// `None`: [`BrowserView`] does not expose the frame's size (only the decoded image), so the view takes the
    /// user's width.
    fn wanted_width(&self, _total: u16) -> Option<u16> {
        None
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        // The view draws its own header (the URL line, the buttons, the marker) in every state; while no frame has come
        // the page is the skeleton below that header.
        let look = Look {
            theme: cx.theme,
            icons: self.icons,
            now: cx.now,
            low_motion: cx.low_motion,
        };
        self.view.render_with(area, buf, look);
        if self.waiting() {
            let body = Rect {
                y: area.y.saturating_add(1),
                height: area.height.saturating_sub(1),
                ..area
            };
            self.skeleton(body, buf, cx);
        }
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        // The page and the URL line have keys of their own that the app sends on the feed: only a tab with no inner
        // focus takes a key here, so Ctrl+X, the page's keys and the row's own keys all stay where they belong.
        if self.view.has_focus() {
            return false;
        }
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        if !plain || key.code != KeyCode::Char(URL_KEY) {
            return false;
        }
        // The row is an input from here: the keys that follow are the app's (see the module docs).
        self.view.focus_url();
        true
    }

    fn on_mouse(&mut self, _ev: MouseEvent, _area: Rect, _wheel: Wheel) -> bool {
        false
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyModifiers};
    use image::{ImageFormat, Rgb, RgbImage};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    use super::*;
    use crate::panel::browser::{Frame, ViewEvent};
    use crate::panel::image::{Caps, ImageMode};
    use crate::panel::side::{Badge, SidePanel, WIDTH_MAX_PCT};
    use crate::theme::Theme;

    const TRUECOLOR: Caps = Caps {
        kitty: false,
        sixel: false,
        color: true,
        truecolor: true,
    };
    /// Screen height of the tests.
    const ROWS: u16 = 12;
    /// Panel width of the tests at 36 columns: the default 30 % leaves 10 columns, too few for the title.
    const WIDE_PCT: u16 = 50;
    /// The skeleton's bar glyph as a string, for comparisons.
    const BAR_STR: &str = "█";

    fn view() -> BrowserView {
        BrowserView::with_caps(ImageMode::On, TRUECOLOR)
    }

    /// A stream that is shown (driving) with no frame yet: the skeleton.
    fn loading_view() -> BrowserView {
        let mut v = view();
        v.apply(ViewEvent::Hello {
            protocol: 2,
            driving: true,
            tab_id: Some(7),
            reason: None,
        });
        v
    }

    fn jpeg(colour: [u8; 3]) -> Vec<u8> {
        let img = RgbImage::from_pixel(32, 32, Rgb(colour));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut out, ImageFormat::Jpeg)
            .unwrap_or_else(|e| panic!("encode test frame: {e}"));
        out.into_inner()
    }

    fn status(driving: bool) -> ViewEvent {
        ViewEvent::Status {
            driving,
            tab_id: Some(7),
            reason: None,
        }
    }

    fn frame(seq: u64, colour: [u8; 3]) -> ViewEvent {
        ViewEvent::Frame(Frame {
            seq,
            tab_id: 7,
            url: "https://docs.rs/ratatui".to_owned(),
            title: "ratatui".to_owned(),
            ts: 1_000 + seq,
            width: 32,
            height: 32,
            css_width: Some(1280),
            css_height: Some(800),
            jpeg: jpeg(colour),
        })
    }

    fn panel_of(view: BrowserView, low_motion: bool) -> SidePanel {
        SidePanel::new(vec![Box::new(BrowserSide::new(view))], low_motion)
    }

    fn side(panel: &SidePanel) -> &BrowserSide {
        panel.view::<BrowserSide>().unwrap_or_else(|| panic!("no browser view"))
    }

    fn side_mut(panel: &mut SidePanel) -> &mut BrowserSide {
        panel
            .view_mut::<BrowserSide>()
            .unwrap_or_else(|| panic!("no browser view"))
    }

    /// Renders `panel` at its width on a `total`-column screen, at `now`.
    fn draw(panel: &mut SidePanel, total: u16, now: Instant) -> Buffer {
        let width = panel.width(total, WIDTH_MAX_PCT);
        let area = Rect::new(total - width, 0, width, ROWS);
        let mut buf = Buffer::empty(Rect::new(0, 0, total, ROWS));
        panel.render(area, &mut buf, &Theme::default(), now);
        buf
    }

    /// Renders until the page's colour shows (the image worker decodes off the UI thread), or gives up after 5 s.
    fn settle(panel: &mut SidePanel, total: u16, want: [u8; 3]) -> Buffer {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let buf = draw(panel, total, Instant::now());
            if has_colour(&buf, want) || Instant::now() > deadline {
                return buf;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// The text of row `y` from column `from` to the right edge of `buf`.
    fn row(buf: &Buffer, y: u16, from: u16) -> String {
        (from..buf.area.right()).map(|x| buf[(x, y)].symbol()).collect()
    }

    /// Every cell of `buf` below the header row.
    fn body_cells(buf: &Buffer) -> Vec<(u16, u16, String, Color)> {
        let mut out = Vec::new();
        for y in 1..buf.area.height {
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                out.push((x, y, c.symbol().to_owned(), c.fg));
            }
        }
        out
    }

    /// The number of body rows that carry a skeleton bar.
    fn bar_rows(buf: &Buffer) -> usize {
        (1..buf.area.height)
            .filter(|&y| (0..buf.area.width).any(|x| buf[(x, y)].symbol() == BAR_STR))
            .count()
    }

    /// Whether any cell of `buf` is painted `want` (within JPEG error).
    fn has_colour(buf: &Buffer, want: [u8; 3]) -> bool {
        body_cells(buf).iter().any(|(_, _, _, fg)| match *fg {
            Color::Rgb(r, g, b) => r.abs_diff(want[0]) <= 12 && g.abs_diff(want[1]) <= 12 && b.abs_diff(want[2]) <= 12,
            _ => false,
        })
    }

    #[test]
    fn identity_and_quiet_keys() {
        let mut s = BrowserSide::new(view());
        assert_eq!(s.id(), "browser");
        assert_eq!(s.title(), "Browser");
        assert_eq!(s.icon(), ViewIcon::Browser);
        assert_eq!(s.badge(), Badge::Dot, "a dot the panel shows only while unseen");
        assert_eq!(s.meta(), "", "no URL yet: no host");
        assert!(!s.loading(), "not shown: not loading");
        assert_eq!(s.wanted_width(60), None);
        let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
        assert!(!s.on_key(key), "the view takes no keys");
    }

    /// Sends a navigation to `a.test` from the URL line, so the view has one in flight (the skeleton's trigger).
    fn start_navigation(panel: &mut SidePanel, now: Instant) {
        let view = side_mut(panel).view_mut();
        view.focus_url();
        for c in "a.test".chars() {
            let _ = view.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
        let _ = view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now);
    }

    #[test]
    fn loading_shows_skeleton_and_title_at_36_and_60_columns() {
        for total in [36, 60] {
            let mut panel = panel_of(loading_view(), false);
            panel.set_width_pct(WIDE_PCT);
            start_navigation(&mut panel, Instant::now());
            assert!(side(&panel).loading(), "{total} columns: shown, no frame");
            let buf = draw(&mut panel, total, Instant::now());
            let header = row(&buf, 0, 0);
            // The divider's second column cuts the title one step earlier at 36 columns.
            assert!(header.contains("Brows"), "{total} columns: title in {header:?}");
            assert_eq!(bar_rows(&buf), 4, "{total} columns: four bars (one row each)");
            assert!(
                !row(&buf, 1, 0).contains("waiting"),
                "{total} columns: the skeleton replaces the waiting text"
            );
        }
    }

    #[test]
    fn an_idle_stream_with_no_navigation_shows_the_hint_not_the_skeleton() {
        for total in [36, 60] {
            let mut panel = panel_of(loading_view(), false);
            panel.set_width_pct(WIDE_PCT);
            assert!(side(&panel).view().shown(), "{total} columns: the stream is shown");
            assert!(!side(&panel).loading(), "{total} columns: no navigation in flight");
            let buf = draw(&mut panel, total, Instant::now());
            assert_eq!(bar_rows(&buf), 0, "{total} columns: no skeleton without a navigation");
            let rows: Vec<String> = (0..ROWS).map(|y| row(&buf, y, 0)).collect();
            assert!(
                rows.iter().any(|r| r.contains("Type a URL")),
                "{total} columns: {rows:#?}"
            );
            insta::assert_snapshot!(format!("browser_idle_{total}"), text(&buf));
        }
    }

    #[test]
    fn a_refused_open_ends_the_skeleton_and_the_shimmer_and_says_why() {
        // An old fork, or a page that cannot load, refuses the navigation: no frame is coming, so the bars and the
        // tab's shimmer must stop (they ran until a click) and the foot says why.
        let mut panel = panel_of(loading_view(), false);
        panel.set_width_pct(WIDE_PCT);
        let now = Instant::now();
        let view = side_mut(&mut panel).view_mut();
        view.focus_url();
        for c in "a.test".chars() {
            let _ = view.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE), now);
        }
        let (id, _) = view
            .key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), now)
            .unwrap_or_else(|| panic!("Enter sends the navigation"));
        assert!(side(&panel).loading(), "the navigation is in flight");
        side_mut(&mut panel).view_mut().apply(ViewEvent::Ack {
            id,
            ok: false,
            error: Some("net::ERR_NAME_NOT_RESOLVED".to_owned()),
        });
        assert!(
            !side(&panel).loading(),
            "a refusal ends the loading: no shimmer under the icon"
        );
        let buf = draw(&mut panel, 60, Instant::now());
        assert_eq!(bar_rows(&buf), 0, "no skeleton once the open was refused");
        let rows: Vec<String> = (0..ROWS).map(|y| row(&buf, y, 0)).collect();
        assert!(rows.iter().any(|r| r.contains("The page did not open")), "{rows:#?}");
    }

    #[test]
    fn loaded_shows_page_body_at_36_and_60_columns() {
        for total in [36, 60] {
            let mut panel = panel_of(loading_view(), false);
            panel.set_width_pct(WIDE_PCT);
            side_mut(&mut panel).view_mut().apply(frame(1, [200, 40, 90]));
            assert!(!side(&panel).loading(), "{total} columns: a frame ends the loading");
            let buf = settle(&mut panel, total, [200, 40, 90]);
            assert_eq!(bar_rows(&buf), 0, "{total} columns: no skeleton once loaded");
            assert!(has_colour(&buf, [200, 40, 90]), "{total} columns: the page is drawn");
        }
    }

    #[test]
    fn meta_is_the_host() {
        let mut panel = panel_of(loading_view(), false);
        panel.set_width_pct(WIDE_PCT);
        assert_eq!(side(&panel).meta(), "", "no frame: no host yet");
        side_mut(&mut panel).view_mut().apply(frame(1, [1, 2, 3]));
        assert_eq!(side(&panel).meta(), "docs.rs", "the host, driving or not");
        let buf = draw(&mut panel, 60, Instant::now());
        assert!(
            row(&buf, 0, 0).contains("docs.rs"),
            "the header shows the host: {:?}",
            row(&buf, 0, 0)
        );
        side_mut(&mut panel).view_mut().apply(status(false));
        assert_eq!(side(&panel).meta(), "docs.rs", "stopped: the host only");
    }

    /// The header's meta at `total` columns, with the page loaded and the agent driving.
    fn header_at(total: u16) -> String {
        let mut panel = panel_of(loading_view(), true);
        side_mut(&mut panel).view_mut().apply(frame(1, [1, 2, 3]));
        let buf = draw(&mut panel, total, Instant::now());
        row(&buf, 0, 0)
    }

    /// The host is whole or gone at 60, 120 and 200 columns; the header never carries the driving text (the badge does).
    #[test]
    fn meta_keeps_the_host_whole_and_has_no_driving_text_at_60_120_and_200_columns() {
        for total in [60, 120, 200] {
            let header = header_at(total);
            assert!(
                !header.contains("docs") || header.contains("docs.rs"),
                "{total} columns: the host is whole or gone: {header:?}"
            );
            // At 60 columns the divider's second column cuts the title short; from 120 on the header is whole.
            if total > 60 {
                assert!(!header.contains('…'), "{total} columns: no cut: {header:?}");
            }
            assert!(
                !header.contains("driv"),
                "{total} columns: no driving text in the header: {header:?}"
            );
        }
    }

    #[test]
    fn low_motion_skeleton_is_the_same_at_different_times() {
        let mut panel = panel_of(loading_view(), true);
        let base = Instant::now();
        start_navigation(&mut panel, base);
        let a = draw(&mut panel, 60, base);
        let b = draw(&mut panel, 60, base + Duration::from_millis(437));
        assert_eq!(bar_rows(&a), 4);
        assert_eq!(a, b, "low motion: the bars do not move");
    }

    #[test]
    fn motion_moves_the_shimmer_between_times() {
        let mut panel = panel_of(loading_view(), false);
        let base = Instant::now();
        start_navigation(&mut panel, base);
        let a = draw(&mut panel, 60, base);
        let b = draw(&mut panel, 60, base + Duration::from_millis(500));
        assert_eq!(bar_rows(&a), 4);
        assert_eq!(bar_rows(&b), 4);
        assert_ne!(body_cells(&a), body_cells(&b), "the sweep moved the bright run");
    }

    /// The buffer's rows as text, trailing blanks trimmed, for a snapshot.
    fn text(buf: &Buffer) -> String {
        (0..buf.area.height)
            .map(|y| row(buf, y, 0).trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The loading state at 36 and 60 columns (low motion: the skeleton is still), the panel at its widest: the header
    /// with the title and the driving marker (no host yet), then the four bars.
    #[test]
    fn snapshot_loading_at_36_and_60_columns() {
        for total in [36, 60] {
            let mut panel = panel_of(loading_view(), true);
            panel.set_width_pct(WIDTH_MAX_PCT);
            start_navigation(&mut panel, Instant::now());
            let buf = draw(&mut panel, total, Instant::now());
            insta::assert_snapshot!(format!("browser_loading_{total}"), text(&buf));
        }
    }

    /// A loaded frame at 36 and 60 columns, the panel at its widest: the header with the host, the view's header and the
    /// page.
    #[test]
    fn snapshot_loaded_at_36_and_60_columns() {
        for total in [36, 60] {
            let mut panel = panel_of(loading_view(), true);
            panel.set_width_pct(WIDTH_MAX_PCT);
            side_mut(&mut panel).view_mut().apply(frame(1, [200, 40, 90]));
            let buf = settle(&mut panel, total, [200, 40, 90]);
            insta::assert_snapshot!(format!("browser_loaded_{total}"), text(&buf));
        }
    }
}
