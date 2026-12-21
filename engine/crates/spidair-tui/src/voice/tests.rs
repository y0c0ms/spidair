//! Unit and property tests of the voice panel's pure parts: the reducer, the status strings, the controls and the keys.
//! The screen tests are in `tests/voice_strip.rs`.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use proptest::prelude::*;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

use crate::boot::glyph::GlyphTier;
use crate::theme::Theme;

use super::controls::{Controls, Hit, SpeedSetter};
use super::keys::{self, Focus, VoiceKey};
use super::render::{self, PanelGlyphs};
use super::status::{HELPER_STOPPED, TRANSCRIPTION_DOWN, elapsed_text, remote_note_text, status_text};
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
    let later = t + Duration::from_secs(600);
    assert_eq!(shades(&s), before, "ten minutes later the answer is unchanged");
    assert_eq!(s.status(later), "Listening...");
    s.apply(SpeechEvent::NewAnswer, later);
    assert!(s.answer().is_empty(), "new audio replaces the last answer");
}

#[test]
fn live_line_is_partial_then_final_for_two_seconds() {
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Partial("check the".into()), t);
    assert_eq!(s.live_line(t).as_deref(), Some("check the"));
    s.apply(SpeechEvent::Heard("check the pods".into()), t);
    assert_eq!(
        s.live_line(t + Duration::from_millis(1900)).as_deref(),
        Some("check the pods")
    );
    assert_eq!(s.live_line(t + Duration::from_millis(2100)), None);
}

#[test]
fn transcription_down_text_is_on_the_strip() {
    // F13: the endpoint refused; the strip shows the failure text.
    let t = Instant::now();
    let mut s = on(t);
    s.apply(SpeechEvent::Notice(TRANSCRIPTION_DOWN.into()), t);
    assert_eq!(s.live_line(t).as_deref(), Some("Transcription is down"));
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
    let mut c = Controls::new();
    assert_eq!(
        keys::voice_key(KeyEvent::new(KeyCode::Char('s'), ALT)),
        Some(VoiceKey::Speed)
    );
    c.toggle_picker();
    assert!(c.picker_open());
    c.toggle_picker();
    assert!(!c.picker_open());
}

#[test]
fn round_button_glyph_is_the_mic_off_and_the_square_on() {
    assert_eq!(render::round_glyph(false), "◯");
    assert_eq!(render::round_glyph(true), "■");
}

/// The panel painted into a `width` by 3 area of its own buffer, with the hit areas it drew.
fn paint_panel(strip: &VoiceStrip, tier: GlyphTier, width: u16, now: Instant) -> (Buffer, Vec<(Rect, Hit)>) {
    let area = Rect::new(0, 0, width, 3);
    let mut buf = Buffer::empty(area);
    let controls = Controls::new();
    let view = render::View {
        strip,
        controls: &controls,
        glyphs: PanelGlyphs::of(tier),
        now,
    };
    let hits = render::paint(area, &mut buf, &Theme::default(), view);
    (buf, hits)
}

/// Row `y` of `buf` over `width` columns, trailing blanks trimmed.
fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
    (0..width)
        .map(|x| buf[(x, y)].symbol())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[test]
fn call_row_has_exactly_three_controls() {
    // The drawn row, not the list: the three labels are on it, and their hit areas are the three the list names.
    let t = Instant::now();
    let (buf, hits) = paint_panel(&on(t), GlyphTier::Nerd, 100, t);
    let row = row_text(&buf, 0, 100);
    for label in ["[Mute mic]", "[Stop speaking]", "[1x]"] {
        assert!(row.contains(label), "{label} is drawn on the call row: {row:?}");
    }
    assert_eq!(
        row.matches('[').count(),
        3,
        "three bracketed controls on the row: {row:?}"
    );
    let drawn: Vec<Hit> = hits.iter().map(|(_, hit)| *hit).collect();
    assert_eq!(
        drawn,
        render::call_controls(),
        "the drawn hit areas are the call row's controls"
    );
    assert_eq!(drawn, vec![Hit::Mute, Hit::Stop, Hit::Speed]);
}

#[test]
fn call_row_labels_stay_inside_the_panel_under_31_columns() {
    // The three labels are 31 columns: under that, they must be cut at the panel's edge, not drawn over what is beside it.
    let t = Instant::now();
    let s = on(t);
    for width in [8u16, 12, 20, 30] {
        let area = Rect::new(0, 0, width, 3);
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 3));
        let controls = Controls::new();
        let view = render::View {
            strip: &s,
            controls: &controls,
            glyphs: PanelGlyphs::of(GlyphTier::Nerd),
            now: t,
        };
        let hits = render::paint(area, &mut buf, &Theme::default(), view);
        for (rect, hit) in &hits {
            assert!(
                rect.right() <= area.right(),
                "{hit:?} at {rect:?} is inside {width} columns"
            );
        }
        for x in width..60 {
            assert_eq!(
                buf[(x, 0)].symbol(),
                " ",
                "column {x} beside a {width}-column panel is untouched"
            );
        }
    }
}

#[test]
fn a_long_answer_keeps_its_last_word_whole_at_every_width() {
    // The tail that fits is whole words; the ellipsis is drawn inside the row and never clips the last word.
    let t = Instant::now();
    let mut s = on(t);
    let answer = "Three pods are crash-looping in the staging namespace, check the logs now";
    s.apply(SpeechEvent::NewAnswer, t);
    s.apply(SpeechEvent::Produced(answer.into()), t);
    for tier in [GlyphTier::Nerd, GlyphTier::Unicode, GlyphTier::Ascii] {
        let ellipsis = PanelGlyphs::of(tier).ellipsis;
        for width in 12..=60u16 {
            let (buf, _) = paint_panel(&s, tier, width, t);
            let row = row_text(&buf, 2, width);
            assert!(
                row.width() <= usize::from(width),
                "{tier:?} {width}: {row:?} is inside the row"
            );
            let body = row
                .strip_prefix(" Agent ")
                .unwrap_or_else(|| panic!("{tier:?} {width}: label: {row:?}"));
            let whole = body == answer;
            let cut = body.strip_prefix(ellipsis).is_some_and(|rest| {
                answer
                    .strip_suffix(rest)
                    .is_some_and(|head| head.is_empty() || head.ends_with(' '))
            });
            // Too narrow for the ellipsis beside the last word: the last word stands alone, whole.
            let alone = body == "now" && 7 + ellipsis.width() + "now".width() > usize::from(width);
            assert!(
                whole || cut || alone,
                "{tier:?} at {width} columns: whole words with the ellipsis, got {body:?}"
            );
            assert!(
                body.ends_with("now"),
                "{tier:?} at {width} columns: the last word is whole: {body:?}"
            );
        }
    }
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
        assert!(!keys::strip_takes_key(Focus::Prompt, false, key), "{c}");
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
    let mut s = on(t);
    let mut c = Controls::new();
    c.open_picker();
    s.apply(SpeechEvent::Partial("ask".into()), t);
    s.apply(SpeechEvent::Heard("hello".into()), t);
    s.apply(SpeechEvent::Thinking, t);
    assert!(c.picker_open());
    assert_eq!(s.status(t), "Thinking...");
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
        Just(SpeechEvent::Interrupted),
        any::<bool>().prop_map(SpeechEvent::Muted),
        "[a-zA-Z ]{0,30}".prop_map(SpeechEvent::Notice),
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
