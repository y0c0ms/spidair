//! The voice panel through the app, drawn on a `TestBackend` and driven by key and mouse events: layout A with the side
//! panel open (VM-90), the typed keys' owner (VM-95), the round button (VM-48), the speed button and its picker (VM-94),
//! the mute and stop controls, the failure texts (F13, F16) and the races between a key and the render.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_tui::Theme;
use spidair_tui::app::App;
use spidair_tui::voice::VoiceState;
use spidair_tui::voice::status::{HELPER_STOPPED, TRANSCRIPTION_DOWN};
use spidair_tui::voice::strip::SpeechEvent;

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;
const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;
/// The microphone of the round button (Nerd Font nf-fa-microphone, the nerd tier's glyph for voice off).
const MIC: &str = "\u{f147d}";

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), Instant::now());
}

fn click(app: &mut App, column: u16, row: u16) {
    app.handle_terminal(
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: NONE,
        }),
        Instant::now(),
    );
}

/// The buffer of a drawn frame.
fn draw(app: &mut App) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App) -> String {
    let buf = draw(app);
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first cell of `needle` on screen, as `(x, y)`.
fn find(app: &mut App, needle: &str) -> Option<(u16, u16)> {
    let buf = draw(app);
    (0..HEIGHT).find_map(|y| {
        let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
        let byte = row.find(needle)?;
        let x = u16::try_from(row[..byte].chars().count()).ok()?;
        Some((x, y))
    })
}

/// Clicks the first cell of `needle` on screen.
fn click_text(app: &mut App, needle: &str) {
    let (x, y) = find(app, needle).unwrap_or_else(|| panic!("{needle} is on screen"));
    click(app, x, y);
}

/// Voice on, through Alt+V (VM-48: nothing of voice is drawn while voice is off, so the chord is the way on).
fn voice_on(app: &mut App) {
    press(app, KeyCode::Char('v'), ALT);
    assert_eq!(app.voice().state(), VoiceState::Listening);
}

#[test]
fn the_voice_panel_is_drawn_above_the_prompt_with_the_side_panel_open() {
    // VM-90: layout A; the strip is drawn with the side panel open.
    let mut app = App::new(Theme::default());
    // The app takes the side panel's keys once it has drawn a screen.
    draw(&mut app);
    voice_on(&mut app);
    press(&mut app, KeyCode::Char('4'), ALT);
    let shown = screen(&mut app);
    assert_eq!(app.side().current_id(), Some("git"));
    assert!(
        shown.contains('┃') && shown.contains("Git"),
        "the side column is on screen:\n{shown}"
    );
    assert!(shown.contains("Listening..."), "the call row shows the state:\n{shown}");
    assert!(
        shown.contains(" mute mic ") && shown.contains(" stop speaking "),
        "the turn line has its controls:\n{shown}"
    );
    let strip_row = find(&mut app, "Listening...").expect("status on screen").1;
    let prompt_row = find(&mut app, "keys:")
        .or_else(|| find(&mut app, "> "))
        .map_or(HEIGHT, |p| p.1);
    assert!(strip_row < prompt_row, "the panel is above the prompt");
}

#[test]
fn typing_hello_goes_to_the_prompt() {
    // VM-95: with the prompt focused the strip takes no printable keys.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    for c in "hello".chars() {
        press(&mut app, KeyCode::Char(c), NONE);
    }
    assert!(screen(&mut app).contains("hello"), "the text is in the prompt");
    assert_eq!(app.voice().state(), VoiceState::Listening, "the strip took no key");
}

#[test]
fn the_round_button_is_the_voice_control_in_both_states() {
    // VM-48: the round button is at the prompt line's right end: the microphone while voice is off, the filled square
    // while it is on. A click on the square turns voice off; a click on the microphone turns it on. With the voice endpoints
    // set (`with_voice_configured`) and a prompt line of 60 columns or more, the microphone is drawn with voice off.
    let mut app = App::new(Theme::default()).with_voice_configured(true);
    assert!(
        find(&mut app, MIC).is_some(),
        "the microphone is drawn while voice is off"
    );
    assert!(find(&mut app, "■").is_none(), "no square is drawn while voice is off");
    press(&mut app, KeyCode::Char('v'), ALT);
    assert_eq!(app.voice().state(), VoiceState::Listening);
    assert!(find(&mut app, "■").is_some(), "the square is shown when voice is on");
    assert!(find(&mut app, MIC).is_none(), "no mic while voice is on");
    click_text(&mut app, "■");
    assert_eq!(app.voice().state(), VoiceState::Off);
    assert!(find(&mut app, "■").is_none(), "the square goes with voice");
    assert!(find(&mut app, MIC).is_some(), "the microphone is back");
    click_text(&mut app, MIC);
    assert_eq!(
        app.voice().state(),
        VoiceState::Listening,
        "a click on the microphone turns voice on"
    );
}

#[test]
fn the_speed_picker_opens_and_a_pick_closes_it_and_shows_the_value() {
    // VM-94: the speed button opens the picker; a pick closes it and the button shows the value.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    click_text(&mut app, "1x");
    let open = screen(&mut app);
    assert!(
        open.contains("0.75x") && open.contains("1.25x") && open.contains("2x"),
        "the picker:\n{open}"
    );
    assert!(app.voice_controls().picker_open());
    click_text(&mut app, "1.5x");
    assert!(!app.voice_controls().picker_open(), "the picker closes after a pick");
    assert_eq!(app.voice_controls().speed().label(), "1.5x");
    assert!(find(&mut app, "1.5x").is_some(), "the button shows 1.5x");
}

#[test]
fn alt_s_opens_the_speed_picker() {
    // VM-94: Alt+S opens the picker with the current value in view.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    press(&mut app, KeyCode::Char('s'), ALT);
    assert!(app.voice_controls().picker_open());
    assert!(screen(&mut app).contains("0.75x"));
}

#[test]
fn mute_and_stop_are_keys_as_well_as_buttons() {
    // VM-92, VM-97: mute mic and stop speaking by key; Muted is shown while muted.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    press(&mut app, KeyCode::Char('u'), ALT);
    assert!(screen(&mut app).contains("Muted"));
    press(&mut app, KeyCode::Char('u'), ALT);
    assert!(screen(&mut app).contains("Listening..."));
    app.voice_event(SpeechEvent::Speaking, Instant::now());
    press(&mut app, KeyCode::Char('x'), ALT);
    assert_eq!(app.voice().state(), VoiceState::Interrupted);
}

#[test]
fn transcription_down_text_is_on_the_strip() {
    // F13: the strip shows the failure text.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    app.voice_event(SpeechEvent::Notice(TRANSCRIPTION_DOWN.into()), Instant::now());
    assert!(screen(&mut app).contains("Transcription is down"));
}

#[test]
fn helper_stopped_text_is_on_the_strip_with_voice_off() {
    // F16: the helper exited; voice goes off and the strip says why.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    app.voice_event(SpeechEvent::Notice(HELPER_STOPPED.into()), Instant::now());
    app.voice_event(SpeechEvent::Power(false), Instant::now());
    assert!(screen(&mut app).contains(HELPER_STOPPED));
}

#[test]
fn speech_events_while_the_picker_is_open_keep_it_open_and_show_at_render() {
    // Race: a state change between the key press and its render.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    press(&mut app, KeyCode::Char('s'), ALT);
    app.voice_event(SpeechEvent::Muted(true), Instant::now());
    let shown = screen(&mut app);
    assert!(app.voice_controls().picker_open(), "the picker stays open");
    assert!(
        shown.contains("Muted") && shown.contains("0.75x"),
        "both are drawn:\n{shown}"
    );
}

#[test]
fn esc_closes_the_picker_and_gives_the_keys_back_to_the_prompt() {
    // VM-95: Esc returns focus to the prompt; the strip's picker closes with it.
    let mut app = App::new(Theme::default());
    voice_on(&mut app);
    press(&mut app, KeyCode::Char('s'), ALT);
    press(&mut app, KeyCode::Esc, NONE);
    assert!(!app.voice_controls().picker_open());
    for c in "zoq".chars() {
        press(&mut app, KeyCode::Char(c), NONE);
    }
    assert_eq!(app.editor_mut().text(), "zoq");
}

#[test]
fn the_mic_with_voice_off_needs_the_endpoints_and_sixty_columns() {
    // VM-48: with voice off the mic is drawn only when the voice endpoints are set and the prompt line is at least 60
    // columns wide; otherwise the prompt keeps its columns and nothing of voice shows.
    let mut unset = App::new(Theme::default());
    assert!(find(&mut unset, MIC).is_none(), "no mic without the voice endpoints");
    let mut configured = App::new(Theme::default()).with_voice_configured(true);
    assert!(find(&mut configured, MIC).is_some(), "the mic with the endpoints set");
    let mut narrow = App::new(Theme::default()).with_voice_configured(true);
    let mut shown_at = |width: u16| -> String {
        let mut term = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
        term.draw(|f| narrow.draw(f)).expect("draw");
        let buf = term.backend().buffer();
        buf.content.iter().map(ratatui::buffer::Cell::symbol).collect()
    };
    assert!(!shown_at(59).contains(MIC), "no mic on a 59-column prompt line");
    assert!(shown_at(60).contains(MIC), "the mic on a 60-column prompt line");
}
