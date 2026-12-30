//! The search field at the top of the Settings tab: always there, drawn like the search field of the Files tab, taken by a
//! click or `/`. It finds single settings (label, description, current value, settings.json key, button) and whole
//! categories (a group or a section), says how many settings match, and `×` clears it.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;

use super::section_name;
use crate::panel::files::icons::{Chrome, chrome};
use crate::panel::files::render::{Edit, field, fit_right};
use crate::panel::side::RenderCtx;
use crate::prompt_frame::icons::IconMode;
use crate::settings::{RowKind, SaveKey, SessionKey, SettingRow, value_text};
use crate::text::width;
use crate::theme::Token;

/// What the empty field says, the longest that fits first.
const PLACEHOLDERS: [&str; 3] = ["Search settings  ( / )", "Search settings", "Search"];
/// The height from which a rule stands between the field and the list; a lower tab keeps the row for the list.
const RULE_MIN_HEIGHT: u16 = 10;
/// The columns of a typed field (its brackets included) from which the count is spelled out, whatever the text's length.
const ROOMY_FIELD: usize = 16;

/// Where the last frame drew the field and its `×`, for the mouse. Empty rects before a frame, and with no `×`.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Hits {
    field: Rect,
    clear: Rect,
}

/// What a click on the head of the tab is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// The field: it takes the typing.
    Field,
    /// The `×`: the search is cleared.
    Clear,
}

impl Hits {
    /// What stands at `column`, `row` of the screen, `None` outside the field.
    pub(super) fn at(self, column: u16, row: u16) -> Option<Target> {
        let at = Position::new(column, row);
        if self.clear.contains(at) {
            Some(Target::Clear)
        } else {
            self.field.contains(at).then_some(Target::Field)
        }
    }
}

/// Whether `row` is shown for `query`: each of its words is, without case, in the row's label, group, section,
/// description, value, button or settings.json key.
pub(super) fn matches(row: &SettingRow, query: &str) -> bool {
    let mut texts = vec![
        row.label.clone(),
        row.group.clone(),
        section_name(row.section).to_owned(),
        row.help.clone(),
        row.id.clone(),
    ];
    texts.extend(save_key(row));
    match &row.kind {
        RowKind::Buttons(buttons) => texts.extend(buttons.iter().map(|button| button.label.clone())),
        RowKind::Choice(_) | RowKind::NamedChoice(_) | RowKind::Toggle | RowKind::Pin | RowKind::Number { .. } => {}
    }
    if !row.value.is_null() {
        texts.push(value_text(row, &row.value));
    }
    let texts: Vec<String> = texts.iter().map(|text| text.to_lowercase()).collect();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| texts.iter().any(|text| text.contains(word)))
}

/// The key the row is saved under, as its file names it (the row's id is not the key for every row).
fn save_key(row: &SettingRow) -> Option<String> {
    match row.save.as_ref()? {
        SaveKey::Setting { path } | SaveKey::UserSetting { path } => Some(path.join(".")),
        SaveKey::Pins { .. } => Some("files.pins".to_owned()),
        SaveKey::SearchProvider { .. } => Some("searchRouting.providers".to_owned()),
        SaveKey::Session {
            key: SessionKey::Thinking,
        } => Some("defaultThinkingLevel".to_owned()),
        SaveKey::Session {
            key: SessionKey::CacheRetention,
        } => Some("cache-control.retention".to_owned()),
    }
}

/// The glyph that clears the search.
pub(super) fn clear_mark(icons: IconMode) -> &'static str {
    match icons {
        IconMode::Ascii => "x",
        IconMode::Nerd | IconMode::Unicode => "×",
    }
}

/// The count of matches as the field says it, when there is room: spelled out, or the number alone.
fn count(matched: usize, room: usize, query: &str) -> Option<String> {
    let spelled = match matched {
        1 => "1 match".to_owned(),
        n => format!("{n} matches"),
    };
    // A typed field is the text in brackets with the cursor after it.
    let wanted = width(query) + 3;
    [spelled, matched.to_string()]
        .into_iter()
        .find(|text| room.saturating_sub(width(text) + 1) >= wanted.min(ROOMY_FIELD))
}

/// Draws the field on the first row of `area`, and the rule under it when the tab is high enough. `typing` is whether the
/// field has the keys, `matched` the settings it left. Returns the rows used and where a click goes.
pub(super) fn draw(
    area: Rect,
    buf: &mut Buffer,
    cx: &RenderCtx<'_>,
    query: &str,
    typing: bool,
    matched: usize,
) -> (u16, Hits) {
    let row = Rect { height: 1, ..area };
    let mut hits = Hits {
        field: row,
        clear: Rect::default(),
    };
    let mark = chrome(Chrome::Search, cx.icons);
    let mark_cols = width(mark) + 1;
    buf.set_stringn(row.x, row.y, mark, width(mark), cx.theme.fg(Token::Dim));
    let x = row.x.saturating_add(u16::try_from(mark_cols).unwrap_or(u16::MAX));
    let mut room = usize::from(row.right().saturating_sub(x));
    if !query.is_empty() {
        // A space and the `×` at the right edge; the space is part of the target.
        let clear = Rect {
            x: row.right().saturating_sub(2).max(row.x),
            width: row.width.min(2),
            ..row
        };
        hits.clear = clear;
        let at = row.right().saturating_sub(1);
        buf.set_stringn(at, row.y, clear_mark(cx.icons), 1, cx.theme.fg(Token::Text));
        room = room.saturating_sub(2);
        if let Some(text) = count(matched, room, query) {
            let cols = u16::try_from(width(&text)).unwrap_or(0);
            buf.set_stringn(
                clear.x.saturating_sub(cols),
                row.y,
                &text,
                usize::from(cols),
                cx.theme.fg(Token::Dim),
            );
            room = room.saturating_sub(usize::from(cols) + 1);
        }
    }
    if typing {
        field(
            buf,
            (x, row.y),
            room,
            &Edit::new(query),
            (Token::Accent, Modifier::BOLD),
            cx.theme,
        );
    } else if query.is_empty() {
        let text = PLACEHOLDERS
            .into_iter()
            .find(|text| width(text) <= room)
            .unwrap_or(PLACEHOLDERS[2]);
        buf.set_stringn(x, row.y, text, room, cx.theme.fg(Token::Dim));
    } else {
        buf.set_stringn(x, row.y, fit_right(query, room), room, cx.theme.fg(Token::Text));
    }
    if area.height < RULE_MIN_HEIGHT {
        return (1, hits);
    }
    let rule = "─".repeat(usize::from(area.width));
    buf.set_stringn(
        area.x,
        area.y + 1,
        &rule,
        usize::from(area.width),
        cx.theme.fg(Token::Border),
    );
    (2, hits)
}
