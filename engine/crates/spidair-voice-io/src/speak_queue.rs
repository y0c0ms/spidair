//! Which sentence is synthesised next (operator, 2026-12-22: an answer was heard long after it showed). One request is in
//! flight at a time: a CPU speech server shares its cores between requests, so four sentences asked at once all came after
//! the time of all four (3.2 s against 1.4 s for the first of them, measured 2026-12-24). Speech asked for goes ahead of
//! the phrases rendered in advance, and short phrases are kept, so an acknowledgement plays at once.

use std::collections::{HashMap, VecDeque};

/// What a speech service that was idle is asked for while the user still speaks: its first sentence after a while takes
/// seconds. Nobody hears it, and it is not kept.
pub(crate) const WARM_UP: &str = "Ready.";

/// A sentence to synthesise: for a generation that plays, or (`None`) only to have it ready.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Request {
    pub(crate) generation: Option<u64>,
    pub(crate) text: String,
    pub(crate) voice: String,
    pub(crate) speed: f64,
    /// It goes ahead of the sentences that wait for their audio, or not at all (an acknowledgement).
    pub(crate) ahead: bool,
}

/// The synthesised audio of a sentence: the PCM and the word ends the service gave.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Audio {
    pub(crate) pcm: Vec<i16>,
    pub(crate) word_ends_ms: Option<Vec<u64>>,
}

/// What to do next.
#[derive(Debug, PartialEq)]
pub(crate) enum Next {
    /// The audio is kept already: queue it for the generation.
    Play(u64, Audio),
    /// Ask the speech service.
    Ask(Request),
    /// An acknowledgement that is not ready: by the time it was, nobody would need it.
    Skip(u64),
}

type Key = (String, String, u64);

fn key(request: &Request) -> Key {
    (request.text.clone(), request.voice.clone(), request.speed.to_bits())
}

/// The request the speech service works on, by its generation (`None`: a phrase rendered in advance).
#[derive(Debug, PartialEq, Eq)]
struct Flight(Option<u64>);

/// The sentences waiting for the speech service, and the kept phrases.
#[derive(Debug, Default)]
pub(crate) struct SpeakQueue {
    waiting: VecDeque<Request>,
    flight: Option<Flight>,
    kept: HashMap<Key, Audio>,
}

impl SpeakQueue {
    pub(crate) fn push(&mut self, request: Request) {
        self.waiting.push_back(request);
    }

    /// The next step, if one can be taken now. What is kept waits for no request (operator, 2026-12-27: no
    /// acknowledgement was heard while the service took seconds for each sentence), but it does not overtake a sentence
    /// unless it is to go ahead. Else nothing while a request is in flight; speech for a generation goes first, in the
    /// order asked.
    pub(crate) fn next(&mut self) -> Option<Next> {
        if let Some(at) = self.waiting.iter().position(|r| r.ahead) {
            let request = self.waiting.remove(at)?;
            let generation = request.generation?;
            return Some(match self.kept.get(&key(&request)) {
                Some(audio) => Next::Play(generation, audio.clone()),
                None => Next::Skip(generation),
            });
        }
        if self.flight == Some(Flight(None))
            && let Some(at) = self.waiting.iter().position(|r| r.generation.is_some())
            && let Some(audio) = self.waiting.get(at).and_then(|r| self.kept.get(&key(r))).cloned()
        {
            return Some(Next::Play(self.waiting.remove(at)?.generation?, audio));
        }
        while self.flight.is_none() {
            let at = self.waiting.iter().position(|r| r.generation.is_some()).unwrap_or(0);
            let request = self.waiting.remove(at)?;
            match (self.kept.get(&key(&request)), request.generation) {
                (Some(audio), Some(generation)) => return Some(Next::Play(generation, audio.clone())),
                (Some(_), None) => {}
                (None, _) => {
                    self.flight = Some(Flight(request.generation));
                    return Some(Next::Ask(request));
                }
            }
        }
        None
    }

    /// A request came back, with its audio when it can be played. The late answer of a stopped sentence does not end the
    /// request that took its place.
    pub(crate) fn done(&mut self, request: &Request, audio: Option<&Audio>) {
        if self.flight == Some(Flight(request.generation)) {
            self.flight = None;
        }
        // Not a sentence of a reply: those of a long one would take the place of the phrases.
        if let Some(audio) = audio
            && request.generation.is_none()
            && request.text != WARM_UP
        {
            self.kept.insert(key(request), audio.clone());
        }
    }

    /// Whether nothing waits and nothing is asked.
    pub(crate) fn is_idle(&self) -> bool {
        self.flight.is_none() && self.waiting.is_empty()
    }

    /// The phrases are wanted in `voice` at `speed` from now on: those that sound different go, rendered or not.
    pub(crate) fn sounds(&mut self, voice: &str, speed: f64) {
        self.waiting.retain(|request| request.generation.is_some());
        self.kept
            .retain(|(_, of, at), _| *of == voice && *at == speed.to_bits());
    }

    /// Keeps the audio of a phrase that was rendered before (see [`crate::phrases`]).
    pub(crate) fn keep(&mut self, request: &Request, audio: Audio) {
        self.kept.insert(key(request), audio);
    }

    /// Drops the waiting sentences of a stopped generation. Its request in flight is not waited for: a speech service that
    /// hangs on it would hold back the next answer until the request times out.
    pub(crate) fn stop(&mut self, generation: u64) {
        if self.flight == Some(Flight(Some(generation))) {
            self.flight = None;
        }
        self.waiting.retain(|r| r.generation != Some(generation));
    }
}

#[cfg(test)]
mod tests {
    use super::{Audio, Next, Request, SpeakQueue};

    fn request(generation: Option<u64>, text: &str) -> Request {
        Request {
            generation,
            text: text.to_owned(),
            voice: "v".to_owned(),
            speed: 1.0,
            ahead: false,
        }
    }

    fn audio() -> Audio {
        Audio {
            pcm: vec![1; 8],
            word_ends_ms: None,
        }
    }

    #[test]
    fn one_sentence_is_asked_at_a_time_in_the_order_spoken() {
        let mut queue = SpeakQueue::default();
        queue.push(request(Some(1), "First."));
        queue.push(request(Some(2), "Second."));
        assert_eq!(queue.next(), Some(Next::Ask(request(Some(1), "First."))));
        assert_eq!(queue.next(), None, "the second waits for the first");
        queue.done(&request(Some(1), "First."), Some(&audio()));
        assert_eq!(queue.next(), Some(Next::Ask(request(Some(2), "Second."))));
    }

    #[test]
    fn speech_goes_ahead_of_rendering_in_advance_and_kept_phrases_play_at_once() {
        let mut queue = SpeakQueue::default();
        queue.push(request(None, "Checking."));
        queue.push(request(None, "On it."));
        queue.push(request(Some(1), "The answer."));
        assert_eq!(queue.next(), Some(Next::Ask(request(Some(1), "The answer."))));
        queue.done(&request(Some(1), "The answer."), None);
        assert_eq!(queue.next(), Some(Next::Ask(request(None, "Checking."))));
        queue.done(&request(None, "Checking."), Some(&audio()));
        queue.push(request(Some(2), "Checking."));
        assert_eq!(
            queue.next(),
            Some(Next::Play(2, audio())),
            "no request for a kept phrase"
        );
    }

    /// The operator heard no acknowledgement: it waited behind a sentence that took 3 to 12 seconds.
    #[test]
    fn an_acknowledgement_goes_ahead_when_it_is_ready_and_not_at_all_when_it_is_not() {
        let ahead = |generation, text: &str| Request {
            ahead: true,
            ..request(Some(generation), text)
        };
        let mut queue = SpeakQueue::default();
        queue.keep(&request(None, "Checking."), audio());
        queue.push(request(Some(1), "The answer."));
        assert!(matches!(queue.next(), Some(Next::Ask(_))));
        queue.push(request(Some(2), "And more."));
        queue.push(ahead(3, "Checking."));
        assert_eq!(queue.next(), Some(Next::Play(3, audio())));
        queue.push(ahead(4, "One moment."));
        assert_eq!(queue.next(), Some(Next::Skip(4)));
        // A sentence of the reply that is kept keeps its place.
        queue.push(request(Some(5), "Checking."));
        assert_eq!(queue.next(), None, "the answer is still being made");
        queue.done(&request(Some(1), "The answer."), Some(&audio()));
        assert_eq!(queue.next(), Some(Next::Ask(request(Some(2), "And more."))));
        queue.done(&request(Some(2), "And more."), None);
        assert_eq!(queue.next(), Some(Next::Play(5, audio())));
        assert!(queue.is_idle());
        // Behind a phrase that is only rendered in advance it does not wait.
        queue.push(request(None, "On it."));
        assert!(!queue.is_idle(), "one waits");
        assert!(matches!(queue.next(), Some(Next::Ask(_))));
        assert!(!queue.is_idle(), "one is asked");
        queue.push(request(Some(6), "Checking."));
        assert_eq!(queue.next(), Some(Next::Play(6, audio())));
        queue.push(request(Some(7), "Not kept."));
        assert_eq!(queue.next(), None);
    }

    /// The sentences of a long reply filled the place of the phrases, and none was ready after a new speed.
    #[test]
    fn phrases_are_kept_and_sentences_are_not_until_they_sound_different() {
        let mut queue = SpeakQueue::default();
        let ready = |queue: &mut SpeakQueue, text: &str, speed: f64| {
            queue.push(Request {
                ahead: true,
                speed,
                ..request(Some(9), text)
            });
            matches!(queue.next(), Some(Next::Play(..)))
        };
        queue.done(&request(None, "Checking."), Some(&audio()));
        queue.done(&request(Some(1), "It is done."), Some(&audio()));
        queue.sounds("v", 1.0);
        assert!(ready(&mut queue, "Checking.", 1.0));
        assert!(!ready(&mut queue, "It is done.", 1.0));
        queue.push(request(None, "On it."));
        queue.push(request(Some(2), "The answer."));
        queue.sounds("v", 1.5);
        assert!(!ready(&mut queue, "Checking.", 1.0), "of the old speed");
        assert_eq!(queue.next(), Some(Next::Ask(request(Some(2), "The answer."))));
        queue.done(&request(Some(2), "The answer."), None);
        assert_eq!(queue.next(), None, "nor is a phrase rendered for it");
        queue.done(&request(None, "Checking."), Some(&audio()));
        queue.sounds("w", 1.0);
        assert!(!ready(&mut queue, "Checking.", 1.0), "nor one of another voice");
    }

    #[test]
    fn a_stopped_generation_is_not_synthesised() {
        let mut queue = SpeakQueue::default();
        queue.push(request(Some(1), "First."));
        queue.push(request(Some(2), "Second."));
        queue.stop(2);
        assert!(matches!(queue.next(), Some(Next::Ask(_))));
        queue.done(&request(Some(1), "First."), None);
        assert_eq!(queue.next(), None);
    }

    /// The user interrupts while the speech service hangs on a sentence: the next answer waited for that request to end.
    #[test]
    fn a_stopped_sentence_in_flight_does_not_hold_back_the_next_answer() {
        let mut queue = SpeakQueue::default();
        queue.push(request(Some(1), "First."));
        assert!(matches!(queue.next(), Some(Next::Ask(_))));
        queue.push(request(Some(2), "Second."));
        queue.push(request(Some(3), "Third."));
        queue.stop(3);
        assert_eq!(
            queue.next(),
            None,
            "a stop of another sentence leaves the request in flight"
        );
        queue.stop(1);
        queue.push(request(Some(4), "Fourth."));
        assert_eq!(queue.next(), Some(Next::Ask(request(Some(2), "Second."))));
        queue.done(&request(Some(1), "First."), None);
        assert_eq!(queue.next(), None, "the late answer is not the one in flight");
        queue.done(&request(Some(2), "Second."), None);
        assert_eq!(queue.next(), Some(Next::Ask(request(Some(4), "Fourth."))));
    }
}
