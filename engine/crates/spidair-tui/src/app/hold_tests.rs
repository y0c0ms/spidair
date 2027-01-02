use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, StopReason};

use crate::app::{App, AppCommand, UiRequest};
use crate::boot::glyph::GlyphTier;
use crate::keys::Keymap;
use crate::prompt_frame::icons::IconMode;
use crate::theme::Theme;
use crate::voice::VoiceCommand;
use crate::voice::hold::{Ask, News, Report, Trouble};
use crate::voice::hold_render::glyph;
use crate::voice::strip::SpeechEvent;

struct Test {
    app: App,
    now: Instant,
    id: u32,
}

impl Test {
    fn new() -> Self {
        let mut t = Self {
            app: App::new(Theme::default()),
            now: Instant::now(),
            id: 0,
        };
        t.ui(UiRequest::HoldReady(true));
        t
    }

    fn ui(&mut self, request: UiRequest) {
        self.app.handle_ui(request, self.now);
    }

    fn news(&mut self, news: News) {
        self.ui(UiRequest::Hold(Report { id: self.id, news }));
    }

    fn key(&mut self, code: KeyCode, kind: KeyEventKind) -> Option<Ask> {
        let key = KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind);
        self.event(Event::Key(key))
    }

    fn event(&mut self, event: Event) -> Option<Ask> {
        match self.app.handle_terminal(event, self.now) {
            Some(AppCommand::Voice(VoiceCommand::Hold(ask))) => {
                if let Ask::Start(id) = ask {
                    self.id = id;
                }
                Some(ask)
            }
            other => {
                assert_eq!(other, None);
                None
            }
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, (column, row): (u16, u16)) -> Option<Ask> {
        self.event(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }))
    }

    /// Holds F8 until it has recorded for two seconds.
    fn records(&mut self) {
        assert!(self.key(KeyCode::F(8), KeyEventKind::Press).is_some());
        self.news(News::Level { level: 60, ms: 2100 });
        self.now += Duration::from_secs(2);
    }

    fn screen(&mut self, width: u16, height: u16) -> Vec<String> {
        let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
        term.draw(|frame| self.app.draw(frame)).expect("draw");
        let buf = term.backend().buffer().clone();
        (0..height)
            .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect()
    }

    fn cell(&mut self, needle: &str) -> (u16, u16) {
        let rows = self.screen(100, 30);
        rows.iter()
            .enumerate()
            .find_map(|(y, row)| {
                let x = row.split_once(needle)?.0.chars().count();
                Some((u16::try_from(x).ok()?, u16::try_from(y).ok()?))
            })
            .unwrap_or_else(|| panic!("{needle} is not on screen:\n{}", rows.join("\n")))
    }
}

const LEFT: MouseButton = MouseButton::Left;

/// An answer longer than the screen.
fn long_answer() -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::text(vec!["a line of the answer"; 80].join("\n\n"))],
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        })),
    }
}

#[test]
fn hold_f8_speak_let_go_and_the_words_stand_at_the_cursor() {
    let mut t = Test::new();
    t.event(Event::Paste("fix this".into()));
    for _ in 0..5 {
        t.key(KeyCode::Left, KeyEventKind::Press);
    }
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Press), Some(Ask::Start(1)));
    let sign = t.screen(100, 30).join("\n");
    assert!(sign.contains("Opening the microphone"), "{sign}");
    t.news(News::Level { level: 60, ms: 3200 });
    t.now += Duration::from_secs(3);
    let sign = t.screen(100, 30).join("\n");
    assert!(
        sign.contains("Listening  0:03") && sign.contains("Speak now."),
        "{sign}"
    );
    t.news(News::Live("the pods".into()));
    assert!(t.screen(100, 30).join("\n").contains("  the pods"));
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Release), Some(Ask::Finish));
    assert!(t.screen(100, 30).join("\n").contains("Turning it into text"));
    t.news(News::Done("in the pods".into()));
    assert_eq!(t.app.editor.text(), "fix [TRANSCRIBED] in the pods this");
    assert!(!t.screen(100, 30).join("\n").contains("Turning"), "the sign is gone");
    t.key(KeyCode::Char('!'), KeyEventKind::Press);
    assert_eq!(
        t.app.editor.text(),
        "fix [TRANSCRIBED] in the pods! this",
        "the user goes on there"
    );
}

#[test]
fn the_sign_says_let_go_only_where_the_terminal_says_when() {
    let mut t = Test::new();
    t.records();
    let sign = t.screen(100, 30).join("\n");
    assert!(
        sign.contains("Let go of F8 to finish (tapped: press again) · esc drops it"),
        "{sign}"
    );
    t.key(KeyCode::Char('x'), KeyEventKind::Release);
    let sign = t.screen(100, 30).join("\n");
    assert!(sign.contains("Let go of F8 to finish · esc throws it away"), "{sign}");
    let narrow = t.screen(60, 24).join("\n");
    assert!(narrow.contains("▅  let go: finish · esc: drop"), "{narrow}");
    let phone = t.screen(44, 24).join("\n");
    assert!(
        phone.contains("Listening") && phone.contains("  let go: finish · esc: drop"),
        "{phone}"
    );
}

/// The rows of the prompt's frame: its upper edge and the first one with text. The lower edge is the last of the screen that
/// starts with its corner.
fn frame_rows(screen: &[String]) -> (String, String) {
    let last = |rows: &[String], corner| rows.iter().rposition(|row: &String| row.starts_with([corner, '+']));
    let upper = last(screen, '╰').and_then(|lower| last(&screen[..lower], '╭'));
    let upper = upper.unwrap_or_else(|| panic!("no frame:\n{}", screen.join("\n")));
    (screen[upper].clone(), screen[upper + 1].clone())
}

#[test]
fn the_button_stands_on_the_frame_with_its_key_and_is_held_with_the_mouse() {
    let mut t = Test::new();
    t.app = std::mem::replace(&mut t.app, App::new(Theme::default())).with_voice_configured(true);
    let mic = glyph(t.app.glyph_tier);
    let (edge, line) = frame_rows(&t.screen(100, 30));
    assert!(
        edge.trim_end().ends_with(&format!("── {mic} hold F8 to speak ─╮")),
        "{edge}"
    );
    assert!(
        line.contains('\u{F147D}') && !line.contains(mic),
        "one button on the right: {line}"
    );
    let at = t.cell(mic);
    for beside in [(at.0 - 4, at.1), (at.0, at.1 - 1)] {
        assert_eq!(t.mouse(MouseEventKind::Down(LEFT), beside), None, "beside it");
        t.mouse(MouseEventKind::Up(LEFT), beside);
    }
    assert_eq!(t.mouse(MouseEventKind::Down(LEFT), at), Some(Ask::Start(1)));
    t.news(News::Level { level: 60, ms: 32 });
    t.now += Duration::from_secs(1);
    assert_eq!(t.mouse(MouseEventKind::Drag(LEFT), at), None);
    assert!(t.screen(100, 30).join("\n").contains("Let go of the button to finish"));
    assert_eq!(t.mouse(MouseEventKind::Up(LEFT), at), Some(Ask::Finish));
    t.news(News::Done("hello".into()));
    assert_eq!(t.app.editor.text(), "[TRANSCRIBED] hello");
    let words = (at.0 + 10, at.1);
    assert_eq!(
        t.mouse(MouseEventKind::Down(LEFT), words),
        Some(Ask::Start(2)),
        "its words too"
    );
    t.news(News::Level { level: 60, ms: 32 });
    t.now += Duration::from_secs(1);
    assert_eq!(
        t.mouse(MouseEventKind::Drag(LEFT), (10, 10)),
        Some(Ask::Finish),
        "slid away"
    );
    assert_eq!(t.mouse(MouseEventKind::Up(LEFT), (10, 10)), None);
}

#[test]
fn a_narrow_frame_keeps_the_microphone_alone_in_every_icon_set() {
    for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
        let mut t = Test::new();
        t.ui(UiRequest::SetIconMode(mode));
        let tier = t.app.glyph_tier;
        t.app.footer.data.model = Some("a-model-with-a-long-name-5-5".into());
        t.app.footer.data.cwd = "~/src/a-folder-with-a-long-name/and-another".into();
        t.app.footer.data.cost = 12.345;
        let mic = format!(" {} ", glyph(tier));
        for width in 40..140 {
            let (edge, line) = frame_rows(&t.screen(width, 30));
            assert_eq!(edge.matches(&mic).count(), 1, "{tier:?} {width}: {edge}");
            assert!(!line.contains(&mic), "{tier:?} {width}: {line}");
            let rule = if tier == GlyphTier::Ascii { "-" } else { "─" };
            assert!(
                edge.contains(&format!("{rule}{mic}")),
                "it stands on the rule: {tier:?} {width}: {edge}"
            );
            assert_eq!(edge.trim_end().chars().count(), usize::from(width), "{edge}");
        }
        let wide = frame_rows(&t.screen(140, 30)).0;
        assert!(wide.contains(&format!("{mic}hold F8 to speak ")), "{tier:?}: {wide}");
    }
}

#[test]
fn while_the_side_panel_has_the_keys_the_button_names_no_key() {
    let mut t = Test::new();
    t.app.side.set_focused(true);
    let screen = t.screen(120, 30).join("\n");
    assert!(!screen.contains("hold F8"), "{screen}");
    assert!(screen.contains(glyph(t.app.glyph_tier)), "{screen}");
}

#[test]
fn undo_takes_the_whole_insertion_back_and_only_it() {
    let undo = Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
    let mut t = Test::new();
    for c in "fix".chars() {
        t.key(KeyCode::Char(c), KeyEventKind::Press);
    }
    t.records();
    t.news(News::Live("the tests".into()));
    assert_eq!(t.app.editor.text(), "fix", "the live words stay above");
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Release), Some(Ask::Finish));
    t.news(News::Done("the tests on Windows".into()));
    for c in "now".chars() {
        t.key(KeyCode::Char(c), KeyEventKind::Press);
    }
    assert_eq!(t.app.editor.text(), "fix [TRANSCRIBED] the tests on Windowsnow");
    t.event(undo.clone());
    assert_eq!(
        t.app.editor.text(),
        "fix [TRANSCRIBED] the tests on Windows",
        "what was typed after it"
    );
    t.event(undo);
    assert_eq!(t.app.editor.text(), "fix");
}

#[test]
fn esc_throws_it_away_and_goes_no_further() {
    let mut t = Test::new();
    t.event(Event::Paste("draft".into()));
    t.records();
    assert_eq!(t.key(KeyCode::Esc, KeyEventKind::Press), Some(Ask::Cancel));
    t.news(News::Done("late".into()));
    assert_eq!(t.app.editor.text(), "draft");
    assert_eq!(t.app.voice.hold.deadline(), None);
}

#[test]
fn leaving_the_window_ends_it_and_the_focus_is_reported_only_meanwhile() {
    let mut t = Test::new();
    let _ = t.app.take_terminal_bytes();
    t.records();
    assert_eq!(t.app.take_terminal_bytes(), b"\x1b[?1004h");
    assert_eq!(t.event(Event::FocusGained), None);
    assert_eq!(t.event(Event::FocusLost), Some(Ask::Finish));
    assert_eq!(t.app.take_terminal_bytes(), b"\x1b[?1004l");
    t.news(News::Done("half".into()));
    assert!(t.app.editor.text().contains("half"));
    assert!(t.screen(100, 30).join("\n").contains("You left the window"));
    t.key(KeyCode::Char('x'), KeyEventKind::Press);
    assert!(
        !t.screen(100, 30).join("\n").contains("You left the window"),
        "until the next key"
    );
    // One that ends by itself switches it off too.
    t.now += Duration::from_secs(5);
    t.records();
    t.app.take_terminal_bytes();
    t.news(News::Nothing(Trouble::NoMicrophone));
    assert_eq!(t.app.take_terminal_bytes(), b"\x1b[?1004l");
}

#[test]
fn the_key_waits_while_something_else_has_the_keys_and_can_be_another_one() {
    let mut t = Test::new();
    t.app
        .set_keybindings(Keymap::from_json(r#"{"app.voice.hold": "f9"}"#), t.now);
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Press), None);
    t.app.side.set_focused(true);
    assert_eq!(t.key(KeyCode::F(9), KeyEventKind::Press), None);
    t.app.side.set_focused(false);
    assert_eq!(t.key(KeyCode::F(9), KeyEventKind::Press), Some(Ask::Start(1)));
    t.news(News::Level { level: 1, ms: 32 });
    assert!(t.screen(100, 30).join("\n").contains("Let go of F9 to finish"));
}

#[test]
fn unused_it_shows_only_its_button_and_asks_for_no_wake_up() {
    let mut without = Test::new();
    without.ui(UiRequest::HoldReady(false));
    let mic = glyph(without.app.glyph_tier);
    assert!(
        !without.screen(100, 30).join("\n").contains(mic),
        "no speech server, no button"
    );
    let mut t = Test::new();
    assert!(t.screen(100, 30).join("\n").contains(mic));
    assert!(
        !t.screen(39, 30).join("\n").contains(mic),
        "a narrow prompt keeps its columns"
    );
    assert_eq!(t.app.voice.hold.deadline(), None);
    assert_eq!(t.app.voice_height(100, 30), 0);
}

#[test]
fn a_held_key_in_a_terminal_without_releases_ends_by_the_clock() {
    let mut t = Test::new();
    t.records();
    for _ in 0..5 {
        t.now += Duration::from_millis(40);
        assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Press), None);
    }
    let due = t
        .app
        .next_deadline(t.now)
        .expect("the end of the repeats is waited for");
    assert!(due <= t.now + Duration::from_millis(700));
    t.app.take_outbox();
    t.app.tick(t.now + Duration::from_millis(700));
    assert_eq!(
        t.app.take_outbox(),
        [AppCommand::Voice(VoiceCommand::Hold(Ask::Finish))]
    );
}

#[test]
fn with_voice_on_the_words_go_into_the_prompt_too_and_are_not_sent() {
    let mut t = Test::new();
    t.ui(UiRequest::Voice(SpeechEvent::Power(true)));
    t.ui(UiRequest::Voice(SpeechEvent::Muted(true)));
    let rows = t.app.voice_height(100, 30);
    let shown = t.screen(100, 30);
    let status = shown.iter().position(|r| r.contains("Muted")).expect("the status line");
    assert!(shown[status + 1].starts_with('╭') && !shown[status - 1].contains("Muted"));
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Press), Some(Ask::Start(1)));
    t.key(KeyCode::Char('x'), KeyEventKind::Release);
    t.news(News::Level { level: 60, ms: 1100 });
    t.news(News::Live("so far".into()));
    t.now += Duration::from_secs(1);
    let screen = t.screen(100, 30).join("\n");
    assert!(
        screen.contains("Listening  0:01") && screen.contains("Let go of F8 to finish") && screen.contains("  so far"),
        "{screen}"
    );
    assert!(
        screen.contains(" mute mic ") && !screen.contains("mic muted"),
        "it is open now: {screen}"
    );
    assert_eq!(t.app.voice_height(100, 30), rows + 1);
    let shown = t.screen(100, 30);
    let sign = shown
        .iter()
        .position(|r| r.contains("Listening  0:01"))
        .expect("the sign");
    let prompt = shown
        .iter()
        .position(|r| r.contains("hold F8 to speak"))
        .expect("the prompt");
    assert!(shown[sign + 2].starts_with('╭'), "the panel's box is right under it");
    assert!(
        shown[prompt - 1].starts_with('╰'),
        "and is whole:\n{}",
        shown.join("\n")
    );
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Release), Some(Ask::Finish));
    let after = t.screen(100, 30).join("\n");
    assert!(
        after.contains("Turning it into text") && after.contains(" unmute mic "),
        "{after}"
    );
    t.news(News::Done("check the pods".into()));
    assert_eq!(t.app.editor.text(), "[TRANSCRIBED] check the pods");
    assert_eq!(t.app.take_outbox(), [], "nothing is sent");
    assert_eq!(t.app.voice_height(100, 30), rows);
}

#[test]
fn the_plain_tiers_draw_only_what_their_fonts_have() {
    for (tier, plain) in [(GlyphTier::Unicode, false), (GlyphTier::Ascii, true)] {
        let mut t = Test::new();
        t.app.glyph_tier = tier;
        t.records();
        for row in t.screen(100, 30).iter().filter(|r| r.contains("Listening")) {
            let ok = |c: char| spidair_testkit::repertoire::in_repertoire(c);
            assert!(row.chars().all(ok), "{tier:?}: {row}");
            assert_eq!(row.is_ascii(), plain, "{row}");
        }
    }
}

#[test]
fn beside_the_hint_that_the_chat_is_scrolled_up_the_microphone_keeps_its_place() {
    for width in [60, 80, 120] {
        let mut t = Test::new();
        t.app.load_history(vec![long_answer()], t.now);
        t.screen(width, 30);
        t.key(KeyCode::PageUp, KeyEventKind::Press);
        let screen = t.screen(width, 30);
        let edge = screen.iter().find(|r| r.contains("ctrl+end")).expect("the hint");
        assert!(
            edge.contains(&format!("─ {} ", glyph(t.app.glyph_tier))),
            "{width}: {edge}"
        );
    }
}

#[test]
fn an_open_panel_or_question_takes_the_press_on_the_button() {
    use crate::commands::CommandData;
    use crate::overlay::{ModelPanel, Overlay};
    let mut t = Test::new();
    let at = t.cell(glyph(t.app.glyph_tier));
    t.app
        .open_overlay(Overlay::Model(ModelPanel::new(&CommandData::default(), "")));
    assert_eq!(t.mouse(MouseEventKind::Down(LEFT), at), None);
    let mut asked = Test::new();
    let at = asked.cell(glyph(asked.app.glyph_tier));
    asked.ui(UiRequest::Report {
        title: "Notes".into(),
        lines: vec!["one".into()],
    });
    assert_eq!(asked.mouse(MouseEventKind::Down(LEFT), at), None);
    assert!(!asked.app.voice.hold.shows());
}

#[test]
fn a_press_on_the_button_ends_the_selection_as_every_press_does() {
    let mut t = Test::new();
    t.app.load_history(vec![long_answer()], t.now);
    let at = t.cell(glyph(t.app.glyph_tier));
    let from = t.cell("a line of the answer");
    t.mouse(MouseEventKind::Down(LEFT), from);
    t.mouse(MouseEventKind::Drag(LEFT), (from.0 + 6, from.1));
    t.mouse(MouseEventKind::Up(LEFT), (from.0 + 6, from.1));
    assert!(t.app.selection.is_some());
    assert_eq!(t.mouse(MouseEventKind::Down(LEFT), at), Some(Ask::Start(1)));
    assert!(t.app.selection.is_none());
}

#[test]
fn typing_while_the_key_is_held_does_not_end_it() {
    let mut t = Test::new();
    t.key(KeyCode::Char('x'), KeyEventKind::Release);
    t.records();
    t.key(KeyCode::F(8), KeyEventKind::Repeat);
    // The keyboard repeats the other key now, and F8's release will come.
    t.key(KeyCode::Char('y'), KeyEventKind::Press);
    t.now += Duration::from_secs(60);
    t.app.tick(t.now);
    assert_eq!(t.app.take_outbox(), []);
    assert!(t.app.voice.hold.is_open());
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Release), Some(Ask::Finish));
}

#[test]
fn the_second_tap_ends_it_although_a_question_came_up_meanwhile() {
    let mut t = Test::new();
    t.records();
    t.ui(UiRequest::Report {
        title: "Notes".into(),
        lines: vec!["one".into()],
    });
    assert_eq!(t.key(KeyCode::F(8), KeyEventKind::Press), None);
    t.now += Duration::from_secs(1);
    t.app.tick(t.now);
    assert_eq!(
        t.app.take_outbox(),
        [AppCommand::Voice(VoiceCommand::Hold(Ask::Finish))]
    );
}
