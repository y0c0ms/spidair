//! The wait of a model request on the screen: its notice, the countdown in the prompt frame, the queue's hint, and Esc.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::footer::FooterData;
use spidair_types::{AgentEvent, RequestWait, WaitReason, ids};

fn wait(reason: WaitReason) -> RequestWait {
    RequestWait {
        reason,
        attempt: 1,
        since: ids::now_ms(),
        next_try: ids::now_ms() + 900_000,
        until: (reason == WaitReason::UsageLimit).then(|| ids::now_ms() + 7_200_000),
        window: (reason == WaitReason::UsageLimit).then(|| "5-hour".to_owned()),
        status: Some(if reason == WaitReason::UsageLimit { 429 } else { 403 }),
        message: r#"429 {"error":{"message":"the provider's own words"}}"#.into(),
    }
}

fn running(reason: WaitReason, now: Instant) -> App {
    running_with(wait(reason), now)
}

fn running_with(wait: RequestWait, now: Instant) -> App {
    let mut app = App::new(Theme::default());
    app.handle_agent(&AgentEvent::AgentStart, now);
    app.handle_agent(&AgentEvent::RequestWait { wait }, now);
    app
}

fn esc(app: &mut App, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)), now)
}

/// The screen as one line, so a wrapped sentence reads as one.
fn flat(app: &mut App, width: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, 30)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    let text: String = term
        .backend()
        .buffer()
        .content()
        .chunks(usize::from(width))
        .flat_map(|row| {
            row.iter()
                .map(|cell| cell.symbol().to_owned())
                .chain(std::iter::once(" ".to_owned()))
                .collect::<Vec<_>>()
        })
        .collect();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn a_wait_says_what_it_waits_for_at_a_wide_and_a_narrow_size() {
    let now = Instant::now();
    for width in [120, 60] {
        let mut app = running(WaitReason::UsageLimit, now);
        let screen = flat(&mut app, width);
        assert!(
            screen.contains("5-hour usage limit reached. Waiting until"),
            "{width}:\n{screen}"
        );
        assert!(
            screen.contains("then this turn continues by itself."),
            "{width}:\n{screen}"
        );
        assert!(screen.contains("Esc stops waiting;"), "{width}:\n{screen}");
        assert!(screen.contains("the provider's own words"), "{width}:\n{screen}");
    }
    let mut app = running(WaitReason::UsageLimit, now);
    let screen = flat(&mut app, 120);
    assert!(
        screen.contains("5-hour usage limit · resumes"),
        "the frame counts down:\n{screen}"
    );
}

#[test]
fn a_check_that_is_refused_again_changes_the_notice_and_the_end_replaces_it() {
    let now = Instant::now();
    let mut app = running(WaitReason::UsageLimit, now);
    let again = RequestWait {
        attempt: 2,
        message: r#"429 {"error":{"message":"refused a second time"}}"#.into(),
        ..wait(WaitReason::UsageLimit)
    };
    app.handle_agent(&AgentEvent::RequestWait { wait: again }, now);
    let screen = flat(&mut app, 120);
    assert_eq!(screen.matches("Waiting until").count(), 1, "one notice:\n{screen}");
    assert!(screen.contains("refused a second time"), "the new refusal:\n{screen}");
    assert!(
        !screen.contains("the provider's own words"),
        "not the old one:\n{screen}"
    );
    let end = AgentEvent::RequestWaitEnd {
        resumed: true,
        waited_ms: 7_200_000,
    };
    app.handle_agent(&end, now);
    let screen = flat(&mut app, 120);
    assert!(
        screen.contains("Waited 2h 0m for the 5-hour usage limit. The turn continued."),
        "{screen}"
    );
    assert!(
        !screen.contains("Waiting until") && !screen.contains("resumes"),
        "{screen}"
    );
}

#[test]
fn one_escape_ends_the_wait_also_with_text_in_the_prompt() {
    let now = Instant::now();
    let mut app = running(WaitReason::Refused, now);
    for c in "a draft".chars() {
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)), now);
    }
    assert_eq!(esc(&mut app, now), Some(AppCommand::EndWait));
    assert!(flat(&mut app, 120).contains("a draft"), "the text stays");
}

#[test]
fn after_the_wait_one_escape_only_arms_the_stop_again() {
    let now = Instant::now();
    let mut app = running(WaitReason::UsageLimit, now);
    let end = AgentEvent::RequestWaitEnd {
        resumed: true,
        waited_ms: 5_000,
    };
    app.handle_agent(&end, now);
    assert_eq!(esc(&mut app, now), Some(AppCommand::InterruptTools));
}

#[test]
fn messages_queued_while_it_waits_say_when_they_are_sent() {
    let now = Instant::now();
    let mut app = running(WaitReason::UsageLimit, now);
    let queue = AgentEvent::QueueUpdate {
        steering: vec!["one more thing".into()],
        follow_up: Vec::new(),
    };
    app.handle_agent(&queue, now);
    let screen = flat(&mut app, 120);
    assert!(screen.contains("Steering: one more thing"), "{screen}");
    assert!(
        screen.contains("↳ sent when the wait ends · esc stops waiting"),
        "{screen}"
    );
}

#[test]
fn a_narrow_frame_keeps_the_countdown_without_its_subject() {
    let mut app = running(WaitReason::UsageLimit, Instant::now());
    app.handle_agent(
        &AgentEvent::QueueUpdate {
            steering: vec!["x".into()],
            follow_up: Vec::new(),
        },
        Instant::now(),
    );
    let screen = flat(&mut app, 50);
    assert!(screen.contains("resumes "), "{screen}");
    assert!(!screen.contains("limit · resumes"), "{screen}");
    assert!(
        screen.contains("esc stops waiting"),
        "the queue's hint keeps its point:\n{screen}"
    );
}

/// A reset on another day has a longer text (`Thu 24 Dec 01:02`): a narrow frame still says how long it takes. (The test above met it only
/// in the last two hours of a day.)
#[test]
fn a_narrow_frame_keeps_the_countdown_of_a_reset_on_another_day() {
    let days = 3 * 86_400_000;
    let far = RequestWait {
        next_try: ids::now_ms() + days,
        until: Some(ids::now_ms() + days),
        ..wait(WaitReason::UsageLimit)
    };
    for width in [40, 50, 60] {
        let mut app = running_with(far.clone(), Instant::now());
        let screen = flat(&mut app, width);
        assert!(
            screen.contains("resumes ") && screen.contains("in 3d 0h"),
            "{width}:\n{screen}"
        );
    }
    let mut app = running_with(far, Instant::now());
    let screen = flat(&mut app, 140);
    assert!(
        screen.contains("5-hour usage limit · resumes ") && screen.contains("(in 3d 0h)"),
        "{screen}"
    );
}

/// A resume planned after a usage limit, while the agent is idle: one Esc at the empty prompt cancels it. While a run
/// goes on, the first Esc is the run's: it interrupts the tools.
#[test]
fn one_escape_cancels_a_planned_resume_only_while_idle() {
    let now = Instant::now();
    let planned = || {
        UiRequest::SetFooterData(Box::new(FooterData {
            resume_pending: true,
            ..FooterData::default()
        }))
    };
    let mut app = App::new(Theme::default());
    app.handle_ui(planned(), now);
    assert_eq!(esc(&mut app, now), Some(AppCommand::EndWait));

    let mut app = App::new(Theme::default());
    app.handle_ui(planned(), now);
    app.handle_agent(&AgentEvent::AgentStart, now);
    assert_eq!(
        esc(&mut app, now),
        Some(AppCommand::InterruptTools),
        "the run's Esc, not the planned resume's"
    );
}
