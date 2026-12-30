//! The start's screen while the engine loads, in a pty: the boot animation, and the loading bar where it is off. It keeps
//! moving until the prompt is there, for a start and for a `/restart`, and what is typed meanwhile is in the prompt.
//!
//! Unix only: a restart execs, and the frames are sampled faster than a `ConPTY` repaints.

#![cfg(unix)]

use std::thread;
use std::time::{Duration, Instant};

use spidair_testkit::mock_anthropic::Reply;

use crate::interactive_pty::{Harness, MODEL, Term, WAIT};
use crate::restart_pty::big_session;

/// The session these starts load: the debug build reads it for a second or more.
const SESSION_BYTES: usize = 60 << 20;
/// The longest time the screen may stand still.
const STILL: Duration = Duration::from_millis(300);
/// How long a start may take.
const START: Duration = Duration::from_secs(60);
/// The animation on, in a terminal that draws the mascot.
const ANIMATED: &[(&str, &str)] = &[("SPIDAIR_BOOT", "1"), ("SPIDAIR_GLYPHS", "nerd")];
/// The loading bar: no animation.
const BAR: &[(&str, &str)] = &[("SPIDAIR_BOOT", "0")];

/// Samples the screen until `done`; the longest time it did not change, and what stood still.
fn longest_still(term: &Term, done: impl Fn(&str) -> bool) -> (Duration, String) {
    let begun = Instant::now();
    let mut last = (Instant::now(), term.screen());
    let mut longest = (Duration::ZERO, String::new());
    loop {
        let screen = term.screen();
        if screen != last.1 {
            last = (Instant::now(), screen);
        }
        if last.0.elapsed() > longest.0 {
            longest = (last.0.elapsed(), last.1.clone());
        }
        if done(&last.1) {
            return longest;
        }
        assert!(begun.elapsed() < START, "the prompt never came:\n{}", last.1);
        thread::sleep(Duration::from_millis(10));
    }
}

/// Waits until the screen shows `text`, while a load is under way: the load may take longer than [`WAIT`], and the screen
/// has to keep changing (progress is shown) with no still stretch of [`WAIT`]. It is bounded by [`START`] altogether, so
/// a load that hangs with a moving clock still fails.
fn wait_while_loading(term: &Term, text: &str) -> String {
    let begun = Instant::now();
    let mut last = Instant::now();
    let mut screen = term.screen();
    loop {
        if screen.contains(text) {
            return screen;
        }
        assert!(
            begun.elapsed() < START,
            "{text:?} not shown within {START:?}:\n{screen}"
        );
        assert!(last.elapsed() < WAIT, "{text:?} not shown while loading:\n{screen}");
        thread::sleep(Duration::from_millis(10));
        let next = term.screen();
        if next != screen {
            screen = next;
            last = Instant::now();
        }
    }
}

fn loads_without_a_still_moment(env: &[(&str, &str)], names: &str) {
    let h = Harness::new(vec![Reply::Text("unused".into())]);
    let session = big_session(&h.cwd, SESSION_BYTES).display().to_string();
    let mut term = h.spawn_with(&["--session", &session], env);
    term.wait_for(names);
    let (still, screen) = longest_still(&term, |screen| screen.contains(MODEL));
    assert!(still < STILL, "the start stood still for {still:?}:\n{screen}");
    // The same from the Enter of a restart to the new engine's prompt.
    term.type_line(&format!("/restart {}", h.second_build().display()));
    let (still, screen) = longest_still(&term, |screen| screen.contains(names));
    assert!(still < STILL, "the old engine stood still for {still:?}:\n{screen}");
    let (still, screen) = longest_still(&term, |screen| screen.contains(MODEL));
    assert!(still < STILL, "the restart stood still for {still:?}:\n{screen}");
    term.quit();
}

#[test]
fn the_loading_bar_moves_until_the_prompt_is_there_at_a_start_and_a_restart() {
    loads_without_a_still_moment(BAR, "Loading session (");
}

#[test]
fn the_animation_moves_until_the_prompt_is_there_at_a_start_and_a_restart() {
    loads_without_a_still_moment(ANIMATED, " %");
}

/// A key does not wait for the loading and is not lost to it: it shows in the prompt of the first screen.
#[test]
fn what_is_typed_while_the_engine_loads_is_in_the_prompt() {
    for env in [ANIMATED, BAR] {
        let h = Harness::new(vec![Reply::Text("unused".into())]);
        let session = big_session(&h.cwd, SESSION_BYTES).display().to_string();
        let mut term = h.spawn_with(&["--session", &session], env);
        term.wait_for(" %");
        term.send(b"typed early");
        assert!(!term.screen().contains(MODEL), "it still loads:\n{}", term.screen());
        let shown = wait_while_loading(&term, "typed early");
        assert!(shown.contains(MODEL), "in the app's prompt:\n{shown}");
        term.quit();
    }
}
