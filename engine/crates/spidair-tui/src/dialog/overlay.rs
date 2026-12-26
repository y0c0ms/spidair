//! Where an overlay dialog goes: Pi's `OverlayOptions` and `resolveOverlayLayout` (pi-tui `tui.js`), as
//! [`OverlayOptions`] (deserialised from the JSON an extension passes) and [`overlay_rect`].

use crate::text::slice_or_empty;
use ratatui::layout::Rect;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// A size: cells, or a percentage of the area (Pi `SizeValue`, `40` or `"37.5%"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeValue {
    /// Absolute cells (a JSON number, floored).
    Cells(i64),
    /// `digits / 10^scale` percent, kept as integers so `"37.5%"` floors exactly.
    Percent {
        /// The percentage without its decimal point (`375` for `"37.5%"`).
        digits: u128,
        /// Number of decimals (`1` for `"37.5%"`).
        scale: u32,
    },
}

impl SizeValue {
    /// Pi `parseSizeValue`: a number, or `<digits>[.<digits>]%`; anything else is `None` (the default applies).
    pub fn parse(value: &Value) -> Option<Self> {
        if let Some(n) = value.as_f64() {
            #[expect(clippy::cast_possible_truncation, reason = "floors on purpose; `as` saturates")]
            return Some(Self::Cells(n.floor() as i64));
        }
        let text = value.as_str()?.strip_suffix('%')?;
        let (int, frac) = text.split_once('.').unwrap_or((text, ""));
        let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !all_digits(int) || (text.contains('.') && !all_digits(frac)) {
            return None;
        }
        // 38 digits fit in u128; more decimals cannot change the floor of a terminal-sized result
        let frac = slice_or_empty(frac, ..frac.len().min(18));
        let digits = format!("{int}{frac}").parse().unwrap_or(u128::MAX);
        Some(Self::Percent {
            digits,
            scale: u32::try_from(frac.len()).unwrap_or(0),
        })
    }

    /// Cells for a `reference` size (the area width or height), floored.
    pub fn resolve(self, reference: u16) -> i64 {
        match self {
            Self::Cells(n) => n,
            Self::Percent { digits, scale } => {
                let cells = u128::from(reference).saturating_mul(digits) / (100 * 10u128.pow(scale));
                i64::try_from(cells).unwrap_or(i64::MAX)
            }
        }
    }
}

/// Pi's anchor names; anything unknown is [`Anchor::Center`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[expect(missing_docs, reason = "the names say it")]
pub enum Anchor {
    #[default]
    Center,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    TopCenter,
    BottomCenter,
    LeftCenter,
    RightCenter,
}

/// Pi `OverlayOptions` (camelCase JSON). `visible` and `nonCapturing` are behaviour, not layout, and not read here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayOptions {
    /// Width; default `min(80, available)`.
    #[serde(deserialize_with = "size")]
    pub width: Option<SizeValue>,
    /// Lower bound for the width (still capped by the available width).
    #[serde(deserialize_with = "cells")]
    pub min_width: Option<i64>,
    /// Cap on the rows; default: the content height.
    #[serde(deserialize_with = "size")]
    pub max_height: Option<SizeValue>,
    /// Where it sits when `row`/`col` are absent.
    #[serde(deserialize_with = "anchor")]
    pub anchor: Anchor,
    /// Shift right (negative: left) from the resolved position.
    #[serde(deserialize_with = "cells")]
    pub offset_x: Option<i64>,
    /// Shift down (negative: up).
    #[serde(deserialize_with = "cells")]
    pub offset_y: Option<i64>,
    /// Row: absolute cells, or a percentage of the free rows (`"0%"` top, `"100%"` bottom); overrides the anchor.
    /// An invalid value reads as `"50%"` (Pi: centered).
    #[serde(deserialize_with = "position")]
    pub row: Option<SizeValue>,
    /// Column, like `row`.
    #[serde(deserialize_with = "position")]
    pub col: Option<SizeValue>,
    /// Space kept free at the edges: one number for all sides, or `{top, right, bottom, left}`.
    pub margin: Margin,
}

/// Overlay margins in cells, negatives read as 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[expect(missing_docs, reason = "the names say it")]
pub struct Margin {
    pub top: i64,
    pub right: i64,
    pub bottom: i64,
    pub left: i64,
}

impl<'de> Deserialize<'de> for Margin {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        let side = |k: &str| floor(v.get(k).unwrap_or(&v)).unwrap_or(0).max(0);
        Ok(Self {
            top: side("top"),
            right: side("right"),
            bottom: side("bottom"),
            left: side("left"),
        })
    }
}

#[expect(clippy::cast_possible_truncation, reason = "floors on purpose; `as` saturates")]
fn floor(v: &Value) -> Option<i64> {
    v.as_f64().map(|n| n.floor() as i64)
}
fn size<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SizeValue>, D::Error> {
    Ok(SizeValue::parse(&Value::deserialize(d)?))
}
fn cells<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(floor(&Value::deserialize(d)?))
}
fn anchor<'de, D: Deserializer<'de>>(d: D) -> Result<Anchor, D::Error> {
    Ok(Anchor::deserialize(Value::deserialize(d)?).unwrap_or_default())
}
fn position<'de, D: Deserializer<'de>>(d: D) -> Result<Option<SizeValue>, D::Error> {
    let v = Value::deserialize(d)?;
    let center = SizeValue::Percent { digits: 50, scale: 0 };
    Ok((!v.is_null()).then(|| SizeValue::parse(&v).unwrap_or(center)))
}

/// Pi `resolveOverlayLayout` for content `content_height` rows tall, inside `area` (percentages refer to it).
/// The result always lies inside `area`; a zero area gives an empty rect at its corner.
pub fn overlay_rect(opts: &OverlayOptions, content_height: u16, area: Rect) -> Rect {
    let (term_w, term_h) = (i64::from(area.width), i64::from(area.height));
    let m = opts.margin;
    let avail_w = (term_w - m.left - m.right).max(1);
    let avail_h = (term_h - m.top - m.bottom).max(1);
    let mut width = opts.width.map_or(80.min(avail_w), |w| w.resolve(area.width));
    width = width.max(opts.min_width.unwrap_or(i64::MIN)).min(avail_w).max(1);
    let max_height = opts.max_height.map(|h| h.resolve(area.height).min(avail_h).max(1));
    let height = i64::from(content_height).min(max_height.unwrap_or(i64::MAX));
    let (row_at, col_at) = anchor_fractions(opts.anchor);
    let row = place(opts.row, row_at, avail_h - height, m.top) + opts.offset_y.unwrap_or(0);
    let col = place(opts.col, col_at, avail_w - width, m.left) + opts.offset_x.unwrap_or(0);
    let row = row.min(term_h - m.bottom - height).max(m.top).clamp(0, term_h);
    let col = col.min(term_w - m.right - width).max(m.left).clamp(0, term_w);
    let cell = |v: i64| u16::try_from(v).unwrap_or(0);
    Rect::new(
        area.x.saturating_add(cell(col)),
        area.y.saturating_add(cell(row)),
        cell(width.min(term_w - col)),
        cell(height.min(term_h - row)),
    )
}

/// Anchor position along each axis in halves: 0 start, 1 center, 2 end (row, col).
fn anchor_fractions(anchor: Anchor) -> (i64, i64) {
    match anchor {
        Anchor::TopLeft => (0, 0),
        Anchor::TopCenter => (0, 1),
        Anchor::TopRight => (0, 2),
        Anchor::LeftCenter => (1, 0),
        Anchor::Center => (1, 1),
        Anchor::RightCenter => (1, 2),
        Anchor::BottomLeft => (2, 0),
        Anchor::BottomCenter => (2, 1),
        Anchor::BottomRight => (2, 2),
    }
}

/// One axis: an explicit position (cells, or a percentage of the free space `slack`), else the anchor's
/// (`halves` of `slack`, floored as Pi does).
fn place(explicit: Option<SizeValue>, halves: i64, slack: i64, margin: i64) -> i64 {
    match explicit {
        Some(SizeValue::Cells(n)) => n,
        Some(pct) => margin + pct.resolve(u16::try_from(slack.max(0)).unwrap_or(u16::MAX)),
        None => margin + (slack * halves).div_euclid(2),
    }
}
