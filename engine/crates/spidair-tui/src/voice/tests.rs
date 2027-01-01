//! Unit and property tests of the voice panel's pure parts: the reducer, the status strings, the controls and the keys.
//! The screen tests are in `tests/voice_strip.rs`.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use crate::app::App;
use crate::boot::glyph::GlyphTier;
use crate::theme::{Theme, Token};

use super::controls::{Controls, Hit, SpeedSetter};
use super::keys::{self, Focus, VoiceKey};
use super::render::{self, PanelGlyphs};
use super::status::{
    HELPER_STOPPED, MIC_STOPPED, TRANSCRIPTION_DOWN, TRANSCRIPTION_WAITS, elapsed_text, remote_note_text, status_text,
};
use super::strip::{Segment, Shade, SpeechEvent, VoiceStrip};
use super::{Speed, VoiceState};

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;

/// The answer's words with their shades (the mark is its own segment).
fn shades(strip: &VoiceStrip) -> Vec<(String, Shade)> {
    strip.answer().into_iter().map(|s: Segment| (s.text, s.shade)).collect()
}

fn on(t: Instant) -> VoiceStrip {
    let mut s = VoiceStrip::new();
    s.apply(SpeechEvent::Power(true), t);
    s
}

fn ten_words() -> &'static str {
    "one two three four five six seven eight nine ten"
}

#[test]
fn status_strings_are_the_spec_strings() {
    assert_eq!(status_text(VoiceState::Listening, "", ""), "Listening...");
    assert_eq!(
        status_text(VoiceState::Heard, "check the pods", ""),
        "Heard: check the pods"
    );
    assert_eq!(status_text(VoiceState::Thinking, "", ""), "Thinking...");
    assert_eq!(
        status_text(VoiceState::Speaking, "", "Three pods are crash-looping."),
        "Speaking: Three pods are crash-looping."
    );
    assert_eq!(status_text(VoiceState::Muted, "", ""), "Muted");
    assert_eq!(status_text(VoiceState::Interrupted, "", ""), "Interrupted");
    assert_eq!(status_text(VoiceState::Off, "", ""), "Voice off");
}

#[test]
fn heard_shows_before_the_prompt_is_sent() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Heard("check the pods".into()), t);
    assert_eq!(s.state(), VoiceState::Heard);
    assert_eq!(s.status(t), "Heard: check the pods");
}

#[test]
fn status_follows_the_events() {
    let t = Instant::now();
    let mut s = VoiceStrip::new();
    assert_eq!(s.status(t), "Voice off");
    s.apply(SpeechEvent::Power(true), t);
    assert_eq!(s.status(t), "Listening...");
    s.apply(SpeechEvent::Thinking, t);
    assert_eq!(s.status(t), "Thinking...");
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced("Three pods are crash-looping.".into()), t);
    s.apply(SpeechEvent::Speaking, t);
    assert_eq!(s.status(t), "Speaking: Three pods are crash-looping.");
    s.apply(SpeechEvent::Interrupted, t);
    assert_eq!(s.status(t), "Interrupted");
    s.apply(SpeechEvent::Power(false), t);
    assert_eq!(s.status(t), "Voice off");
}

#[test]
fn speaking_status_shows_at_most_six_first_words() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced(ten_words().into()), t);
    s.apply(SpeechEvent::Speaking, t);
    assert_eq!(s.status(t), "Speaking: one two three four five six");
}

#[test]
fn muted_shows_muted_and_unmute_returns_to_listening() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Muted(true), t);
    assert_eq!(s.state(), VoiceState::Muted);
    assert_eq!(s.status(t), "Muted");
    s.apply(SpeechEvent::Muted(false), t);
    assert_eq!(s.status(t), "Listening...");
}

#[test]
fn produced_text_is_dim_before_speech() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced("one two three".into()), t);
    assert_eq!(
        shades(&s),
        vec![
            ("one".into(), Shade::Unspoken),
            ("two".into(), Shade::Unspoken),
            ("three".into(), Shade::Unspoken)
        ]
    );
}

#[test]
fn spoken_words_fill_word_by_word_in_order() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced(ten_words().into()), t);
    for _ in 0..3 {
        s.apply(SpeechEvent::WordSpoken, t);
    }
    let got = shades(&s);
    assert_eq!(got.len(), 10);
    assert!(got[..3].iter().all(|(_, sh)| *sh == Shade::Spoken));
    assert!(got[3..].iter().all(|(_, sh)| *sh == Shade::Unspoken));
    assert_eq!(got[0].0, "one");
}

#[test]
fn interruption_keeps_the_rest_dim_and_marks_it() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced(ten_words().into()), t);
    s.apply(SpeechEvent::Speaking, t);
    for _ in 0..4 {
        s.apply(SpeechEvent::WordSpoken, t);
    }
    s.apply(SpeechEvent::Interrupted, t);
    let got = shades(&s);
    assert_eq!(got.iter().filter(|(_, sh)| *sh == Shade::Spoken).count(), 4);
    assert_eq!(got.iter().filter(|(_, sh)| *sh == Shade::Unspoken).count(), 6);
    assert_eq!(got.last(), Some(&("(interrupted)".to_owned(), Shade::Mark)));
    assert_eq!(s.status(t), "Interrupted");
}

#[test]
fn interrupted_mark_is_shown_once_and_speech_does_not_resume() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced(ten_words().into()), t);
    s.apply(SpeechEvent::WordSpoken, t);
    s.apply(SpeechEvent::Interrupted, t);
    s.apply(SpeechEvent::Interrupted, t);
    s.apply(SpeechEvent::WordSpoken, t);
    s.apply(SpeechEvent::WordSpoken, t);
    let got = shades(&s);
    assert_eq!(got.iter().filter(|(_, sh)| *sh == Shade::Mark).count(), 1);
    assert_eq!(got.iter().filter(|(_, sh)| *sh == Shade::Spoken).count(), 1);
}

#[test]
fn last_answer_stays_in_its_final_state_until_new_audio() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced("one two".into()), t);
    s.apply(SpeechEvent::Speaking, t);
    s.apply(SpeechEvent::WordSpoken, t);
    s.apply(SpeechEvent::WordSpoken, t);
    s.apply(SpeechEvent::SpeechDone, t);
    let before = shades(&s);
    assert_eq!(
        before,
        vec![("one".into(), Shade::Spoken), ("two".into(), Shade::Spoken)]
    );
    let later = t + Duration::from_secs(600);
    assert_eq!(s.status(later), "Listening...");
    s.apply(SpeechEvent::Heard("and then".into()), later);
    s.apply(SpeechEvent::Thinking, later);
    assert_eq!(shades(&s), before, "the next words alone leave the answer");
    s.apply(SpeechEvent::NewAnswer, later);
    assert!(s.answer().is_empty(), "new audio replaces the last answer");
}

#[test]
fn live_line_is_partial_then_final_until_the_next_utterance() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Partial("check the".into()), t);
    assert_eq!(s.live_line(t).as_deref(), Some("check the"));
    s.apply(SpeechEvent::Heard("check the pods".into()), t);
    assert_eq!(
        s.live_line(t + Duration::from_millis(1900)).as_deref(),
        Some("check the pods")
    );
    assert_eq!(
        s.live_line(t + Duration::from_millis(2100)).as_deref(),
        Some("check the pods"),
        "the heard line stays until the next utterance (operator, 2026-12-21)"
    );
    assert_eq!(
        s.live_line(t + Duration::from_secs(3600)).as_deref(),
        Some("check the pods")
    );
}

#[test]
fn transcription_down_text_is_on_the_strip() {
    // F13: the endpoint refused; the strip shows the failure text.
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Notice(TRANSCRIPTION_DOWN.into()), t);
    assert_eq!(
        s.live_line(t).as_deref(),
        Some("Transcription is down: check voice.sttUrl")
    );
    assert!(!s.deaf(), "found at the start: what is said is still heard");
    s.apply(SpeechEvent::Recovered, t);
    assert!(!s.has_notice(), "the service answers again");
}

/// On a narrow screen the clock lost its last digit: "00:3" for 34 seconds.
#[test]
fn the_clock_is_shown_whole_or_not_at_all() {
    let now = Instant::now();
    let s = call_since(now);
    let controls = Controls::new();
    let mut widths = Vec::new();
    for width in 30..=80 {
        let view = render::View {
            strip: &s,
            controls: &controls,
            glyphs: PanelGlyphs::of(GlyphTier::Nerd),
            now,
        };
        let area = Rect::new(0, 0, width, 5);
        let mut buf = Buffer::empty(area);
        render::paint(area, &mut buf, &Theme::default(), view);
        let line: String = (0..width).map(|x| buf[(x, 2)].symbol()).collect();
        assert_eq!(line.contains("00:42"), line.contains(':'), "{width}: {line}");
        if line.contains("00:42") {
            widths.push(width);
        }
    }
    // "you · mic open", two spaces and the clock, one space, the controls, the edges and the padding.
    assert_eq!(widths.first(), Some(&(14 + 7 + 1 + 12 + 4)), "as soon as there is room");
}

/// The panel said "mic open" and "Listening..." while nothing was heard.
#[test]
fn the_panel_says_that_it_does_not_listen_until_what_failed_works_again() {
    let t = Instant::now();
    let mut s = on(t);
    for text in [TRANSCRIPTION_WAITS, MIC_STOPPED] {
        assert!(text.len() <= 54, "{text} is whole on a screen of 60 columns");
        s.apply(SpeechEvent::NotHearing(text.into()), t);
        let shown = panel_text(&s, false, t);
        assert!(shown.contains(text) && shown.contains("not heard"), "{shown}");
        assert!(shown.contains("You can type") && !shown.contains("mic open"), "{shown}");
        // The last words may still come: they take the notice's place, and the mic is as it was.
        s.apply(SpeechEvent::Heard("check the pods".into()), t);
        assert!(panel_text(&s, false, t).contains("not heard"));
        s.apply(SpeechEvent::Thinking, t);
        s.apply(SpeechEvent::SpeechDone, t);
        s.apply(SpeechEvent::Speaking, t);
        s.apply(SpeechEvent::SpeechDone, t);
        assert_eq!(s.status(t), "Not listening");
        s.apply(SpeechEvent::Recovered, t);
        assert!(!s.deaf() && panel_text(&s, false, t).contains("mic open"));
        s.apply(SpeechEvent::Power(false), t);
        s = on(t);
    }
    s.apply(SpeechEvent::NotHearing(MIC_STOPPED.into()), t);
    s.apply(SpeechEvent::Power(true), t);
    assert!(!s.deaf(), "a new helper hears");
}

#[test]
fn helper_stopped_text_is_on_the_strip_with_voice_off() {
    // F16: the helper exited; voice goes off and the strip says so.
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Notice(HELPER_STOPPED.into()), t);
    s.apply(SpeechEvent::Power(false), t);
    assert_eq!(s.state(), VoiceState::Off);
    assert_eq!(s.live_line(t).as_deref(), Some(HELPER_STOPPED));
}

#[test]
fn remote_note_is_said_once_per_session() {
    let t = Instant::now();
    let mut s = on(t);
    assert_eq!(
        s.remote_note(Some("opencode")).as_deref(),
        Some("Your words go to opencode as text, like typing.")
    );
    assert_eq!(s.remote_note(Some("opencode")), None);
    assert_eq!(
        remote_note_text("opencode"),
        "Your words go to opencode as text, like typing."
    );
    let mut local = on(t);
    assert_eq!(local.remote_note(None), None, "a local provider is not named");
}

#[test]
fn elapsed_time_is_minutes_and_seconds() {
    assert_eq!(elapsed_text(Duration::from_secs(134)), "02:14");
    assert_eq!(elapsed_text(Duration::from_secs(3600)), "60:00");
}

#[test]
fn speed_labels_are_the_picker_values() {
    let labels: Vec<String> = Speed::PICKER.iter().map(|s| s.label()).collect();
    assert_eq!(labels, ["0.75x", "1x", "1.25x", "1.5x", "2x"]);
    assert_eq!(Speed::from_hundredths(130), None);
    assert_eq!(Speed::from_hundredths(150).map(Speed::label).as_deref(), Some("1.5x"));
}

struct Fake(Option<Speed>);

impl SpeedSetter for Fake {
    fn set_speed(&mut self, speed: Speed) {
        self.0 = Some(speed);
    }
}

#[test]
fn a_pick_closes_the_picker_and_sets_the_speed() {
    let mut c = Controls::new();
    let mut fake = Fake(None);
    c.open_picker();
    assert!(c.picker_open());
    c.pick(Speed::from_hundredths(150).expect("1.5x"), &mut fake);
    assert!(!c.picker_open(), "the picker closes after a pick");
    assert_eq!(c.speed().label(), "1.5x");
    assert_eq!(fake.0.map(Speed::label).as_deref(), Some("1.5x"));
}

#[test]
fn alt_s_toggles_the_picker() {
    let t = Instant::now();
    let mut app = App::new(Theme::default());
    app.voice_event(SpeechEvent::Power(true), t);
    let alt_s = KeyEvent::new(KeyCode::Char('s'), ALT);
    assert_eq!(keys::voice_key(alt_s), Some(VoiceKey::Speed));
    app.handle_terminal(Event::Key(alt_s), t);
    assert!(app.voice_controls().picker_open());
    app.handle_terminal(Event::Key(alt_s), t);
    assert!(!app.voice_controls().picker_open());
}

#[test]
fn round_button_glyph_is_the_mic_off_and_the_square_on() {
    // VM-48: the microphone (Nerd Font nf-fa-microphone) when voice is off, the square end icon when on.
    assert_eq!(render::round_glyph(false), "\u{f147d}");
    assert_eq!(render::round_glyph(true), "■");
}

/// The screen rows of the panel as drawn at 80 columns, under three rows of transcript (so the picker has rows above
/// the box, as it has in the app).
const SCREEN_WIDTH: u16 = 80;

fn panel_screen(strip: &VoiceStrip, picker: bool, now: Instant) -> (Buffer, Vec<(Rect, Hit)>) {
    let mut controls = Controls::new();
    if picker {
        controls.open_picker();
    }
    panel_at(strip, &controls, now, SCREEN_WIDTH, GlyphTier::Nerd)
}

/// The panel drawn `width` columns wide with `tier`'s glyphs, and its hit areas.
fn panel_at(
    strip: &VoiceStrip,
    controls: &Controls,
    now: Instant,
    width: u16,
    tier: GlyphTier,
) -> (Buffer, Vec<(Rect, Hit)>) {
    let view = render::View {
        strip,
        controls,
        glyphs: PanelGlyphs::of(tier),
        now,
    };
    // As tall as its text on a 30-row screen (one row for a notice with voice off).
    let rows = if strip.is_on() {
        render::panel_rows(view, &Theme::default(), width, 30)
    } else {
        render::NOTICE_ROWS
    };
    let area = Rect::new(0, 3, width, rows);
    let mut buf = Buffer::empty(Rect::new(0, 0, width, rows + 3));
    let mut hits = render::paint(area, &mut buf, &Theme::default(), view);
    if controls.picker_open() {
        let speed = hits.iter().find(|(_, h)| *h == Hit::Speed).expect("the speed button").0;
        render::paint_picker(speed, &mut buf, &Theme::default(), controls, &mut hits);
    }
    (buf, hits)
}

/// The panel as text, one line per screen row, trailing blanks trimmed.
fn panel_text(strip: &VoiceStrip, picker: bool, now: Instant) -> String {
    let (buf, _) = panel_screen(strip, picker, now);
    (0..buf.area.height)
        .map(|y| row_text(&buf, y, SCREEN_WIDTH))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Row `y` of `buf` over `width` columns, trailing blanks trimmed.
fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
    (0..width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// `now` `secs` seconds earlier, for the screen tests' events.
fn ago(now: Instant, secs: u64) -> Instant {
    now.checked_sub(Duration::from_secs(secs))
        .expect("the test clock is past the test's offsets")
}

/// The words the user says in the screen tests, and the answer the agent gives.
const USER: &str = "why are the staging pods restarting every few minutes";
const REPLY: &str = "Three pods in staging are in CrashLoopBackOff. The api pod fails its readiness probe, because the config map was renamed yesterday. I can roll the config back, or raise the probe timeout. Which do you want?";

/// Voice on since 42 seconds before `now`, so the elapsed time reads 00:42 as in the mock-up.
fn call_since(now: Instant) -> VoiceStrip {
    let mut s = VoiceStrip::new();
    s.apply(SpeechEvent::Power(true), ago(now, 42));
    s
}

/// The strip in each state of layout A, the events a second before `now` (the final transcript shows for two seconds).
fn state_strip(name: &str, now: Instant) -> VoiceStrip {
    let at = ago(now, 1);
    let mut s = call_since(now);
    match name {
        "listening" => {}
        "heard" => {
            s.apply(SpeechEvent::Partial(USER.into()), at);
            s.apply(SpeechEvent::Heard(USER.into()), at);
        }
        "thinking" => {
            s.apply(SpeechEvent::Heard(USER.into()), ago(now, 3));
            s.apply(SpeechEvent::Thinking, at);
        }
        "speaking" => {
            s.apply(SpeechEvent::Heard(USER.into()), ago(now, 20));
            s.apply(SpeechEvent::Thinking, ago(now, 19));
            s.apply(SpeechEvent::NewAnswer, ago(now, 18));
            s.apply(SpeechEvent::Produced(REPLY.into()), ago(now, 18));
            s.apply(SpeechEvent::Speaking, ago(now, 18));
            for _ in 0..9 {
                s.apply(SpeechEvent::WordSpoken, at);
            }
        }
        "muted" => s.apply(SpeechEvent::Muted(true), at),
        "notice" => s.apply(SpeechEvent::Notice(TRANSCRIPTION_DOWN.into()), at),
        other => panic!("no such state: {other}"),
    }
    s
}

#[test]
fn layout_a_off_draws_no_panel() {
    // VM-48: with voice off the panel draws nothing (the round button is on the prompt line, not here).
    let now = Instant::now();
    assert_eq!(panel_text(&VoiceStrip::new(), false, now).trim(), "");
}

#[test]
fn layout_a_listening() {
    let now = Instant::now();
    let shown = panel_text(&state_strip("listening", now), false, now);
    insta::assert_snapshot!("layout_a_listening", shown);
}

#[test]
fn layout_a_heard() {
    let now = Instant::now();
    let shown = panel_text(&state_strip("heard", now), false, now);
    insta::assert_snapshot!("layout_a_heard", shown);
}

#[test]
fn layout_a_thinking() {
    let now = Instant::now();
    let shown = panel_text(&state_strip("thinking", now), false, now);
    insta::assert_snapshot!("layout_a_thinking", shown);
}

#[test]
fn layout_a_speaking() {
    let now = Instant::now();
    let shown = panel_text(&state_strip("speaking", now), false, now);
    insta::assert_snapshot!("layout_a_speaking", shown);
}

#[test]
fn layout_a_speed_picker_over_the_box() {
    let now = Instant::now();
    let shown = panel_text(&state_strip("listening", now), true, now);
    insta::assert_snapshot!("layout_a_picker", shown);
}

#[test]
fn layout_a_muted() {
    let now = Instant::now();
    let shown = panel_text(&state_strip("muted", now), false, now);
    insta::assert_snapshot!("layout_a_muted", shown);
}

#[test]
fn layout_a_failure_notice_is_the_status_line() {
    // F13: the notice is the status line's text, in error colour, and the box shows under it.
    let now = Instant::now();
    let strip = state_strip("notice", now);
    let shown = panel_text(&strip, false, now);
    assert!(shown.contains(&format!("● {TRANSCRIPTION_DOWN}")), "{shown}");
    let (buf, _) = panel_screen(&strip, false, now);
    assert_eq!(
        buf[(1, 3)].fg,
        Theme::default().color(Token::Error),
        "the notice's dot is the error colour"
    );
}

#[test]
fn layout_a_notice_with_voice_off_is_one_row() {
    // F16: with voice off only the status line shows, the failure text and no box.
    let now = Instant::now();
    let mut strip = state_strip("notice", now);
    strip.apply(SpeechEvent::Power(false), now);
    strip.apply(SpeechEvent::Notice(HELPER_STOPPED.into()), now);
    let shown = panel_text(&strip, false, now);
    assert!(shown.contains(&format!("● {HELPER_STOPPED}")), "{shown}");
    assert!(!shown.contains('╭'), "no box with voice off:\n{shown}");
}

#[test]
fn layout_a_turn_line_names_the_turn_and_its_controls() {
    let now = Instant::now();
    let listening = row_text(
        &panel_screen(&state_strip("listening", now), false, now).0,
        5,
        SCREEN_WIDTH,
    );
    assert!(
        listening.contains("mic open") && !listening.contains("you · mic"),
        "{listening:?}"
    );
    assert!(listening.contains(" mute mic ") && listening.contains(" stop speaking ") && listening.contains(" 1x "));
    let muted = row_text(&panel_screen(&state_strip("muted", now), false, now).0, 5, SCREEN_WIDTH);
    assert!(
        muted.contains("mic muted") && muted.contains(" unmute mic "),
        "{muted:?}"
    );
    let thinking = row_text(
        &panel_screen(&state_strip("thinking", now), false, now).0,
        5,
        SCREEN_WIDTH,
    );
    assert!(thinking.contains("thinking"), "{thinking:?}");
    let speaking = row_text(
        &panel_screen(&state_strip("speaking", now), false, now).0,
        5,
        SCREEN_WIDTH,
    );
    assert!(
        speaking.contains("▁▃▅▇ speaking") && !speaking.contains("you"),
        "{speaking:?}"
    );
}

#[test]
fn layout_a_stop_speaking_is_a_control_only_while_speech_goes_on() {
    let now = Instant::now();
    let (_, listening) = panel_screen(&state_strip("listening", now), false, now);
    let (_, speaking) = panel_screen(&state_strip("speaking", now), false, now);
    assert_eq!(
        listening.iter().map(|(_, h)| *h).collect::<Vec<_>>(),
        vec![Hit::Mute, Hit::Speed]
    );
    assert_eq!(
        speaking.iter().map(|(_, h)| *h).collect::<Vec<_>>(),
        vec![Hit::Mute, Hit::Stop, Hit::Speed]
    );
}

#[test]
fn layout_a_picker_offers_the_five_values_over_the_box() {
    let now = Instant::now();
    let (buf, hits) = panel_screen(&state_strip("listening", now), true, now);
    // The picker's top edge is above the status line, its values on the status line, its bottom edge on the box's top edge.
    let top = (0..5)
        .map(|y| row_text(&buf, y, SCREEN_WIDTH))
        .collect::<Vec<_>>()
        .join("\n");
    for label in ["0.75x", "1x", "1.25x", "1.5x", "2x"] {
        assert!(top.contains(label), "{label} is over the box:\n{top}");
    }
    let picks: Vec<Hit> = hits
        .iter()
        .map(|(_, h)| *h)
        .filter(|h| matches!(h, Hit::Pick(_)))
        .collect();
    assert_eq!(picks.len(), 5, "one hit per value");
    assert!(picks.contains(&Hit::Pick(Speed::from_hundredths(125).expect("1.25x"))));
}

#[test]
fn layout_a_the_text_rows_follow_the_word_being_said() {
    // Three text rows; the word being said is on a highlight, the spoken words are white and the rest dim.
    let now = Instant::now();
    let strip = state_strip("speaking", now);
    let (buf, _) = panel_screen(&strip, false, now);
    let theme = Theme::default();
    let highlighted: Vec<(u16, u16)> = (0..buf.area.height)
        .flat_map(|y| (0..SCREEN_WIDTH).map(move |x| (x, y)))
        .filter(|&(x, y)| y > 5 && buf[(x, y)].bg == theme.color(Token::SelectedBg))
        .collect();
    let word_at_highlight = highlighted
        .iter()
        .map(|&(x, y)| buf[(x, y)].symbol())
        .collect::<String>();
    assert_eq!(
        word_at_highlight, "pod",
        "the tenth word is said now, and its space is not highlighted"
    );
    let rows: Vec<u16> = highlighted.iter().map(|(_, y)| *y).collect();
    // The panel starts at row 3 (status line); the reply takes rows 6 to 8, after the "agent" label.
    assert!(
        rows.iter().all(|y| (6..=8).contains(y)),
        "in the reply's rows: {rows:?}"
    );
    let spoken = buf[(8, 6)].fg;
    assert_eq!(spoken, theme.color(Token::Text), "the first word is spoken, so white");
    let unspoken = buf[(8, 8)].fg;
    assert_eq!(unspoken, theme.color(Token::Dim), "the last line is unspoken, so dim");
}

#[test]
fn layout_a_the_text_rows_wrap_at_every_width_and_keep_the_words_whole() {
    let t = Instant::now();
    let mut s = call_since(t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced(REPLY.into()), t);
    for tier in [GlyphTier::Nerd, GlyphTier::Unicode, GlyphTier::Ascii] {
        // The text is the row less the box's edges and padding and the marks' column; a word wider than that is cut, so
        // the widths start where the longest word (17 columns) fits.
        for width in 23..=80u16 {
            let controls = Controls::new();
            let view = render::View {
                strip: &s,
                controls: &controls,
                glyphs: PanelGlyphs::of(tier),
                now: t,
            };
            // A tall screen: the whole reply has its rows.
            let rows = render::panel_rows(view, &Theme::default(), width, 90);
            let area = Rect::new(0, 0, width, rows);
            let mut buf = Buffer::empty(area);
            render::paint(area, &mut buf, &Theme::default(), view);
            // The text rows are from row 3 (the status line is row 0, the box's edge row 1, its turn line row 2) to the
            // box's lower edge; its edges, the labels and the idle line under the reply are not the reply's words.
            // The labels' column is left out (six columns after the edge and its padding, when the panel has it).
            let gutter = if width >= 40 { 6 } else { 0 };
            let words: Vec<String> = (3..rows - 1)
                .flat_map(|y| {
                    let row: String = row_text(&buf, y, width).chars().skip(2 + gutter).collect();
                    row.replace('│', " ")
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .take_while(|w| w != "Listening.")
                .collect();
            assert_eq!(
                words,
                REPLY.split(' ').collect::<Vec<_>>(),
                "{tier:?} at {width} columns: the whole reply, its words whole"
            );
        }
    }
}

/// Operator, 2026-12-22: the text of what was said was lost from the screen. The reply stays above the user's next
/// words, and is replaced only when the next reply has something to say.
#[test]
fn the_last_reply_stays_above_the_next_words_until_the_next_reply() {
    let now = Instant::now();
    let mut s = state_strip("speaking", now);
    s.apply(SpeechEvent::SpeechDone, now);
    s.apply(SpeechEvent::Partial("and the logs".into()), now);
    let text = panel_text(&s, false, now);
    let reply_at = text.find("Three pods in staging").expect("the reply is on the panel");
    let words_at = text.find("you   and the logs").expect("the new words are on the panel");
    assert!(reply_at < words_at, "the reply is above the words:\n{text}");
    assert!(text.contains("Which do you want?"), "the whole reply, wrapped:\n{text}");
    s.apply(SpeechEvent::Heard("and the logs".into()), now);
    s.apply(SpeechEvent::Thinking, now);
    s.apply(SpeechEvent::Filler("Checking.".into()), now);
    let text = panel_text(&s, false, now);
    assert!(
        text.contains("● Speaking: Checking."),
        "the engine's words are on the status line:\n{text}"
    );
    assert!(text.contains("Three pods in staging"), "and the reply stays:\n{text}");
    s.apply(SpeechEvent::NewAnswer, now);
    s.apply(SpeechEvent::Produced("The logs show one error.".into()), now);
    let text = panel_text(&s, false, now);
    assert!(
        text.contains("The logs show one error.") && !text.contains("Three pods"),
        "{text}"
    );
}

/// Operator, 2026-12-22: the box could not show all of what he said. A long utterance grows the box; past its share of
/// the screen the newest words stay in view, with a mark that more is above.
#[test]
fn a_long_utterance_grows_the_box_and_keeps_the_newest_words_in_view() {
    let now = Instant::now();
    let mut s = call_since(now);
    let short = panel_text(&s, false, now).lines().count();
    let long = (1..=150).map(|n| format!("word{n} ")).collect::<Vec<_>>().concat();
    s.apply(SpeechEvent::Partial(long), now);
    let text = panel_text(&s, false, now);
    assert!(text.lines().count() > short, "the box grew:\n{text}");
    assert!(text.contains("word150") && !text.contains("word1 "), "{text}");
    assert!(text.contains('↑'), "lines above are marked:\n{text}");
}

#[test]
fn an_unfinished_sentence_shows_as_waiting_for_its_rest() {
    let now = Instant::now();
    let mut s = call_since(now);
    s.apply(SpeechEvent::Held("we need to increase the".into()), now);
    let text = panel_text(&s, false, now);
    assert!(text.contains("● Go on..."), "{text}");
    assert!(text.contains("we need to increase the …"), "{text}");
}

#[test]
fn a_lost_output_device_is_on_the_status_line_until_it_is_back() {
    let now = Instant::now();
    let mut s = call_since(now);
    s.apply(SpeechEvent::OutputLost("USB Headset".into()), now);
    s.apply(SpeechEvent::Partial("hello".into()), now);
    let text = panel_text(&s, false, now);
    assert!(
        text.contains("Output device lost, speech paused: USB Headset"),
        "{text}"
    );
    assert!(text.contains("│       speech paused"), "{text}");
    s.apply(SpeechEvent::OutputBack, now);
    assert!(!panel_text(&s, false, now).contains("lost"));
}

/// Muting the mic took the stop control away and hid the reply, while the speech went on.
#[test]
fn a_muted_mic_leaves_the_reply_and_its_stop_control() {
    let now = Instant::now();
    let mut s = state_strip("speaking", now);
    let (_, before) = panel_screen(&s, false, now);
    let said = panel_text(&s, false, now);
    assert!(before.iter().any(|(_, hit)| *hit == Hit::Stop) && said.contains(" agent"));
    s.apply(SpeechEvent::Muted(true), now);
    let (_, hits) = panel_screen(&s, false, now);
    let text = panel_text(&s, false, now);
    assert!(
        hits.iter().any(|(_, hit)| *hit == Hit::Stop),
        "the speech can be stopped"
    );
    assert!(text.contains("● Muted") && text.contains(" unmute mic "), "{text}");
    assert!(!text.contains("mic muted"), "it is the agent's turn: {text}");
    assert_eq!(s.live_line(now), None, "the user's old words do not cover the reply");
    s.apply(SpeechEvent::SpeechDone, now);
    let (_, hits) = panel_screen(&s, false, now);
    assert!(!hits.iter().any(|(_, hit)| *hit == Hit::Stop));
    assert!(panel_text(&s, false, now).contains("mic muted"));
}

#[test]
fn an_utterance_clears_a_failure_notice() {
    // F13 shows on the live line until the next utterance: then the partial and the final transcript show.
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Notice(TRANSCRIPTION_DOWN.into()), t);
    s.apply(SpeechEvent::Partial("check the".into()), t);
    assert!(!s.has_notice(), "a partial clears the notice");
    assert_eq!(s.live_line(t).as_deref(), Some("check the"));
    s.apply(SpeechEvent::Notice(TRANSCRIPTION_DOWN.into()), t);
    s.apply(SpeechEvent::Heard("check the pods".into()), t);
    assert!(!s.has_notice(), "a final transcript clears the notice");
    assert_eq!(s.live_line(t).as_deref(), Some("check the pods"));
}

#[test]
fn the_remote_note_is_shown_once_across_off_and_on() {
    // VM-98: the note is said once per session, not once per power state: off and on again does not bring it back.
    let t = Instant::now();
    let note = remote_note_text("opencode");
    let mut s = VoiceStrip::new();
    let mut seen = 0;
    for event in [
        SpeechEvent::Power(true),
        SpeechEvent::Power(false),
        SpeechEvent::Power(true),
        SpeechEvent::Power(false),
        SpeechEvent::Power(true),
    ] {
        let turned_on = event == SpeechEvent::Power(true);
        s.apply(event, t);
        if turned_on {
            s.remote_note(Some("opencode"));
        }
        if s.live_line(t).as_deref() == Some(note.as_str()) {
            seen += 1;
        }
    }
    assert_eq!(seen, 1, "the note is on the live line once in the session");
}

#[test]
fn the_chosen_chords_are_the_four_strip_keys() {
    assert_eq!(
        keys::CHORDS.iter().map(|(id, key)| (*id, *key)).collect::<Vec<_>>(),
        vec![
            ("alt+v", VoiceKey::Toggle),
            ("alt+s", VoiceKey::Speed),
            ("alt+u", VoiceKey::Mute),
            ("alt+x", VoiceKey::Stop),
        ]
    );
}

/// The chords the side views and the overlays take with the keys, by their handlers (each row names one). A voice chord
/// that a view takes is safe only where the voice handler waits for the view: see [`VOICE_WAITS_FOR_THE_VIEWS`].
const SIDE_VIEW_CHORDS: &[(&str, &str)] = &[
    (
        "alt+s",
        "the /model panel's favourite and git commit's amend (overlay/pane.rs, overlay/git_commit.rs)",
    ),
    ("alt+d", "the /model panel's subagent flag (overlay/pane.rs)"),
    ("alt+a", "git commit's amend (overlay/git_commit.rs)"),
    ("alt+0", "the side panel's Settings tab (panel/side.rs chrome_key)"),
    (
        "alt+u",
        "a focused side terminal sends every alt chord to its shell (panel/side/panel_terminal/keys.rs)",
    ),
    (
        "alt+v",
        "a focused side terminal sends every alt chord to its shell (panel/side/panel_terminal/keys.rs)",
    ),
    (
        "alt+x",
        "a focused side terminal sends every alt chord to its shell (panel/side/panel_terminal/keys.rs)",
    ),
];

/// The voice chords that share a chord with a side view. Each one waits for the view: the voice handler gives the key
/// up while a dialog, an overlay or the side column (or any other box that has the keys) holds it. The app's test
/// `the_voice_chords_wait_for_the_side_views_and_overlays` checks that wait key by key.
const VOICE_WAITS_FOR_THE_VIEWS: &[&str] = &["alt+s", "alt+u", "alt+v", "alt+x"];

#[test]
fn the_chords_collide_with_no_key_of_the_keybind_table() {
    for (id, _) in keys::CHORDS {
        let in_table = crate::keys::TABLE.iter().any(|row| row.keys.contains(id));
        let in_panel = crate::keys::PANEL.iter().any(|row| row.keys.contains(id));
        assert!(!in_table && !in_panel, "{id} is already bound");
    }
}

#[test]
fn the_chords_collide_with_no_side_view_unless_the_voice_handler_waits() {
    for (id, _) in keys::CHORDS {
        if let Some((_, owner)) = SIDE_VIEW_CHORDS.iter().find(|(view, _)| view == id) {
            assert!(
                VOICE_WAITS_FOR_THE_VIEWS.contains(id),
                "{id} is taken by {owner}, and the voice handler does not wait for it"
            );
        }
    }
}

#[test]
fn the_strip_takes_no_printable_keys_while_the_prompt_has_focus() {
    for c in ('a'..='z').chain('A'..='Z').chain('0'..='9') {
        let key = KeyEvent::new(KeyCode::Char(c), NONE);
        for picker_open in [false, true] {
            assert!(
                !keys::strip_takes_key(Focus::Prompt, picker_open, key),
                "{c} {picker_open}"
            );
        }
    }
}

#[test]
fn esc_returns_focus_to_the_prompt() {
    let esc = KeyEvent::new(KeyCode::Esc, NONE);
    assert!(keys::strip_takes_key(Focus::Strip, true, esc));
    assert_eq!(keys::focus_after(Focus::Strip, esc), Focus::Prompt);
    assert_eq!(keys::focus_after(Focus::Prompt, esc), Focus::Prompt);
}

#[test]
fn speech_events_while_the_picker_is_open_keep_it_open() {
    let t = Instant::now();
    let mut app = App::new(Theme::default());
    app.voice_event(SpeechEvent::Power(true), t);
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char('s'), ALT)), t);
    assert!(app.voice_controls().picker_open());
    app.voice_event(SpeechEvent::Partial("ask".into()), t);
    app.voice_event(SpeechEvent::Heard("hello".into()), t);
    app.voice_event(SpeechEvent::Thinking, t);
    assert!(app.voice_controls().picker_open());
    assert_eq!(app.voice().status(t), "Thinking...");
}

fn event() -> impl Strategy<Value = SpeechEvent> {
    prop_oneof![
        any::<bool>().prop_map(SpeechEvent::Power),
        "[a-z ]{0,20}".prop_map(SpeechEvent::Partial),
        "[a-z ]{0,20}".prop_map(SpeechEvent::Heard),
        Just(SpeechEvent::Thinking),
        Just(SpeechEvent::NewAnswer),
        "[a-z .,]{0,40}".prop_map(SpeechEvent::Produced),
        Just(SpeechEvent::Speaking),
        Just(SpeechEvent::WordSpoken),
        Just(SpeechEvent::SpeechDone),
        Just(SpeechEvent::Paused),
        Just(SpeechEvent::Resumed),
        Just(SpeechEvent::Interrupted),
        any::<bool>().prop_map(SpeechEvent::Muted),
        "[a-zA-Z ]{0,30}".prop_map(SpeechEvent::Notice),
        "[a-zA-Z ]{0,30}".prop_map(SpeechEvent::Note),
        (
            0usize..20,
            0u64..3000,
            proptest::option::of(proptest::collection::vec(0u64..3000, 0..20))
        )
            .prop_map(|(words, ms, ends)| SpeechEvent::SentenceStart { words, ms, ends }),
    ]
}

proptest! {
    #[test]
    fn arbitrary_event_sequences_never_panic(events in proptest::collection::vec(event(), 0..80)) {
        let t0 = Instant::now();
        let mut s = VoiceStrip::new();
        for (i, ev) in events.into_iter().enumerate() {
            let now = t0 + Duration::from_millis(100 * i as u64);
            s.apply(ev, now);
            let _ = s.status(now);
            let _ = s.live_line(now);
            let _ = s.answer();
            let _ = s.answer_at(Some(now));
        }
    }

    #[test]
    fn the_interrupted_mark_appears_at_most_once_per_answer(events in proptest::collection::vec(event(), 0..80)) {
        let t0 = Instant::now();
        let mut s = VoiceStrip::new();
        let mut marks_this_answer = 0;
        for ev in events {
            if matches!(ev, SpeechEvent::NewAnswer) {
                marks_this_answer = 0;
            }
            s.apply(ev, t0);
            let marks = s.answer().iter().filter(|seg| seg.shade == Shade::Mark).count();
            prop_assert!(marks <= 1, "one mark at most, got {marks}");
            prop_assert!(marks >= marks_this_answer, "a mark does not go away within an answer");
            marks_this_answer = marks;
        }
    }

    #[test]
    fn words_fill_in_order(events in proptest::collection::vec(event(), 0..80)) {
        let t0 = Instant::now();
        let mut s = VoiceStrip::new();
        for ev in events {
            s.apply(ev, t0);
            let shades: Vec<Shade> = s
                .answer()
                .into_iter()
                .filter(|seg| seg.shade != Shade::Mark)
                .map(|seg| seg.shade)
                .collect();
            // Spoken words are a prefix: no spoken word follows an unspoken one.
            let first_rest = shades.iter().position(|sh| *sh != Shade::Spoken).unwrap_or(shades.len());
            prop_assert!(shades[first_rest..].iter().all(|sh| *sh != Shade::Spoken));
        }
    }

    #[test]
    fn the_unspoken_rest_stays_dim_after_an_interruption(events in proptest::collection::vec(event(), 0..80)) {
        let t0 = Instant::now();
        let mut s = VoiceStrip::new();
        let mut frozen: Option<usize> = None;
        for ev in events {
            let new_answer = matches!(ev, SpeechEvent::NewAnswer);
            s.apply(ev, t0);
            if new_answer {
                frozen = None;
                continue;
            }
            let spoken = s.answer().iter().filter(|seg| seg.shade == Shade::Spoken).count();
            match frozen {
                Some(count) => prop_assert_eq!(spoken, count, "no word is spoken after the interruption"),
                None => {
                    if s.answer().iter().any(|seg| seg.shade == Shade::Mark) {
                        frozen = Some(spoken);
                    }
                }
            }
        }
    }
}

#[test]
fn the_highlight_follows_the_audio_pace_not_the_sentence_end() {
    // A 4-word sentence of equal words, 4000 ms of audio: a word per second, the last one until the sentence ends.
    let t0 = Instant::now();
    let mut s = call_since(t0);
    s.apply(SpeechEvent::NewAnswer, t0);
    s.apply(SpeechEvent::Produced("aaa bbb ccc ddd".into()), t0);
    s.apply(SpeechEvent::Speaking, t0);
    s.apply(
        SpeechEvent::SentenceStart {
            words: 4,
            ms: 4000,
            ends: None,
        },
        t0,
    );
    assert!(s.is_pacing());
    assert_eq!(s.spoken_at(t0), 0);
    assert_eq!(s.spoken_at(t0 + Duration::from_millis(1100)), 1);
    assert_eq!(s.spoken_at(t0 + Duration::from_millis(2600)), 2);
    assert_eq!(
        s.spoken_at(t0 + Duration::from_millis(9000)),
        3,
        "the last word is being said until the end"
    );
    for _ in 0..4 {
        s.apply(SpeechEvent::WordSpoken, t0 + Duration::from_millis(4000));
    }
    assert!(!s.is_pacing());
    assert_eq!(s.spoken_at(t0 + Duration::from_millis(5000)), 4);
}

#[test]
fn an_interruption_keeps_the_words_said_at_that_moment() {
    let t0 = Instant::now();
    let mut s = call_since(t0);
    s.apply(SpeechEvent::NewAnswer, t0);
    s.apply(SpeechEvent::Produced("aaa bbb ccc ddd".into()), t0);
    s.apply(SpeechEvent::Speaking, t0);
    s.apply(
        SpeechEvent::SentenceStart {
            words: 4,
            ms: 4000,
            ends: None,
        },
        t0,
    );
    s.apply(SpeechEvent::Interrupted, t0 + Duration::from_millis(2100));
    assert_eq!(s.spoken_at(t0 + Duration::from_millis(9000)), 2);
    assert!(!s.is_pacing());
}

#[test]
fn the_transcript_stays_in_the_box_while_the_agent_works() {
    let now = Instant::now();
    let strip = state_strip("thinking", now);
    let (buf, _) = panel_screen(&strip, false, now);
    let text: String = (0..buf.area.height)
        .flat_map(|y| (0..SCREEN_WIDTH).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_owned())
        .collect();
    assert!(
        text.contains("staging") && text.contains("Working"),
        "what was said and the working note: {text}"
    );
}

#[test]
fn the_highlight_follows_the_word_end_times_when_the_service_gives_them() {
    let t0 = Instant::now();
    let mut s = call_since(t0);
    s.apply(SpeechEvent::NewAnswer, t0);
    s.apply(SpeechEvent::Produced("aa bbbbbbbbbb c dd".into()), t0);
    s.apply(SpeechEvent::Speaking, t0);
    s.apply(
        SpeechEvent::SentenceStart {
            words: 4,
            ms: 2400,
            ends: Some(vec![300, 1900, 2000, 2400]),
        },
        t0,
    );
    let at = |ms: u64| s.spoken_at(t0 + Duration::from_millis(ms));
    assert_eq!(
        (at(0), at(299), at(300), at(1899), at(1900), at(2000)),
        (0, 0, 1, 1, 2, 3)
    );
    assert_eq!(at(9000), 3, "the last word is being said until the sentence ends");
}

#[test]
fn live_words_that_were_none_go_and_a_kept_sentence_stays() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Held("and check the".into()), t);
    s.apply(SpeechEvent::Partial("thank".into()), t);
    s.apply(SpeechEvent::NotWords, t);
    assert_eq!(s.live_line(t).as_deref(), Some("and check the …"));
}

#[test]
fn the_end_of_a_run_ends_thinking_and_nothing_else() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Thinking, t);
    s.apply(SpeechEvent::AgentIdle, t);
    assert_eq!(s.state(), VoiceState::Listening);
    s.apply(SpeechEvent::Speaking, t);
    s.apply(SpeechEvent::AgentIdle, t);
    assert_eq!(s.state(), VoiceState::Speaking);
}

/// The user coughs over a reply: the highlight waits with the sound, and goes on with it.
#[test]
fn a_held_reply_keeps_its_place_on_the_panel() {
    let t = Instant::now();
    let ms = Duration::from_millis;
    let mut s = VoiceStrip::new();
    s.apply(SpeechEvent::Power(true), t);
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced("aaaa bbbb cccc dddd".into()), t);
    let start = SpeechEvent::SentenceStart {
        words: 4,
        ms: 4000,
        ends: None,
    };
    s.apply(start, t);
    s.apply(SpeechEvent::Speaking, t);
    assert_eq!(s.spoken_at(t + ms(1100)), 1);
    s.apply(SpeechEvent::Paused, t + ms(1100));
    assert_eq!((s.spoken_at(t + ms(3900)), s.is_pacing()), (1, false));
    assert_ne!(s.status(t), "Interrupted");
    s.apply(SpeechEvent::Resumed, t + ms(3100));
    assert_eq!(s.spoken_at(t + ms(3900)), 1);
    assert_eq!(s.spoken_at(t + ms(4100)), 2);
    assert!(s.is_pacing() && s.answer().iter().all(|word| word.shade != Shade::Mark));
    s.apply(SpeechEvent::Paused, t + ms(4200));
    s.apply(SpeechEvent::Interrupted, t + ms(5000));
    assert_eq!(s.spoken_at(t + ms(9000)), 2);
    assert!(s.answer().iter().any(|word| word.shade == Shade::Mark));
}

#[test]
fn a_reply_is_read_out_from_its_first_sound_to_its_end_or_a_stop() {
    let t = Instant::now();
    let start = SpeechEvent::SentenceStart {
        words: 2,
        ms: 1000,
        ends: None,
    };
    let reading = |events: &[SpeechEvent]| {
        let mut s = VoiceStrip::new();
        s.apply(SpeechEvent::Power(true), t);
        s.apply(SpeechEvent::NewAnswer, t);
        s.apply(SpeechEvent::Produced("one two".into()), t);
        for event in events {
            s.apply(event.clone(), t);
        }
        s.is_reading()
    };
    let speaking = SpeechEvent::Speaking;
    assert!(!reading(&[]), "nothing sounds yet");
    assert!(
        !reading(&[SpeechEvent::Filler("Checking.".into())]),
        "the engine's word"
    );
    assert!(reading(std::slice::from_ref(&speaking)));
    assert!(
        reading(&[start.clone(), speaking.clone(), SpeechEvent::Paused]),
        "it waits"
    );
    assert!(reading(&[start.clone(), SpeechEvent::Heard("Faster.".into())]));
    assert!(reading(&[speaking.clone(), SpeechEvent::Muted(true)]));
    assert!(!reading(&[start.clone(), speaking.clone(), SpeechEvent::Interrupted]));
    assert!(!reading(&[start.clone(), speaking.clone(), SpeechEvent::SpeechDone]));
    assert!(!reading(&[start, speaking, SpeechEvent::Power(false)]));
}

#[test]
fn words_that_will_not_be_read_out_leave_the_panel() {
    let t = Instant::now();
    let mut s = VoiceStrip::new();
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced("one two three four".into()), t);
    s.apply(SpeechEvent::Unsaid(3), t);
    let words: Vec<String> = s.answer().into_iter().map(|segment| segment.text).collect();
    assert_eq!(words, ["one"]);
    s.apply(SpeechEvent::Unsaid(3), t);
    assert_eq!(s.answer(), []);
}

/// The row of the turn line (row 5 of the panel) at `width` columns with `tier`'s glyphs, for the listening state.
fn turn_row(width: u16, tier: GlyphTier) -> String {
    let now = Instant::now();
    let (buf, _) = panel_at(&state_strip("listening", now), &Controls::new(), now, width, tier);
    row_text(&buf, 5, width)
}

#[test]
fn the_turn_line_buttons_say_more_as_the_width_allows() {
    // VM-97: the words come before the clock and the icons only where the short words do not fit.
    let icons = PanelGlyphs::of(GlyphTier::Nerd).icons;
    let (mic, stop) = (icons[0], icons[2]);
    // Nerd icons: at 62 columns the short words sit beside the icons; at 63 the full words fit.
    let short = turn_row(62, GlyphTier::Nerd);
    assert!(
        short.contains(&format!(" {mic} mute ")) && short.contains(&format!(" {stop} stop ")),
        "{short:?}"
    );
    assert!(!short.contains("mute mic"), "{short:?}");
    let full = turn_row(63, GlyphTier::Nerd);
    assert!(
        full.contains(&format!(" {mic} mute mic ")) && full.contains(&format!(" {stop} stop speaking ")),
        "{full:?}"
    );
    // Without icons the same boundary is at 56 and 57 columns.
    let words = turn_row(56, GlyphTier::Unicode);
    assert!(words.contains(" mute ") && !words.contains("mute mic"), "{words:?}");
    let full = turn_row(57, GlyphTier::Unicode);
    assert!(
        full.contains(" mute mic ") && full.contains(" stop speaking "),
        "{full:?}"
    );
    // The smallest width keeps the words "mic" and "stop" without icons, and the icons alone with them.
    let narrow = turn_row(30, GlyphTier::Unicode);
    assert!(narrow.contains("mic   stop   1x"), "{narrow:?}");
    assert!(
        !narrow.contains("you"),
        "the turn is named by the text rows when narrow: {narrow:?}"
    );
    let icons_only = turn_row(30, GlyphTier::Nerd);
    assert!(icons_only.contains(mic) && icons_only.contains(stop), "{icons_only:?}");
    assert!(!icons_only.contains("mute"), "{icons_only:?}");
}

#[test]
fn the_speed_picker_fills_the_value_it_highlights_the_one_in_use_and_the_one_under_the_pointer() {
    // VM-94: the highlighted value is filled, the speed in use is Accent while another value is highlighted, and a value
    // under the pointer is filled.
    let now = Instant::now();
    let theme = Theme::default();
    let strip = state_strip("listening", now);
    let mut controls = Controls::new();
    controls.open_picker();
    controls.move_highlight(1);
    let (normal, next) = (Speed::NORMAL, Speed::PICKER[2]);
    let fill_of = |controls: &Controls, value: Speed| -> Color {
        let (buf, hits) = panel_at(&strip, controls, now, SCREEN_WIDTH, GlyphTier::Nerd);
        let (rect, _) = hits
            .iter()
            .find(|(_, hit)| *hit == Hit::Pick(value))
            .expect("the value is drawn");
        let cell = &buf[(rect.x, rect.y)];
        if cell.modifier.contains(Modifier::REVERSED) {
            cell.fg
        } else {
            cell.bg
        }
    };
    assert_eq!(
        fill_of(&controls, next),
        theme.color(Token::Text),
        "the highlighted value is filled"
    );
    assert_eq!(
        fill_of(&controls, normal),
        theme.color(Token::Accent),
        "the speed in use is Accent while another value is highlighted"
    );
    controls.point(Some(Hit::Pick(normal)), None);
    assert_eq!(
        fill_of(&controls, normal),
        theme.color(Token::Text),
        "a value under the pointer is filled"
    );
    assert_eq!(
        fill_of(&controls, next),
        theme.color(Token::Text),
        "the highlighted value stays filled under the pointer"
    );
}

#[test]
fn the_turn_names_its_speaker_where_the_words_just_fit() {
    // VM-97: the turn line names the speaker when its words fit beside the buttons, and not one column sooner. The words
    // fit exactly at 31 columns with the Nerd icons and at 36 without them.
    assert!(
        !turn_row(30, GlyphTier::Nerd).contains("you"),
        "30 columns are one too few"
    );
    let fits = turn_row(31, GlyphTier::Nerd);
    assert!(
        fits.contains("you · mic open"),
        "31 columns take the words exactly: {fits:?}"
    );
    assert!(
        !turn_row(35, GlyphTier::Unicode).contains("you"),
        "35 columns are one too few"
    );
    let fits = turn_row(36, GlyphTier::Unicode);
    assert!(
        fits.contains("you · mic open"),
        "36 columns take the words exactly: {fits:?}"
    );
}
