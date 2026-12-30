use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEventKind};
use proptest::prelude::*;
use ratatui::layout::{Position, Rect};

use super::{Ask, Hold, METER, News, Phase, Report, Trouble, for_prompt};

const F8: KeyCode = KeyCode::F(8);
const BUTTON: Rect = Rect::new(90, 26, 3, 1);

/// The state with a clock the test moves, and what it asked for.
struct Test {
    hold: Hold,
    now: Instant,
    asks: Vec<Ask>,
}

impl Test {
    fn new() -> Self {
        Self {
            hold: Hold::default(),
            now: Instant::now(),
            asks: Vec::new(),
        }
    }

    /// `ms` go by; the clock is asked when the state wanted it.
    fn wait(&mut self, ms: u64) {
        let end = self.now + Duration::from_millis(ms);
        while let Some(at) = self.hold.deadline().filter(|at| *at <= end) {
            self.now = at;
            let ask = self.hold.tick(at);
            self.asks.extend(ask);
            assert_ne!(self.hold.deadline(), Some(at), "the same wake-up again");
        }
        self.now = end;
    }

    fn key(&mut self, kind: KeyEventKind) {
        let ask = self.hold.key(F8, kind, self.now);
        self.asks.extend(ask);
    }

    fn press(&mut self) {
        self.key(KeyEventKind::Press);
    }

    /// The keyboard's repeats of a key held for `ms` more: the first after 600 ms, then every 40 ms.
    fn repeats(&mut self, ms: u64, kind: KeyEventKind) {
        self.wait(600);
        let mut left = ms.saturating_sub(600);
        while left >= 40 {
            self.key(kind);
            self.wait(40);
            left -= 40;
        }
    }

    fn news(&mut self, news: News) -> Option<String> {
        let id = self.hold.id;
        self.hold.report(Report { id, news })
    }

    fn records(&mut self) {
        self.news(News::Level { level: 50, ms: 32 });
        assert_eq!(self.hold.phase(), Phase::Recording);
    }

    fn asked(&mut self) -> Vec<Ask> {
        std::mem::take(&mut self.asks)
    }
}

#[test]
fn a_held_key_records_until_its_release() {
    for kind in [KeyEventKind::Repeat, KeyEventKind::Press] {
        let mut t = Test::new();
        t.press();
        assert_eq!(t.asked(), [Ask::Start(1)]);
        assert_eq!(t.hold.phase(), Phase::Starting);
        t.records();
        t.repeats(5000, kind);
        assert_eq!(t.asked(), [], "{kind:?}");
        t.key(KeyEventKind::Release);
        assert_eq!(t.asked(), [Ask::Finish]);
        assert_eq!(t.hold.phase(), Phase::Writing);
        assert_eq!(
            t.news(News::Done("check the pods".into())).as_deref(),
            Some("check the pods")
        );
        assert!(!t.hold.shows() && t.hold.deadline().is_none());
        t.press();
        assert_eq!(t.asked(), [Ask::Start(2)]);
    }
}

#[test]
fn in_a_terminal_without_releases_the_end_of_the_repeats_ends_a_held_key() {
    let mut t = Test::new();
    t.press();
    t.records();
    assert!(!t.hold.ends_on_release(), "not known yet: the sign says to press again");
    t.repeats(3000, KeyEventKind::Press);
    assert!(t.hold.ends_on_release());
    assert_eq!(t.asked(), [Ask::Start(1)]);
    t.wait(600);
    assert_eq!(t.asked(), [], "a slow line is no release");
    t.wait(200);
    assert_eq!(t.asked(), [Ask::Finish]);
}

#[test]
fn in_a_terminal_without_releases_a_tap_starts_and_the_next_one_stops() {
    let mut t = Test::new();
    t.press();
    t.records();
    t.wait(8000);
    assert_eq!(t.asked(), [Ask::Start(1)], "nothing is waited for");
    t.press();
    assert_eq!(t.asked(), [], "it may be the first repeat");
    t.wait(250);
    assert_eq!(t.asked(), [Ask::Finish]);
}

#[test]
fn a_lost_release_ends_it_once_the_repeats_stop() {
    let mut t = Test::new();
    t.hold.release_seen();
    t.press();
    t.records();
    t.repeats(2000, KeyEventKind::Repeat);
    t.wait(2900);
    assert_eq!(t.asked(), [Ask::Start(1)]);
    t.wait(200);
    assert_eq!(t.asked(), [Ask::Finish]);

    // Another key ends the keyboard's row; the release will come.
    let mut typing = Test::new();
    typing.hold.release_seen();
    typing.press();
    typing.records();
    typing.repeats(2000, KeyEventKind::Repeat);
    typing.hold.other_key();
    typing.wait(60_000);
    assert_eq!(typing.asked(), [Ask::Start(1)]);
    typing.key(KeyEventKind::Release);
    assert_eq!(typing.asked(), [Ask::Finish]);

    // A keyboard that does not repeat: the next press ends it.
    let mut still = Test::new();
    still.hold.release_seen();
    still.press();
    still.records();
    still.wait(20_000);
    still.press();
    still.wait(250);
    assert_eq!(still.asked(), [Ask::Start(1), Ask::Finish]);
}

#[test]
fn letting_go_before_it_records_or_at_once_throws_it_away_and_says_how_it_works() {
    let mut early = Test::new();
    early.press();
    early.wait(1000);
    early.key(KeyEventKind::Release);
    assert_eq!(
        early.asked(),
        [Ask::Start(1), Ask::Cancel],
        "the microphone was not open yet"
    );
    assert_eq!(early.hold.trouble(), Some(&Trouble::TooShort));

    let mut click = Test::new();
    let ask = click.hold.press_button(BUTTON, click.now);
    assert_eq!(ask, Some(Ask::Start(1)));
    click.records();
    click.wait(299);
    assert_eq!(click.hold.release_button(click.now), Some(Ask::Cancel));
    assert_eq!(click.news(News::Done("late".into())), None, "its words come to nothing");
    assert!(click.hold.clear_message() && !click.hold.shows());
}

#[test]
fn sliding_off_the_button_is_letting_go() {
    let mut t = Test::new();
    t.hold.press_button(BUTTON, t.now);
    t.records();
    t.wait(1000);
    for near in [(88, 26), (94, 26), (91, 25), (91, 27)] {
        assert_eq!(t.hold.slide(Position::from(near), t.now), None, "{near:?}");
    }
    let hold = t.hold.clone();
    for far in [(87, 26), (95, 26), (91, 24), (91, 28)] {
        let mut hold = hold.clone();
        assert_eq!(hold.slide(Position::from(far), t.now), Some(Ask::Finish), "{far:?}");
        assert_eq!(hold.release_button(t.now), None, "once");
    }
    assert_eq!(Hold::default().slide(Position::new(0, 0), t.now), None);
}

#[test]
fn leaving_the_window_ends_it_and_keeps_the_words() {
    let mut t = Test::new();
    assert_eq!(t.hold.left(t.now), None, "nothing is recorded");
    t.press();
    t.records();
    t.wait(1000);
    assert_eq!(t.hold.left(t.now), Some(Ask::Finish));
    assert_eq!(t.hold.trouble(), Some(&Trouble::Left));
    t.key(KeyEventKind::Release);
    assert_eq!(t.asked(), [Ask::Start(1)]);
    assert_eq!(t.news(News::Done("half".into())).as_deref(), Some("half"));
    assert_eq!(
        t.hold.trouble(),
        Some(&Trouble::Left),
        "beside the words, until the next key"
    );
}

#[test]
fn esc_throws_the_recording_away_while_it_records_and_while_it_is_written() {
    let mut t = Test::new();
    assert_eq!(t.hold.cancel(), None, "Esc is the prompt's when nothing is recorded");
    t.press();
    t.records();
    t.repeats(1000, KeyEventKind::Repeat);
    assert_eq!(t.hold.cancel(), Some(Ask::Cancel));
    t.repeats(1000, KeyEventKind::Repeat);
    t.key(KeyEventKind::Release);
    assert_eq!(t.asked(), [Ask::Start(1)], "the key is still down: no new recording");
    assert!(!t.hold.shows());
    t.wait(1000);
    t.press();
    t.records();
    t.wait(1000);
    t.key(KeyEventKind::Release);
    assert_eq!(t.asked(), [Ask::Start(2), Ask::Finish]);
    t.press();
    assert_eq!(t.asked(), [], "a press while it is written down is not a new one");
    assert_eq!(t.hold.cancel(), Some(Ask::Cancel));
    assert_eq!(t.news(News::Done("late".into())), None);
}

#[test]
fn a_recording_that_ended_by_itself_says_why_and_the_key_starts_the_next_one() {
    let mut t = Test::new();
    t.press();
    t.records();
    t.wait(1000);
    t.news(News::Ended(Trouble::TooLong));
    assert_eq!(t.hold.phase(), Phase::Writing);
    assert_eq!(t.news(News::Done("all of it".into())).as_deref(), Some("all of it"));
    assert_eq!(t.hold.trouble(), Some(&Trouble::TooLong));
    // No release came, as in a terminal that reports none.
    t.wait(5000);
    t.press();
    assert_eq!(t.asked(), [Ask::Start(1), Ask::Start(2)]);
}

#[test]
fn with_the_speech_server_gone_the_live_words_are_kept() {
    let record = || {
        let mut t = Test::new();
        t.press();
        t.records();
        t.wait(1000);
        t.news(News::Live("so far".into()));
        assert_eq!(t.hold.live(), "so far");
        t.key(KeyEventKind::Release);
        t.news(News::Waits);
        assert!(t.hold.waits());
        t
    };
    let mut lost = record();
    assert_eq!(lost.news(News::Nothing(Trouble::NotWritten)).as_deref(), Some("so far"));
    assert_eq!(lost.hold.trouble(), Some(&Trouble::NotWritten));
    let mut none = record();
    assert_eq!(
        none.news(News::Nothing(Trouble::NoWords)),
        None,
        "the last word of the recogniser"
    );
}

#[test]
fn why_nothing_is_heard_is_said_and_taken_back() {
    let mut t = Test::new();
    t.press();
    t.records();
    t.news(News::Hearing(Some(Trouble::NoSound)));
    assert_eq!(t.hold.trouble(), Some(&Trouble::NoSound));
    t.news(News::Hearing(None));
    assert_eq!(t.hold.trouble(), None);
    for level in 0..20 {
        t.news(News::Level { level, ms: 2500 });
    }
    assert_eq!(t.hold.levels().collect::<Vec<_>>(), (8..20).collect::<Vec<u8>>());
    assert_eq!((t.hold.levels().len(), t.hold.ms()), (METER, 2500));
}

#[test]
fn the_words_stand_apart_from_what_is_around_the_cursor() {
    assert_eq!(for_prompt("", "hello", ""), "[TRANSCRIBED] hello");
    assert_eq!(for_prompt("fix", "hello", "now"), " [TRANSCRIBED] hello ");
    assert_eq!(for_prompt("fix ", "hello", "\nnow"), "[TRANSCRIBED] hello");
}

#[test]
fn every_trouble_has_words() {
    for trouble in [
        Trouble::NoSound,
        Trouble::Quiet,
        Trouble::NoWords,
        Trouble::TooShort,
        Trouble::NoMicrophone,
        Trouble::MicrophoneStopped,
        Trouble::TooLong,
        Trouble::ServiceDown,
        Trouble::NotWritten,
        Trouble::Left,
    ] {
        let (title, detail) = trouble.words();
        assert!(!title.is_empty() && detail.ends_with(['.', '?']), "{trouble:?}");
    }
    assert_eq!(Trouble::Other("why".into()).words(), ("why".to_owned(), ""));
}

#[test]
fn a_hold_of_three_tenths_of_a_second_counts_and_the_terminal_is_remembered() {
    let mut t = Test::new();
    t.press();
    t.records();
    t.wait(300);
    t.key(KeyEventKind::Release);
    assert_eq!(t.asked(), [Ask::Start(1), Ask::Finish]);
    t.news(News::Done("one".into()));
    t.wait(1000);
    t.press();
    assert!(t.hold.ends_on_release(), "it has reported a release before");
}

#[test]
fn a_keyboard_that_repeats_at_once_holds_the_key_too() {
    let mut t = Test::new();
    t.press();
    t.records();
    t.wait(200);
    t.press();
    t.wait(400);
    assert_eq!(t.asked(), [Ask::Start(1)], "held: the next repeats are late");
    t.wait(300);
    assert_eq!(t.asked(), [Ask::Finish]);
}

#[test]
fn another_key_in_a_terminal_without_releases_ends_the_row() {
    let mut t = Test::new();
    t.press();
    t.records();
    t.repeats(1000, KeyEventKind::Press);
    t.hold.other_key();
    t.wait(700);
    assert_eq!(t.asked(), [Ask::Start(1), Ask::Finish]);
}

#[test]
fn the_presses_of_a_key_still_down_after_esc_start_nothing() {
    let mut t = Test::new();
    t.press();
    t.records();
    t.repeats(1000, KeyEventKind::Press);
    assert_eq!(t.hold.cancel(), Some(Ask::Cancel));
    for _ in 0..20 {
        t.press();
        t.wait(40);
    }
    assert_eq!(t.asked(), [Ask::Start(1)]);
    t.wait(650);
    t.press();
    assert_eq!(t.asked(), [], "it may still be the row");
    t.wait(701);
    t.press();
    assert_eq!(t.asked(), [Ask::Start(2)]);
}

#[test]
fn news_of_another_recording_is_not_this_ones_and_no_words_are_none() {
    let mut t = Test::new();
    t.press();
    t.records();
    let id = t.hold.id + 1;
    let news = News::Done("not mine".into());
    assert_eq!(t.hold.report(Report { id, news }), None);
    assert_eq!(t.hold.phase(), Phase::Recording);
    assert_eq!(
        t.news(News::Nothing(Trouble::NotWritten)),
        None,
        "there were no live words"
    );
}

#[test]
fn a_press_right_after_a_recording_that_ended_by_itself_may_be_the_same_hold() {
    for (ms, asks) in [(700, vec![]), (701, vec![Ask::Start(2)])] {
        let mut t = Test::new();
        t.press();
        t.records();
        t.news(News::Nothing(Trouble::NoMicrophone));
        t.asked();
        t.wait(ms);
        t.press();
        assert_eq!(t.asked(), asks, "{ms} ms after the last one");
    }
}

proptest! {
    /// Whatever the terminal sends: every microphone that was opened is closed once, and none stays open after the key
    /// and the button were let go, the window was left or Esc was pressed.
    #[test]
    fn every_open_microphone_is_closed(steps in proptest::collection::vec((0u8..10, 0u64..2000), 1..60)) {
        let mut t = Test::new();
        for (step, ms) in steps {
            let ask = match step {
                0 => { t.press(); None }
                1 => { t.key(KeyEventKind::Repeat); None }
                2 => { t.key(KeyEventKind::Release); None }
                3 => t.hold.press_button(BUTTON, t.now),
                4 => t.hold.release_button(t.now),
                5 => t.hold.left(t.now),
                6 => t.hold.cancel(),
                7 => { t.hold.other_key(); None }
                8 => { t.news(News::Level { level: 9, ms: 9 }); None }
                _ => { t.news(News::Done("x".into())); None }
            };
            t.asks.extend(ask);
            t.wait(ms);
        }
        let ask = t.hold.left(t.now);
        t.asks.extend(ask);
        prop_assert!(!t.hold.is_open());
        let mut open = false;
        for ask in &t.asks {
            match ask {
                Ask::Start(_) => { open = true; }
                Ask::Finish => { prop_assert!(open); open = false; }
                Ask::Cancel => open = false,
            }
        }
        // A recording can also be closed by the host's last word (step 9), which asks for nothing.
    }
}
