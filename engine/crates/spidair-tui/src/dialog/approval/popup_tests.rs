use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use spidair_approve::AskRequest;
use spidair_approve::voice::HeardAs;

use super::*;
use crate::component::Component;
use crate::dialog::DialogOutcome;

fn request(detail: &str, offers_session: bool) -> AskRequest {
    AskRequest {
        tool: "bash".into(),
        pattern: "git".into(),
        summary: "bash".into(),
        detail: detail.into(),
        offers_session,
        deny_focused: false,
        rule: None,
    }
}

fn status(second: bool) -> VoiceStatus {
    VoiceStatus {
        two_step: true,
        second,
        phase: VoicePhase::Listening,
        heard: Some(("Accept.".into(), HeardAs::NotListening)),
        about: "Reset the repository".into(),
    }
}

fn dialog(detail: &str, offers_session: bool) -> ApprovalDialog {
    let mut dialog = ApprovalDialog::new(&request(detail, offers_session)).with_voice(true);
    dialog.set_voice_status(Some(status(true)));
    dialog
}

fn draw(dialog: &mut ApprovalDialog, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    let theme = Theme::default();
    dialog.render_popup(
        area,
        &mut buf,
        &Paint {
            theme: &theme,
            surface: None,
            ascii: false,
            held: false,
        },
    );
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect())
        .collect()
}

fn click(dialog: &mut ApprovalDialog, rows: &[String], word: &str) {
    let (row, line) = rows
        .iter()
        .enumerate()
        .find(|(_, line)| line.contains(word))
        .expect("the button is drawn");
    let column = line.split(word).next().expect("a start").chars().count();
    dialog.press(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: u16::try_from(column).expect("fits"),
            row: u16::try_from(row).expect("fits"),
            modifiers: KeyModifiers::NONE,
        },
        false,
    );
}

#[test]
fn the_popup_is_centred_and_shows_steps_words_command_time_and_buttons() {
    let mut dialog = dialog("git reset --hard", false);
    let rows = draw(&mut dialog, 120, 40);
    let shown = rows.join("\n");
    for part in [
        "Voice approval",
        "1 First accept · done",
        "2 Second accept · now",
        r#"Say "accept" again to run it"#,
        "Listening",
        "not taken, said before it was listening.",
        "Command",
        "git reset --hard",
        "Reset the repository",
        "Reject esc",
        "Accept a",
    ] {
        assert!(shown.contains(part), "{part}:\n{shown}");
    }
    let top = rows.iter().position(|row| row.contains('╭')).expect("a border");
    let bottom = rows.iter().position(|row| row.contains('╰')).expect("a border");
    assert!(top > 3 && 39 - bottom >= top - 1, "centred: {top} {bottom}");
    assert_eq!(rows[top].chars().position(|c| c == '╭'), Some((120 - 84) / 2));
}

#[test]
fn a_small_screen_keeps_the_command_the_words_and_the_buttons() {
    let long = (0..30).map(|n| format!("rm file{n}")).collect::<Vec<_>>().join("\n");
    let mut dialog = dialog(&long, true);
    assert!(!dialog.pops_up(Rect::new(0, 0, 29, 24)) && !dialog.pops_up(Rect::new(0, 0, 80, 9)));
    for (width, height) in [(30, 10), (40, 14), (80, 24)] {
        let shown = draw(&mut dialog, width, height).join("\n");
        for part in ["again", "rm file0", "PgDn", "Reject", "Accept"] {
            assert!(shown.contains(part), "{width}x{height} {part}:\n{shown}");
        }
    }
    let paged = dialog.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(paged, crate::component::Handled::Consumed);
    assert!(!draw(&mut dialog, 80, 24).join("\n").contains("rm file0\u{20}"));
}

#[test]
fn a_click_on_a_popup_button_answers() {
    for (word, choice) in [("Accept a", 0), ("Session s", 1), ("Reject esc", 2)] {
        let mut dialog = dialog("rm x", true);
        let rows = draw(&mut dialog, 80, 24);
        click(&mut dialog, &rows, word);
        assert_eq!(dialog.outcome(), Some(DialogOutcome::Selected(choice)), "{word}");
    }
}

#[test]
fn in_the_popup_a_accepts_once_and_s_is_for_the_session() {
    for (key, choice) in [('a', 0), ('s', 1)] {
        let mut dialog = dialog("rm x", true);
        draw(&mut dialog, 80, 24);
        dialog.handle_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE));
        assert_eq!(dialog.outcome(), Some(DialogOutcome::Selected(choice)), "{key}");
    }
}
