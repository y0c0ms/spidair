//! Ctrl+drag pans the shown diagram, and the foot row's buttons zoom it (#86).

use std::time::Instant;

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::*;
use crate::panel::viewer::lookup;
use crate::theme::Theme;

/// A chart taller and wider than the body it is drawn in.
const CHART: &str = "flowchart TD\n  A[Step one of a long chain] --> B[Step two of a long chain]\n  A --> C[Another branch with words]\n  A --> D[A third branch with more words]\n  B --> E[Step three]\n  E --> F[Step four]\n  F --> G[Step five]\n  G --> H[Step six]\n";

fn shown() -> DiagramsView {
    let mut view = DiagramsView::default();
    let (id, _) = lookup(CHART).expect("the chart renders");
    view.open(id);
    view
}

fn draw(view: &mut DiagramsView, width: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, 12);
    let mut buf = Buffer::empty(area);
    let cx = RenderCtx {
        theme: &Theme::default(),
        low_motion: true,
        now: Instant::now(),
        icons: crate::prompt_frame::icons::IconMode::Unicode,
    };
    view.render(area, &mut buf, &cx);
    (0..12)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn mouse(view: &mut DiagramsView, kind: MouseEventKind, column: u16, row: u16, modifiers: KeyModifiers) -> bool {
    let event = MouseEvent {
        kind,
        column,
        row,
        modifiers,
    };
    view.on_mouse(event, Rect::new(0, 0, 40, 12), Wheel::default())
}

#[test]
fn a_ctrl_drag_moves_the_chart_with_the_pointer_and_back() {
    let mut view = shown();
    let chart = |rows: &[String]| rows[..11].join("\n");
    let start = chart(&draw(&mut view, 40));
    let press = MouseEventKind::Down(MouseButton::Left);
    let moved = MouseEventKind::Drag(MouseButton::Left);
    let release = MouseEventKind::Up(MouseButton::Left);
    // Without ctrl the press is not taken and a drag does nothing.
    assert!(!mouse(&mut view, press, 20, 8, KeyModifiers::NONE));
    assert!(!mouse(&mut view, moved, 10, 4, KeyModifiers::NONE));
    assert_eq!(chart(&draw(&mut view, 40)), start);
    assert!(mouse(&mut view, press, 20, 8, KeyModifiers::CONTROL));
    assert!(mouse(&mut view, moved, 10, 4, KeyModifiers::NONE));
    let panned = chart(&draw(&mut view, 40));
    assert_ne!(panned, start, "dragged up and left, the view went down and right");
    assert!(mouse(&mut view, moved, 20, 8, KeyModifiers::NONE));
    assert_eq!(chart(&draw(&mut view, 40)), start, "and back with the pointer");
    assert!(mouse(&mut view, release, 20, 8, KeyModifiers::NONE));
    assert!(!mouse(&mut view, moved, 0, 0, KeyModifiers::NONE), "the hold ended");
}

#[test]
fn the_buttons_of_the_foot_zoom_out_in_and_back() {
    let mut view = shown();
    let foot = |view: &mut DiagramsView| draw(view, 60)[11].clone();
    assert!(
        foot(&mut view).starts_with("[-] [+] [fit ^0] "),
        "{:?}",
        foot(&mut view)
    );
    let opened = view.meta();
    let press = MouseEventKind::Down(MouseButton::Left);
    assert!(mouse(&mut view, press, 1, 11, KeyModifiers::NONE));
    assert_ne!(view.meta(), opened, "smaller");
    let smaller = view.meta();
    foot(&mut view);
    assert!(mouse(&mut view, press, 5, 11, KeyModifiers::NONE));
    assert_eq!(view.meta(), opened, "larger again");
    foot(&mut view);
    assert!(mouse(&mut view, press, 1, 11, KeyModifiers::NONE));
    assert_eq!(view.meta(), smaller);
    foot(&mut view);
    assert!(mouse(&mut view, press, 9, 11, KeyModifiers::NONE));
    assert_eq!(view.meta(), opened, "fit");
    // Too narrow for the buttons and a hint: the hint alone.
    assert!(!draw(&mut view, 23)[11].contains("[-]"));
    assert!(draw(&mut view, 24)[11].contains("[-]"));
}
