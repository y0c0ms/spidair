//! The page of a Markdown file written together with the agent, hosted by the Canvas tab: the transcript's renderer,
//! read again when the file changes, with the block a proposal would change marked.

#![expect(
    clippy::string_slice,
    reason = "every cut is where a match or a blank line starts or ends"
)]

use std::any::Any;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;

use super::{RenderCtx, SideView, ViewIcon};
use crate::panel::wheel::Wheel;
use crate::theme::{Theme, Token};

/// The view's id.
pub const ID: &str = "markdown_page";
/// How often the file's time is looked at.
const POLL: Duration = Duration::from_secs(1);

/// The rendered page of one Markdown file.
#[derive(Debug, Default)]
pub struct MarkdownPage {
    path: Option<PathBuf>,
    title: String,
    text: String,
    read: Option<SystemTime>,
    next: Option<Instant>,
    /// The old texts proposed for this file.
    proposed: Vec<String>,
    scroll: usize,
    /// Bring the first proposal into view at the next draw.
    jump: bool,
}

/// The rows of `text` at `width`, and the row the first marked block starts on. A block holding a proposed old text is
/// rendered on its own, with a bar before its rows and a label above them.
fn rows(text: &str, proposed: &[String], width: u16, theme: &Theme) -> (Vec<Line<'static>>, Option<usize>) {
    let text = text.replace("\r\n", "\n");
    let mut spans: Vec<(usize, usize)> = proposed
        .iter()
        .filter_map(|old| {
            let old = old.replace("\r\n", "\n");
            let at = text.find(&old)?;
            let start = text[..at].rfind("\n\n").map_or(0, |n| n + 2);
            let after = at + old.trim_end().len();
            let end = text[after..].find("\n\n").map_or(text.len(), |n| after + n);
            Some((start, end.max(start)))
        })
        .collect();
    spans.sort_unstable();
    let mut out = Vec::new();
    let mut first = None;
    let mut at = 0;
    for (start, end) in spans {
        if start < at {
            continue;
        }
        out.extend(crate::markdown::render(&text[at..start], width, theme));
        // The blank line between blocks, which a block rendered on its own does not carry.
        if !out.is_empty() {
            out.push(Line::default());
        }
        first.get_or_insert(out.len());
        out.push(Line::styled("proposed · y accept · n refuse", theme.fg(Token::Warning)));
        for mut line in crate::markdown::render(&text[start..end], width.saturating_sub(2), theme) {
            line.spans
                .insert(0, ratatui::text::Span::styled("┃ ", theme.fg(Token::Warning)));
            out.push(line);
        }
        out.push(Line::default());
        at = end;
    }
    out.extend(crate::markdown::render(&text[at..], width, theme));
    (out, first)
}

impl MarkdownPage {
    fn load(&mut self) {
        let Some(path) = &self.path else {
            return;
        };
        self.read = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        self.text = std::fs::read_to_string(path).unwrap_or_else(|e| format!("cannot read it: {e}"));
    }
}

impl SideView for MarkdownPage {
    fn id(&self) -> &'static str {
        ID
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn host(&self) -> Option<&'static str> {
        Some("diagrams")
    }

    fn icon(&self) -> ViewIcon {
        ViewIcon::Diagram
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let (lines, first) = rows(
            &self.text,
            &self.proposed,
            area.width.saturating_sub(2).max(1),
            cx.theme,
        );
        if std::mem::take(&mut self.jump)
            && let Some(first) = first
        {
            // What stands before it stays in view.
            self.scroll = first.saturating_sub(usize::from(area.height) / 3);
        }
        self.scroll = self.scroll.min(lines.len().saturating_sub(1));
        for (y, line) in (area.y..area.bottom()).zip(lines.iter().skip(self.scroll)) {
            buf.set_line(area.x + 1, y, line, area.width.saturating_sub(2));
        }
    }

    fn open_file(&mut self, path: &Path) {
        self.title = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        self.path = Some(path.to_path_buf());
        self.scroll = 0;
        self.load();
    }

    fn show_proposals(&mut self, proposed: &[(PathBuf, String)]) {
        let mine: Vec<String> = proposed
            .iter()
            .filter(|(file, _)| Some(file) == self.path.as_ref())
            .map(|(_, old)| old.clone())
            .collect();
        self.jump = !mine.is_empty();
        self.proposed = mine;
    }

    fn tick_shown(&mut self, now: Instant, shown: bool) -> bool {
        if !shown || self.path.is_none() || self.next.is_some_and(|at| now < at) {
            return false;
        }
        self.next = Some(now + POLL);
        let read = self
            .path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
        if read == self.read {
            return false;
        }
        self.load();
        true
    }

    fn deadline_shown(&self, now: Instant, shown: bool) -> Option<Instant> {
        (shown && self.path.is_some()).then(|| self.next.unwrap_or(now))
    }

    fn on_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.scroll += 1,
            KeyCode::Char('k') | KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            _ => return false,
        }
        true
    }

    fn on_mouse(&mut self, ev: MouseEvent, _area: Rect, wheel: Wheel) -> bool {
        match ev.kind {
            MouseEventKind::ScrollDown => self.scroll += usize::from(wheel.lines),
            MouseEventKind::ScrollUp => self.scroll = self.scroll.saturating_sub(usize::from(wheel.lines)),
            _ => return false,
        }
        true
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
    use super::*;

    #[test]
    fn the_block_a_proposal_changes_is_marked_and_the_rest_is_not() {
        let text = "# Title\r\n\r\nThe first paragraph.\r\n\r\nThe second one.\r\n";
        let (lines, first) = rows(text, &["second".to_owned()], 40, &Theme::default());
        let shown: Vec<String> = lines.iter().map(ToString::to_string).collect();
        let at = first.expect("marked");
        assert!(shown[at].starts_with("proposed"), "{shown:?}");
        assert_eq!(shown[at + 1], "┃ The second one.", "{shown:?}");
        assert!(shown.iter().any(|l| l == "The first paragraph."), "{shown:?}");
    }

    use crossterm::event::{KeyModifiers, MouseButton};

    fn shown(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect()
    }

    const LABEL: &str = "proposed · y accept · n refuse";

    /// A block stands one blank line from what is around it, and a change inside a marked block is not marked again.
    #[test]
    fn marked_blocks_keep_the_blank_lines_and_one_label() {
        let theme = Theme::default();
        let text = "alpha one\nalpha two\n\nbeta\n\ngamma\n";
        let proposed = ["alpha one".to_owned(), "two".to_owned(), "gamma".to_owned()];
        let (lines, first) = rows(text, &proposed, 40, &theme);
        assert_eq!(first, Some(0), "no blank line above the first block of the file");
        let said = shown(&lines);
        assert_eq!(said.iter().filter(|l| *l == LABEL).count(), 2, "{said:?}");
        let last = said.iter().rposition(|l| l == LABEL).expect("gamma");
        assert_eq!(said[last - 1], "", "{said:?}");
        assert_eq!(said[last + 1], "┃ gamma", "{said:?}");
        assert!(said.contains(&"beta".to_owned()), "{said:?}");
        // Two changes in one paragraph: the second starts inside the block the first marked.
        let (lines, _) = rows("a b\n\nc\n", &["a".to_owned(), "b".to_owned()], 40, &theme);
        assert_eq!(shown(&lines).iter().filter(|l| *l == LABEL).count(), 1);
        // A change that ends where the next block starts marks its own block only.
        let (lines, _) = rows("one\n\ntwo\n", &["one\n".to_owned()], 40, &theme);
        let said = shown(&lines);
        let marked: Vec<&String> = said.iter().filter(|l| l.starts_with('┃')).collect();
        assert_eq!(marked, ["┃ one"]);
    }

    fn draw(page: &mut MarkdownPage, width: u16, height: u16) -> Vec<String> {
        let theme = Theme::default();
        let cx = RenderCtx {
            theme: &theme,
            low_motion: true,
            now: Instant::now(),
            icons: crate::prompt_frame::icons::IconMode::Unicode,
        };
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        page.render(area, &mut buf, &cx);
        (0..height)
            .map(|y| {
                let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
                row.trim_end().to_owned()
            })
            .collect()
    }

    fn paragraphs(n: usize) -> String {
        (1..=n).map(|i| format!("part {i}\n\n")).collect::<Vec<_>>().concat()
    }

    fn page_of(text: &str) -> (tempfile::TempDir, PathBuf, MarkdownPage) {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("notes.md");
        std::fs::write(&file, text).expect("write");
        let mut page = MarkdownPage::default();
        page.open_file(&file);
        (dir, file, page)
    }

    #[test]
    fn the_page_is_a_hosted_view_of_canvas_named_after_its_file() {
        let (_dir, _, mut page) = page_of("x\n");
        assert_eq!(
            (page.id(), page.title(), page.host()),
            (ID, "notes.md", Some("diagrams"))
        );
        assert_eq!(draw(&mut page, 20, 3)[0], " x", "one column from the edge");
    }

    #[test]
    fn a_proposal_of_this_file_is_brought_a_third_down_once() {
        let (_dir, file, mut page) = page_of(&paragraphs(40));
        page.show_proposals(&[(file.with_extension("other"), "part 30".to_owned())]);
        assert!(!draw(&mut page, 30, 12).contains(&format!(" {LABEL}")));
        page.show_proposals(&[(file, "part 30".to_owned())]);
        assert_eq!(draw(&mut page, 40, 12)[4], format!(" {LABEL}"));
        page.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(draw(&mut page, 40, 12)[3], format!(" {LABEL}"), "not brought back");
    }

    #[test]
    fn the_keys_and_the_wheel_scroll_the_page_and_stop_at_its_ends() {
        let (_dir, _, mut page) = page_of("a\n\nb\n\nc\n\nd\n");
        let key = |page: &mut MarkdownPage, code| page.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        assert!(key(&mut page, KeyCode::Char('j')) && page.scroll == 1);
        assert!(key(&mut page, KeyCode::Down) && page.scroll == 2);
        assert!(key(&mut page, KeyCode::Char('k')) && page.scroll == 1);
        assert!(key(&mut page, KeyCode::Up) && page.scroll == 0);
        assert!(!key(&mut page, KeyCode::Char('x')));
        let wheel = |page: &mut MarkdownPage, kind| {
            let ev = MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            };
            let wheel = Wheel { lines: 3, rows: 1 };
            page.on_mouse(ev, Rect::new(0, 0, 20, 5), wheel)
        };
        assert!(wheel(&mut page, MouseEventKind::ScrollDown) && page.scroll == 3);
        assert!(wheel(&mut page, MouseEventKind::ScrollDown) && page.scroll == 6);
        draw(&mut page, 20, 3);
        assert_eq!(page.scroll, 6, "the last row stays reachable");
        assert!(wheel(&mut page, MouseEventKind::ScrollUp) && page.scroll == 3);
        assert!(!wheel(&mut page, MouseEventKind::Down(MouseButton::Left)));
    }

    #[test]
    fn a_changed_file_is_read_again_once_a_second_while_the_page_is_shown() {
        let now = Instant::now();
        let mut empty = MarkdownPage::default();
        assert!(!empty.tick_shown(now, true));
        assert_eq!(empty.deadline_shown(now, true), None);
        let (_dir, file, mut page) = page_of("old\n");
        assert_eq!(page.deadline_shown(now, false), None);
        assert_eq!(page.deadline_shown(now, true), Some(now));
        assert!(!page.tick_shown(now, true), "nothing changed");
        assert_eq!(page.deadline_shown(now, true), Some(now + POLL));
        let later = SystemTime::now() + Duration::from_secs(60);
        std::fs::write(&file, "new\n").expect("write");
        std::fs::File::options()
            .write(true)
            .open(&file)
            .and_then(|f| f.set_modified(later))
            .expect("touch");
        assert!(!page.tick_shown(now + POLL / 2, true), "not yet");
        assert!(!page.tick_shown(now + POLL, false), "not shown");
        assert!(page.tick_shown(now + POLL, true));
        assert_eq!(draw(&mut page, 20, 2)[0], " new");
    }

    #[test]
    fn a_view_that_draws_no_pages_places_no_source_line() {
        let (_dir, file, mut page) = page_of("x\n");
        assert!(!page.show_source_line(&file, 1));
    }
}
