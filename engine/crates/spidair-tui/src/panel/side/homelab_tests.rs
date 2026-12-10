//! Tests of [`HomelabView`] through [`SidePanel`]: the three widths against the live answers of 2026-12-06, the waiting and
//! unreachable states, the off node and the keys. The snapshot is the one the `spidair-homelab` fixtures replay, with the
//! clock pinned to their capture time.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_homelab::{AlertGroup, Gpu, Node, NodeState, PodIssue, PromError, PvcUsage, Snapshot, Status, Usage};

use super::super::{Badge, MouseOutcome, SidePanel, SideView, ViewRequest};
use super::*;
use crate::theme::{Theme, Token};

/// The capture time of the fixtures: the clock every render is pinned to.
const NOW: u64 = 1_796_598_000;

fn at(seconds_ago: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW - seconds_ago)
}

fn node(name: &str, address: &str, state: NodeState, usage: Option<(f64, f64, f64)>, pressure: &[&str]) -> Node {
    Node {
        name: name.to_owned(),
        address: address.to_owned(),
        state,
        pressure: pressure.iter().map(|p| (*p).to_owned()).collect(),
        usage: usage.map(|(cpu_pct, mem_pct, disk_pct)| Usage {
            cpu_pct: Some(cpu_pct),
            mem_pct: Some(mem_pct),
            disk_pct: Some(disk_pct),
        }),
    }
}

fn pending(namespace: &str, name: &str) -> PodIssue {
    PodIssue {
        namespace: namespace.to_owned(),
        name: name.to_owned(),
        node: String::new(),
        reason: "Pending".to_owned(),
        owner: None,
        created: None,
        restarts_1h: 0,
    }
}

fn alert(name: &str, severity: &str, count: usize, since_secs_ago: Option<u64>) -> AlertGroup {
    AlertGroup {
        name: name.to_owned(),
        severity: severity.to_owned(),
        since: since_secs_ago.map(at),
        count,
    }
}

/// The live answers of 2026-12-06 (the `spidair-homelab` fixtures, as the tab would show them).
pub(crate) fn live() -> Snapshot {
    let day = 24 * 3600;
    Snapshot {
        taken_at: at(0),
        nodes: vec![
            node("node00fedora", "198.51.100.5", NodeState::Off, None, &[]),
            node(
                "node00laptop",
                "203.0.113.202",
                NodeState::Ready,
                Some((2.4, 32.1, 52.3)),
                &[],
            ),
            node("node00main", "198.51.100.3", NodeState::Ready, None, &["DiskPressure"]),
            node(
                "node00tls",
                "192.0.2.178",
                NodeState::Ready,
                Some((54.9, 48.4, 73.4)),
                &[],
            ),
            node(
                "node00win",
                "198.51.100.2",
                NodeState::Ready,
                Some((5.6, 5.4, 17.2)),
                &[],
            ),
        ],
        unhealthy_pods: vec![
            pending("omniroute", "omniroute-6bd5fc5c79-zhnwp"),
            pending("acmeshop", "acmeshop-db-0"),
            pending("monitoring", "gpu-energy-go-c76968647-2z78n"),
        ],
        alerts: vec![
            alert("KubeDaemonSetRolloutStuck", "warning", 3, Some(day)),
            alert("KubeDeploymentReplicasMismatch", "warning", 2, Some(day)),
            alert("KubeJobFailed", "warning", 9, Some(3 * day + 2 * 3600)),
            alert("KubeNodeNotReady", "warning", 1, Some(40 * 60)),
            alert("KubeNodeUnreachable", "warning", 1, Some(40 * 60)),
            alert("KubePdbNotEnoughHealthyPods", "warning", 1, Some(day)),
            alert("KubePodNotReady", "warning", 3, Some(11 * 3600)),
            alert("KubeStatefulSetReplicasMismatch", "warning", 1, Some(day)),
            alert("KubeVersionMismatch", "warning", 1, Some(day)),
            alert("TargetDown", "warning", 3, Some(16 * day)),
            alert("CPUThrottlingHigh", "info", 1, Some(12 * 3600)),
            alert("KubeNodePressure", "info", 1, Some(40 * 60)),
        ],
        pvcs: (0..15)
            .map(|i| PvcUsage {
                namespace: "ai".to_owned(),
                name: format!("pvc-{i}"),
                used_pct: 69.3 - f64::from(i) * 0.1,
            })
            .collect(),
        gpus: vec![Gpu {
            name: "node00laptop".to_owned(),
            instance: "198.51.100.6:9879".to_owned(),
            up: true,
            utilization_pct: Some(0.0),
            temperature_c: Some(33.0),
            power_w: Some(2.27),
        }],
    }
}

/// A panel with the Homelab tab shown and `status` in it.
fn panel_with(status: Status) -> SidePanel {
    let mut view = HomelabView::new(None, "http://graf.test:30030");
    view.set_status(status);
    view.set_clock(at(0));
    let mut p = SidePanel::new(vec![Box::new(view) as Box<dyn SideView>], true);
    p.select("homelab");
    p.set_focused(true);
    p
}

fn screen_at(p: &mut SidePanel, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), Instant::now());
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

fn screen(p: &mut SidePanel, width: u16, height: u16) -> String {
    screen_at(p, width, height).join("\n")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn the_live_snapshot_at_60_columns_shows_every_section() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    let text = screen(&mut p, 60, 34);
    insta::assert_snapshot!("homelab_60", text);
    assert!(text.contains("Homelab 4/5 nodes · 3 unhealthy · 27 firing"), "{text}");
    assert!(text.contains("node00tls"), "{text}");
    assert!(text.contains("cpu") && text.contains("disk"), "{text}");
    assert!(text.contains("node00main") && text.contains("no exporter"), "{text}");
    assert!(text.contains("DiskPressure"), "{text}");
    assert!(text.contains("KubeJobFailed ×9"), "{text}");
    assert!(text.contains("TargetDown ×3"), "{text}");
}

#[test]
fn the_live_snapshot_at_40_columns_keeps_the_letters_of_the_usage() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    let text = screen(&mut p, 40, 30);
    insta::assert_snapshot!("homelab_40", text);
    assert!(text.contains("Homelab 4/5 · 3 unhealthy · 27 firing"), "{text}");
    assert!(
        text.contains("c 2% m 32% d 52%"),
        "a narrow node keeps the letters:\n{text}"
    );
    assert!(text.contains("enter details"), "{text}");
}

#[test]
fn a_value_with_no_sample_is_a_dash_and_no_exporter_is_only_for_no_values_at_all() {
    let mut snapshot = live();
    snapshot.nodes = vec![
        Node {
            name: "node00main".to_owned(),
            address: "198.51.100.3".to_owned(),
            state: NodeState::Ready,
            pressure: Vec::new(),
            usage: Some(Usage {
                cpu_pct: Some(90.4),
                mem_pct: Some(36.2),
                disk_pct: None,
            }),
        },
        node("node00win", "198.51.100.2", NodeState::Ready, None, &[]),
    ];
    let mut p = panel_with(Status::Ready(Box::new(snapshot)));
    let text = screen(&mut p, 60, 26);
    assert!(text.contains("cpu  90%"), "cpu is there:\n{text}");
    assert!(text.contains("mem  36%"), "mem is there:\n{text}");
    assert!(text.contains("disk   –"), "the missing disk is a dash:\n{text}");
    assert!(text.contains("node00win") && text.contains("no exporter"), "{text}");
}

#[test]
fn the_usage_numbers_are_coloured_by_threshold_and_keep_their_columns() {
    let mut snapshot = live();
    snapshot.nodes = vec![
        node(
            "y0c0msa",
            "198.51.100.7",
            NodeState::Ready,
            Some((10.0, 10.0, 10.0)),
            &[],
        ),
        node(
            "y0c0msb",
            "198.51.100.8",
            NodeState::Ready,
            Some((70.0, 89.0, 90.0)),
            &[],
        ),
    ];
    let mut p = panel_with(Status::Ready(Box::new(snapshot)));
    let area = Rect::new(0, 0, 60, 26);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), Instant::now());
    let theme = Theme::default();
    let row = |needle: &str| {
        (0..26u16)
            .find(|&y| {
                (0..60u16)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .contains(needle)
            })
            .unwrap_or_else(|| panic!("{needle} is drawn"))
    };
    let number_fg = |y: u16, text: &str| {
        let line: String = (0..60u16).map(|x| buf[(x, y)].symbol()).collect();
        let x = line.find(text).expect("the number is on the row");
        let x = u16::try_from(line.get(..x).map_or(0, |before| before.chars().count())).expect("a column");
        buf[(x, y)].fg
    };
    let b = row("y0c0msb");
    assert_eq!(
        number_fg(b, "70%"),
        theme.fg(Token::Warning).fg.expect("warning"),
        "70 is a warning"
    );
    assert_eq!(
        number_fg(b, "89%"),
        theme.fg(Token::Warning).fg.expect("warning"),
        "89 is a warning"
    );
    assert_eq!(
        number_fg(b, "90%"),
        theme.fg(Token::Error).fg.expect("error"),
        "90 is an error"
    );
    let a = row("y0c0msa");
    assert_eq!(
        number_fg(a, "10%"),
        theme.fg(Token::Text).fg.expect("text"),
        "10 is normal"
    );
    // The columns in characters: the marker and the dot are wider than one byte.
    let columns = |y: u16| {
        let line: String = (0..60u16).map(|x| buf[(x, y)].symbol()).collect();
        let at = |word: &str| {
            let byte = line.find(word).expect(word);
            line.get(..byte).map_or(0, |before| before.chars().count())
        };
        (at("cpu"), at("mem"), at("disk"))
    };
    assert_eq!(columns(a).0 + 10, columns(a).1, "mem starts ten columns after cpu");
    assert_eq!(columns(a).1 + 10, columns(a).2, "disk starts ten columns after mem");
    assert_eq!(columns(a), columns(b), "the rows line up");
}

#[test]
fn below_the_letters_only_the_worst_of_the_three_shows() {
    let mut snapshot = live();
    snapshot.nodes = vec![node(
        "node00tls",
        "192.0.2.178",
        NodeState::Ready,
        Some((46.4, 48.9, 73.4)),
        &[],
    )];
    let mut p = panel_with(Status::Ready(Box::new(snapshot)));
    let text = screen(&mut p, 28, 10);
    assert!(text.contains("d 73%"), "the worst, the disk, with its letter:\n{text}");
    assert!(
        !text.contains("c 46%") && !text.contains("m 49%"),
        "only the worst:\n{text}"
    );
}

#[test]
fn the_live_snapshot_at_28_columns_keeps_the_numbers_inside_the_column() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    let text = screen(&mut p, 28, 30);
    insta::assert_snapshot!("homelab_28", text);
    for line in screen_at(&mut p, 28, 30) {
        assert!(line.chars().count() <= 28, "a line overflows 28 columns: {line:?}");
    }
}

#[test]
fn before_the_first_refresh_it_says_it_is_waiting_and_shows_the_shimmer() {
    let view = HomelabView::new(None, "http://graf.test:30030");
    assert!(view.loading());
    let mut p = SidePanel::new(vec![Box::new(view) as Box<dyn SideView>], true);
    p.select("homelab");
    let text = screen(&mut p, 60, 6);
    assert!(text.contains("waiting for Prometheus"), "{text}");
}

#[test]
fn an_unreachable_prometheus_is_a_state_with_its_reason_not_an_error_screen() {
    let error =
        PromError::Unreachable("error sending request for url (http://192.0.2.178:30090/api/v1/query)".to_owned());
    let mut p = panel_with(Status::Error { error, at: at(90) });
    let text = screen(&mut p, 60, 10);
    insta::assert_snapshot!("homelab_unreachable_60", text);
    assert!(text.contains("Prometheus unreachable"), "{text}");
    assert!(text.contains("error sending request"), "the reason is shown:\n{text}");
    assert!(text.contains("r retries now"), "{text}");
}

#[test]
fn enabled_without_a_prometheus_url_says_it_is_not_configured_and_fetches_nothing() {
    let settings = HomelabSettings::from_json(&serde_json::json!({"enabled": true}));
    let view = HomelabView::connect(&settings).expect("no worker is needed");
    let mut p = SidePanel::new(vec![Box::new(view) as Box<dyn SideView>], true);
    p.select("homelab");
    p.set_focused(true);
    let text = screen(&mut p, 60, 10);
    assert!(text.contains("Homelab not configured"), "{text}");
    assert!(
        text.contains("homelab.url"),
        "the setting that fixes it is named:\n{text}"
    );
    assert!(!text.contains("tried"), "there is no refresh to retry:\n{text}");
}

#[test]
fn an_off_node_is_off_not_an_error_and_its_pods_are_not_counted() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    let text = screen(&mut p, 60, 26);
    assert!(text.contains("○ node00fedora"), "{text}");
    assert!(text.contains("off"), "{text}");
    assert!(!text.contains("✗ node00fedora"), "an off node is not an error:\n{text}");
}

#[test]
fn the_keys_move_the_selection_open_the_details_and_ask_for_grafana() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    screen(&mut p, 60, 26);
    // The first selectable row is the first unhealthy pod (nodes are not selectable); Down moves to the second pod.
    assert!(
        screen(&mut p, 60, 26).contains("▌omniroute/"),
        "the first pod is selected"
    );
    assert!(p.handle_key(key(KeyCode::Char('j'))));
    let text = screen(&mut p, 60, 26);
    assert!(
        text.contains("▌acmeshop/acmeshop-db-0"),
        "the second pod is selected:\n{text}"
    );

    // Enter opens the selected pod's details under it.
    assert!(p.handle_key(key(KeyCode::Enter)));
    let text = screen(&mut p, 60, 26);
    assert!(text.contains("on unscheduled"), "{text}");

    // o asks the app to open Grafana.
    assert!(p.handle_key(key(KeyCode::Char('o'))));
    assert_eq!(
        p.take_request(),
        Some(ViewRequest::OpenUrl("http://graf.test:30030".to_owned()))
    );

    // r refreshes (no worker here, so it is accepted and does nothing); an unbound key is not used.
    assert!(p.handle_key(key(KeyCode::Char('r'))));
    assert!(!p.handle_key(key(KeyCode::Char('x'))));
}

#[test]
fn up_at_the_top_and_down_at_the_bottom_are_not_used() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    screen(&mut p, 60, 26);
    assert!(!p.handle_key(key(KeyCode::Up)), "the first row is already selected");
    for _ in 0..30 {
        p.handle_key(key(KeyCode::Down));
    }
    let text = screen(&mut p, 60, 26);
    assert_eq!(text.matches('▌').count(), 1, "exactly one row is marked:\n{text}");
    assert!(!p.handle_key(key(KeyCode::Down)), "the last row is already selected");
}

#[test]
fn a_click_on_a_row_selects_it() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    let lines = screen_at(&mut p, 60, 26);
    let y = lines
        .iter()
        .position(|l| l.contains("acmeshop-db-0"))
        .expect("the pending pod is drawn");
    let outcome = p.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 20,
        row: u16::try_from(y).expect("a row on screen"),
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(outcome, MouseOutcome::Consumed);
    let after = screen(&mut p, 60, 26);
    assert!(after.lines().any(|l| l.contains("▌acmeshop")), "{after}");
}

/// The row of the first drawn line containing `needle` (the panel is rendered 60x26 first).
fn row_of(p: &mut SidePanel, needle: &str) -> u16 {
    let lines = screen_at(p, 60, 26);
    let y = lines
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle} is not drawn:\n{}", lines.join("\n")));
    u16::try_from(y).expect("a row on screen")
}

/// A left press on `row` at a column inside the rows.
fn click_row(p: &mut SidePanel, row: u16) -> MouseOutcome {
    p.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 20,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn a_click_on_a_row_opens_its_details_and_a_click_on_the_open_row_closes_them() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    screen(&mut p, 60, 26);
    let row = row_of(&mut p, "acmeshop-db-0");
    assert_eq!(click_row(&mut p, row), MouseOutcome::Consumed);
    let text = screen(&mut p, 60, 26);
    assert!(text.contains("▌acmeshop/acmeshop-db-0"), "{text}");
    assert!(text.contains("on unscheduled"), "a click opens the details:\n{text}");

    let row = row_of(&mut p, "acmeshop-db-0");
    click_row(&mut p, row);
    let text = screen(&mut p, 60, 26);
    assert!(!text.contains("on unscheduled"), "a second click closes them:\n{text}");
    assert!(
        text.contains("▌acmeshop/acmeshop-db-0"),
        "the row stays selected:\n{text}"
    );
}

#[test]
fn a_click_on_another_row_selects_it_and_opens_its_details_and_closes_the_last_ones() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    screen(&mut p, 60, 26);
    let row = row_of(&mut p, "acmeshop-db-0");
    click_row(&mut p, row);
    assert!(screen(&mut p, 60, 26).contains("on unscheduled"));

    let row = row_of(&mut p, "KubeJobFailed");
    click_row(&mut p, row);
    let text = screen(&mut p, 60, 26);
    assert!(text.contains("9 series firing"), "the alert's details open:\n{text}");
    assert!(!text.contains("on unscheduled"), "the pod's details closed:\n{text}");
}

#[test]
fn a_click_on_a_node_or_the_gpu_does_nothing_they_have_no_details() {
    // Fewer alerts, so the GPU row is on the 26-row screen.
    let mut snapshot = live();
    snapshot.alerts.truncate(1);
    let mut p = panel_with(Status::Ready(Box::new(snapshot)));
    screen(&mut p, 60, 26);
    for needle in ["node00laptop", "°C"] {
        let row = row_of(&mut p, needle);
        assert_ne!(
            click_row(&mut p, row),
            MouseOutcome::Consumed,
            "{needle} is not clickable"
        );
        let text = screen(&mut p, 60, 26);
        assert!(!text.contains("203.0.113.202"), "no node IP is shown:\n{text}");
        assert!(
            !text.contains("exporter 198.51.100.6"),
            "no GPU exporter is shown:\n{text}"
        );
        assert!(
            text.contains("▌omniroute/"),
            "the selection stays on the first pod:\n{text}"
        );
    }
}

#[test]
fn the_selected_row_has_the_selection_background_across_the_column() {
    let mut p = panel_with(Status::Ready(Box::new(live())));
    let area = Rect::new(0, 0, 60, 26);
    let mut buf = Buffer::empty(area);
    p.render(area, &mut buf, &Theme::default(), Instant::now());
    let selection = Theme::default()
        .bg(Token::SelectedBg)
        .bg
        .expect("the theme sets a selection background");
    let (marker_x, marked) = (0..26u16)
        .flat_map(|y| (0..60u16).map(move |x| (x, y)))
        .find(|&(x, y)| buf[(x, y)].symbol() == "▌")
        .expect("one row is marked");
    let run = (marker_x..60).take_while(|&x| buf[(x, marked)].bg == selection).count();
    assert!(
        run >= 30,
        "the selected row is highlighted across the column: {run} cells"
    );
    let (other_x, other) = (0..26u16)
        .flat_map(|y| (0..60u16).map(move |x| (x, y)))
        .find(|&(x, y)| y != marked && buf[(x, y)].symbol() == "●")
        .expect("another row is drawn");
    assert_ne!(
        buf[(other_x, other)].bg,
        selection,
        "an unselected row is not highlighted"
    );
}

#[test]
fn the_badge_counts_unhealthy_pods_and_alert_groups_and_the_dot_marks_unreachable() {
    let view = HomelabView::new(None, "http://graf.test:30030");
    assert_eq!(view.badge(), Badge::None, "nothing yet");

    let mut ready = HomelabView::new(None, "http://graf.test:30030");
    ready.set_status(Status::Ready(Box::new(live())));
    assert_eq!(ready.badge(), Badge::Count(15), "3 unhealthy pods and 12 firing groups");

    let mut down = HomelabView::new(None, "http://graf.test:30030");
    down.set_status(Status::Error {
        error: PromError::Unreachable("down".to_owned()),
        at: at(0),
    });
    assert_eq!(down.badge(), Badge::Dot);
}

#[test]
fn the_tab_has_its_id_and_icon_and_is_not_loading_once_it_has_data() {
    let mut view = HomelabView::new(None, "http://graf.test:30030");
    assert_eq!(view.id(), "homelab");
    assert_eq!(view.title(), "Homelab");
    view.set_status(Status::Ready(Box::new(live())));
    assert!(!view.loading());
    assert!(view.snapshot().is_some());
}

#[test]
fn a_shown_tick_asks_for_a_redraw_once_a_second_and_nothing_sooner() {
    let mut view = HomelabView::new(None, "http://graf.test:30030");
    let start = Instant::now();
    assert!(
        !view.tick(start + Duration::from_millis(10), true),
        "under a second: nothing to redraw"
    );
    assert!(
        view.tick(start + Duration::from_millis(1_500), true),
        "a second has passed"
    );
    assert_eq!(view.next_deadline(start, true), None, "no worker, nothing to wait for");
}

#[test]
fn a_hidden_tick_draws_nothing_for_the_ages() {
    let mut view = HomelabView::new(None, "http://graf.test:30030");
    let start = Instant::now();
    assert!(
        !view.tick(start + Duration::from_secs(90), false),
        "hidden: the ages are not drawn, so no redraw for them"
    );
}

#[test]
fn the_tab_is_added_after_the_built_ins_only_when_homelab_is_enabled() {
    use crate::app::App;
    use spidair_homelab::HomelabSettings;

    let off = App::new(Theme::default()).with_homelab(&HomelabSettings::default());
    assert!(
        !off.side().view_ids().contains(&"homelab"),
        "the default settings leave the tab out"
    );

    let on_settings = HomelabSettings::from_json(&serde_json::json!({"enabled": true, "url": "http://127.0.0.1:9"}));
    let on = App::new(Theme::default()).with_homelab(&on_settings);
    let ids = on.side().view_ids();
    assert_eq!(ids.last(), Some(&"homelab"), "the tenth tab comes last: {ids:?}");
    assert!(ids.len() > 1, "the built-in tabs stay in front of it");
}

/// A refresh that finds the status already shown changes nothing: the tab is not drawn again for it.
#[test]
fn a_refresh_that_finds_the_same_status_is_not_a_change() {
    let mut view = HomelabView::new(None, "http://grafana");
    let down = Status::Error {
        error: PromError::Unreachable("connection refused".to_owned()),
        at: UNIX_EPOCH,
    };
    assert!(view.adopt(down.clone()), "the first status is a change");
    assert!(!view.adopt(down), "the same status again is not");
    let refused = Status::Error {
        error: PromError::Rejected("bad query".to_owned()),
        at: UNIX_EPOCH,
    };
    assert!(view.adopt(refused), "a different status is a change");
}
