use std::time::Instant;

use crossterm::event::{KeyCode, KeyEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::{button_style, fit, least_width, paint};
use crate::boot::glyph::GlyphTier;
use crate::theme::Theme;
use crate::voice::hold::{Hold, News, Report, Trouble};

/// A key held in a terminal that reports releases, after `news`.
fn held(news: impl IntoIterator<Item = News>) -> Hold {
    let mut hold = Hold::default();
    hold.release_seen();
    hold.key(KeyCode::F(8), KeyEventKind::Press, Instant::now());
    for news in news {
        hold.report(Report { id: 1, news });
    }
    hold
}

fn level(level: u8, ms: u64) -> News {
    News::Level { level, ms }
}

/// The two rows of the sign, `width` columns wide.
fn rows(hold: &Hold, tier: GlyphTier, width: u16) -> [String; 2] {
    let area = Rect::new(0, 0, width, 2);
    let mut buf = Buffer::empty(area);
    paint(area, &mut buf, &Theme::default(), hold, (tier, "F8"));
    [0, 1].map(|y| {
        let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
        row.trim_end().to_owned()
    })
}

#[test]
fn the_sign_gives_up_the_long_words_then_the_meter_then_the_words_on_its_row() {
    let hold = held([level(100, 2000)]);
    let at = |width| rows(&hold, GlyphTier::Nerd, width);
    let listening = " ● Listening  0:02";
    let long = "Let go of F8 to finish · esc throws it away";
    let short = "let go: finish · esc: drop";
    assert_eq!(at(78)[0], format!("{listening}  ▁▁▁▁▁▁▁▁▁▁▁█  {long}"));
    assert_eq!(at(77)[0], format!("{listening}  ▁▁▁▁▁▁▁▁▁▁▁█{:18}{short}", ""));
    assert_eq!(at(61)[0], format!("{listening}  ▁▁▁▁▁▁▁▁▁▁▁█  {short}"));
    assert_eq!(at(52)[0], format!("{listening}  ▁▁█  {short}"));
    assert_eq!(at(51)[0], format!("{listening}      {short}"));
    assert_eq!(at(47)[0], format!("{listening}  {short}"));
    assert_eq!(at(47)[1], "   Speak now.");
    assert_eq!(at(46)[0], format!("{listening}  ▁▁▁▁▁▁▁▁▁▁▁█"));
    assert_eq!(at(46)[1], format!("   {short}"), "how to end it is never left out");
    assert_eq!(at(26)[0], format!("{listening}  ▁▁▁▁█"));
}

#[test]
fn the_meter_shows_the_last_levels_and_the_plain_ones_one_bar() {
    let hold = held([0, 14, 15, 50, 99, 100].map(|l| level(l, 125_000)));
    assert!(rows(&hold, GlyphTier::Nerd, 80)[0].starts_with(" ● Listening  2:05  ▁▁▁▁▁▁▁▁▂▄▇█  "));
    assert!(
        rows(&hold, GlyphTier::Nerd, 52)[0].starts_with(" ● Listening  2:05  ▄▇█ "),
        "the newest"
    );
    let half = held([level(50, 0)]);
    assert!(rows(&half, GlyphTier::Unicode, 80)[0].starts_with(" * Listening  0:00  ██████░░░░░░  "));
    assert!(rows(&half, GlyphTier::Ascii, 80)[0].starts_with(" * Listening  0:00  ######------  "));
}

#[test]
fn each_state_says_what_happens() {
    let nerd = |hold: &Hold| rows(hold, GlyphTier::Nerd, 80);
    let opening = held([]);
    assert!(nerd(&opening)[0].starts_with(" ● Opening the microphone…  "));
    assert_eq!(nerd(&opening)[1], "");
    assert!(rows(&opening, GlyphTier::Ascii, 80)[0].starts_with(" * Opening the microphone...  "));

    let mut hold = held([level(50, 1000), News::Hearing(Some(Trouble::Quiet))]);
    assert_eq!(
        nerd(&hold)[1],
        "   I hear almost nothing. Speak closer to the microphone."
    );
    hold.report(Report {
        id: 1,
        news: News::Hearing(None),
    });
    hold.report(Report {
        id: 1,
        news: News::Live("so far".into()),
    });
    assert_eq!(nerd(&hold)[1], "   so far");

    hold.report(Report {
        id: 1,
        news: News::Ended(Trouble::TooLong),
    });
    assert_eq!(
        nerd(&hold)[0],
        format!(" ● Turning it into text…{:37}esc throws it away", "")
    );
    assert!(nerd(&hold)[1].starts_with("   Five minutes is the longest. "));

    let writing = || {
        let mut hold = held([level(50, 1000), News::Live("so far".into())]);
        hold.key(
            KeyCode::F(8),
            KeyEventKind::Release,
            Instant::now() + std::time::Duration::from_secs(1),
        );
        hold
    };
    let mut hold = writing();
    assert_eq!(nerd(&hold)[1], "   so far");
    hold.report(Report {
        id: 1,
        news: News::Waits,
    });
    assert_eq!(nerd(&hold)[1], "   The speech server does not answer: asking again");
    assert_eq!(
        rows(&hold, GlyphTier::Nerd, 30)[1],
        "   The speech server does not…",
        "its start"
    );

    let mut short = held([]);
    short.key(KeyCode::F(8), KeyEventKind::Release, Instant::now());
    assert_eq!(
        nerd(&short),
        [
            " ● Hold it while you speak",
            "   Hold the button or F8, speak, then let go."
        ]
    );
    let none = held([News::Nothing(Trouble::NoMicrophone)]);
    assert_eq!(
        nerd(&none),
        [
            " ● The microphone does not open",
            "   Is one connected, and set in Settings, Voice?"
        ]
    );
}

#[test]
fn a_text_too_long_is_cut_between_words() {
    assert_eq!(fit("one two", 7, true, "…"), "one two");
    assert_eq!(fit("one two three", 9, true, "…"), "… three");
    assert_eq!(fit("one two three", 11, true, "…"), "… two three");
    assert_eq!(fit("one two three", 10, true, "…"), "… three");
    assert_eq!(fit("one two three", 8, false, "…"), "one two…");
    assert_eq!(fit("one two three", 7, false, "…"), "one…");
    assert_eq!(fit("one two three", 9, false, "..."), "one...");
    assert_eq!(fit("one two three", 10, false, "..."), "one two...");
}

#[test]
fn a_screen_with_one_row_for_it_or_none_shows_what_fits() {
    let hold = held([level(100, 2000)]);
    for height in [0, 1] {
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 1));
        let area = Rect::new(0, 0, 60, height);
        paint(area, &mut buf, &Theme::default(), &hold, (GlyphTier::Nerd, "F8"));
        let row: String = (0..60).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(row.contains("Listening"), height == 1, "{row}");
    }
}

#[test]
fn the_button_shows_that_it_is_held() {
    let theme = Theme::default();
    let idle = button_style(&theme, &Hold::default());
    let on = button_style(&theme, &held([level(1, 32)]));
    assert_ne!(idle, on);
    let filled = |style: ratatui::style::Style| style.add_modifier.contains(ratatui::style::Modifier::REVERSED);
    assert!(filled(on) && !filled(idle), "{on:?} {idle:?}");
    assert_eq!(least_width(GlyphTier::Nerd), 5);
    assert_eq!(least_width(GlyphTier::Ascii), 7);
}

#[test]
fn a_corrected_recording_says_what_was_heard_until_the_next_key() {
    let mut hold = held([level(50, 1000), News::Corrected(vec!["Sessing".into()])]);
    let words = hold.report(Report {
        id: 1,
        news: News::Done("Restart sesync.".into()),
    });
    assert_eq!(words.as_deref(), Some("Restart sesync."));
    let [first, second] = rows(&hold, GlyphTier::Unicode, 70);
    assert!(first.contains("Heard \"Sessing\""), "{first}");
    assert!(second.contains("Your corrections list changed it"), "{second}");
    // Whole on a narrow screen (cut at 60 columns in the first live run).
    let narrow = &rows(&hold, GlyphTier::Unicode, 55)[1];
    assert!(narrow.contains("changed it: check it."), "{narrow}");
    assert!(hold.clear_message());
    // Why a recording ended by itself comes first; and the next recording starts without the correction.
    let mut ended = held([News::Corrected(vec!["Sessing".into()]), News::Ended(Trouble::TooLong)]);
    ended.report(Report {
        id: 1,
        news: News::Done("Restart sesync.".into()),
    });
    assert!(
        rows(&ended, GlyphTier::Unicode, 70)[0].contains("Five minutes"),
        "too long"
    );
}

/// Second review, finding 4: a recording that ended by itself showed no original at all.
#[test]
fn a_recording_that_ended_by_itself_still_names_the_original() {
    let mut hold = held([
        level(50, 1000),
        News::Corrected(vec!["Sessing".into()]),
        News::Ended(Trouble::TooLong),
    ]);
    hold.report(Report {
        id: 1,
        news: News::Done("Restart sesync.".into()),
    });
    let [first, second] = rows(&hold, GlyphTier::Unicode, 70);
    assert!(first.contains("Five minutes"), "{first}");
    assert!(second.contains("Heard \"Sessing\""), "{second}");
}
