//! The approval questions a voice session answers by voice (design 10.1 to 10.3; VM-72 to VM-79). A question is asked on the
//! screen and by voice at once: the first answer is the answer, and the other question is dropped. While it is on screen the
//! reply does not sound: the sentences handed over play first, then the question is read and listened for. An utterance is
//! an answer to it when it began in the question's window (between its opening and its close), so a late transcript of an
//! utterance from before cannot be the answer. The user's words that began outside every window go to the agent as before.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use spidair_approve::voice::{LogSink, VoiceBridge, VoiceLine, VoiceStatus};
use spidair_approve::{Answer, AskBridge, AskRequest};
use spidair_tui::voice::strip::SpeechEvent;
use spidair_types::BoxFuture;
use spidair_voice::question::Heard;
use tokio::sync::{Notify, oneshot};

use super::talk::Act;
use super::{Live, Voice};

/// The utterances kept while their final is awaited: a final that never comes must not grow the list without end.
const KEPT: usize = 8;
/// The question windows kept: one per approval question of the session.
const WINDOWS_KEPT: usize = 16;

/// The channel's clock, in ms: the time since the first call in this process.
pub(super) fn clock_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    u64::try_from(START.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// When an utterance began, on the clock, and whether the reply sounded when it began.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Begun {
    pub(super) at: u64,
    pub(super) over_speech: bool,
}

/// A question on screen: the utterances for it, and the senders of the lines it said, by generation. A sender gets whether
/// the line was played to its end.
#[derive(Default)]
pub(super) struct Asking {
    heard: VecDeque<Heard>,
    says: HashMap<u64, oneshot::Sender<bool>>,
    notify: Arc<Notify>,
}

/// An utterance the helper started: its id (the helper's `utt`) and when it began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Start {
    utt: u64,
    begun: Begun,
}

/// The helper's utterances by their ids, and the question windows of the session.
pub(super) struct Questions {
    /// The clock when the helper opened: the helper's own times are from there.
    base: u64,
    /// The utterances started and not answered yet, oldest first. Bounded: when it is full the oldest goes, and its final
    /// then has no start to match.
    starts: VecDeque<Start>,
    /// From the opening of a question to its close (`None` while it is on screen).
    windows: Vec<(u64, Option<u64>)>,
    asking: Option<Asking>,
}

impl Questions {
    /// The questions of a helper opened at `base` on the clock.
    pub(super) fn new(base: u64) -> Self {
        Self {
            base,
            starts: VecDeque::new(),
            windows: Vec::new(),
            asking: None,
        }
    }

    /// The helper's `speech_start` of utterance `utt` at `t_ms` after its open. `over_speech`: the reply was handed over and
    /// not played yet. Matched by id only: the helper's notices and finals of other utterances may come in any order.
    pub(super) fn begin(&mut self, utt: u64, t_ms: u64, over_speech: bool) {
        self.starts.push_back(Start {
            utt,
            begun: Begun {
                at: self.base.saturating_add(t_ms),
                over_speech,
            },
        });
        if self.starts.len() > KEPT {
            self.starts.pop_front();
        }
    }

    /// The helper's `played` at `t_ms` (on its clock, from its open), read at `now` on this clock: the helper's clock is
    /// set to this one from now on. Starts already stored keep their time; a start after this one is on the same timeline
    /// as the played line, so the question's own listening is compared with the answer's start correctly.
    pub(super) fn rebase(&mut self, now: u64, t_ms: u64) {
        self.base = now.saturating_sub(t_ms);
    }

    /// An utterance ended without words (`not_words`, `other_audio`): it has no final, so its start is over.
    pub(super) fn no_words(&mut self, utt: u64) {
        self.starts.retain(|start| start.utt != utt);
    }

    /// The start of the utterance `utt` a final belongs to, which is then taken: a final without an id, or with an id
    /// whose start is not known, has none.
    pub(super) fn final_of(&mut self, utt: Option<u64>) -> Option<Begun> {
        let at = self.starts.iter().position(|start| Some(start.utt) == utt)?;
        self.starts.remove(at).map(|start| start.begun)
    }

    /// Whether a question is on screen.
    pub(super) fn asking(&self) -> bool {
        self.asking.is_some()
    }

    /// Whether a question was ever opened in this session (a window exists).
    pub(super) fn windowed(&self) -> bool {
        !self.windows.is_empty()
    }

    /// Whether an utterance that began at `at` began while a question was on screen.
    pub(super) fn in_window(&self, at: u64) -> bool {
        self.windows
            .iter()
            .any(|(open, close)| at >= *open && close.is_none_or(|close| at < close))
    }

    /// A line of the question was played (`done`) or stopped: its sender resolves the question's `say`.
    pub(super) fn played(&mut self, generation: u64, done: bool) {
        if let Some(sender) = self.asking.as_mut().and_then(|asking| asking.says.remove(&generation)) {
            sender.send(done).ok();
        }
    }
}

impl Live {
    /// A question opened at `at`: its utterances go to it from now on, and the reply does not sound until it closes.
    pub(super) fn ask_open(&mut self, at: u64) {
        let mut acts = Vec::new();
        self.talk.open_question(Instant::now(), &mut acts);
        self.run(acts);
        self.questions.windows.push((at, None));
        if self.questions.windows.len() > WINDOWS_KEPT {
            self.questions.windows.remove(0);
        }
        self.questions.asking = Some(Asking::default());
    }

    /// A line of the question: its generation's sender, which resolves when the line is played or stopped.
    pub(super) fn ask_say(&mut self, text: &str, now: Instant) -> Option<oneshot::Receiver<bool>> {
        self.questions.asking.as_ref()?;
        let mut acts = Vec::new();
        self.talk.ask_say(text, now, &mut acts);
        let generation = acts.iter().find_map(|act| match act {
            Act::Speak { generation, .. } => Some(*generation),
            _ => None,
        })?;
        self.run(acts);
        let (sender, receiver) = oneshot::channel();
        self.questions.asking.as_mut()?.says.insert(generation, sender);
        Some(receiver)
    }

    /// The result of the question: said after it, and not waited for.
    pub(super) fn ask_tell(&mut self, text: &str, now: Instant) {
        let mut acts = Vec::new();
        self.talk.say_line(text, now, &mut acts);
        self.run(acts);
    }

    /// The question is over: its own lines that still wait are stopped, the reply goes on, and the lines that were not
    /// played resolve as stopped.
    pub(super) fn ask_close(&mut self, at: u64, now: Instant) {
        if let Some(window) = self.questions.windows.last_mut()
            && window.1.is_none()
        {
            window.1 = Some(at);
        }
        let mut acts = Vec::new();
        acts.push(Act::Show(SpeechEvent::Question(None)));
        self.talk.close_question(now, &mut acts);
        self.run(acts);
        if let Some(asking) = self.questions.asking.take() {
            for (_, sender) in asking.says {
                sender.send(false).ok();
            }
        }
    }

    /// A final of an utterance that began in a question's window. It goes to the question only, and never to the agent
    /// as a prompt; it is read as a low-confidence answer when the reply sounded while it began, and a faint one is
    /// nobody's.
    pub(super) fn answer(&mut self, text: &str, begun: Begun, faint: bool, now: Instant, acts: &mut Vec<Act>) {
        // The reading goes on after an utterance that interrupted it (the barge-in paused it).
        self.talk.go_on(now, acts);
        if faint {
            acts.push(Act::Log("dropped final: faint, during a question".to_owned()));
            return;
        }
        match self.questions.asking.as_mut() {
            Some(asking) => {
                asking.heard.push_back(Heard {
                    text: text.to_owned(),
                    opened_ms: begun.at,
                    low_confidence: begun.over_speech,
                });
                asking.notify.notify_one();
                acts.push(Act::Show(SpeechEvent::Heard(text.to_owned())));
            }
            None => acts.push(Act::Log("dropped final: the question ended first".to_owned())),
        }
    }
}

impl Voice {
    /// The live session's question id, when a question is on screen in it.
    fn question_id(&self) -> Option<u64> {
        self.lock()
            .as_ref()
            .filter(|live| live.questions.asking.is_some())
            .map(|live| live.id)
    }
}

/// What a question's next utterance is, read under the lock.
enum Next {
    Heard(Heard),
    Wait(Arc<Notify>),
    /// The question is gone (voice is off, or its helper ended): it never answers.
    Gone,
}

impl Voice {
    fn next_of(&self, id: u64) -> Next {
        let mut place = self.lock();
        let Some(live) = place.as_mut().filter(|live| live.id == id) else {
            return Next::Gone;
        };
        let Some(asking) = live.questions.asking.as_mut() else {
            return Next::Gone;
        };
        match asking.heard.pop_front() {
            Some(heard) => Next::Heard(heard),
            None => Next::Wait(Arc::clone(&asking.notify)),
        }
    }
}

/// The voice line of the live session. With voice off, a question's speech and listening never resolve: the screen decides
/// alone (the bridge asks the screen then, and drops the voice question).
impl VoiceLine for Voice {
    fn now_ms(&self) -> u64 {
        clock_ms()
    }

    fn open(&self) {
        if let Some(live) = self.lock().as_mut() {
            live.ask_open(clock_ms());
        }
    }

    fn close(&self) {
        if let Some(live) = self.lock().as_mut() {
            live.ask_close(clock_ms(), Instant::now());
        }
    }

    fn say(&self, text: &str) -> BoxFuture<'_, bool> {
        let played = self.lock().as_mut().and_then(|live| live.ask_say(text, Instant::now()));
        Box::pin(async move {
            let Some(played) = played else {
                return std::future::pending().await;
            };
            match played.await {
                Ok(done) => done,
                // the session ended before the line was played: nothing is said and nothing decides
                Err(_) => std::future::pending().await,
            }
        })
    }

    fn tell(&self, text: &str) {
        if let Some(live) = self.lock().as_mut() {
            live.ask_tell(text, Instant::now());
        }
    }

    fn status(&self, status: &VoiceStatus) {
        if let Some(live) = self.lock().as_mut() {
            live.run(vec![Act::Show(SpeechEvent::Question(Some(status.clone())))]);
        }
    }

    fn wait_until(&self, at_ms: u64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(at_ms.saturating_sub(clock_ms()))).await;
        })
    }

    fn next_utterance(&self, until_ms: u64) -> BoxFuture<'_, Option<Heard>> {
        Box::pin(async move {
            match self.question_id() {
                Some(id) => self.heard_before(id, until_ms).await,
                None => std::future::pending().await,
            }
        })
    }
}

impl Voice {
    /// The next utterance of question `id` before `until_ms`; `None` when that time passes first. Never resolves once the
    /// question is gone.
    async fn heard_before(&self, id: u64, until_ms: u64) -> Option<Heard> {
        loop {
            let notify = match self.next_of(id) {
                Next::Heard(heard) => return Some(heard),
                Next::Gone => std::future::pending().await,
                Next::Wait(notify) => notify,
            };
            let now = clock_ms();
            if now >= until_ms {
                return None;
            }
            wait_once(notify, Duration::from_millis(until_ms.saturating_sub(now))).await;
        }
    }
}

/// Waits until `notify` is signalled (an utterance is queued) or `wait` passes.
async fn wait_once(notify: Arc<Notify>, wait: Duration) {
    tokio::select! {
        () = notify.notified() => {}
        () = tokio::time::sleep(wait) => {}
    }
}

/// The approval bridge with voice: a question is asked on `screen` and, while voice is on and away mode is off, by voice
/// too. The first answer is the answer; the other question is dropped.
pub(crate) fn with_voice(
    screen: Arc<dyn AskBridge>,
    host: &Arc<Voice>,
    away: Arc<AtomicBool>,
    log: LogSink,
) -> Arc<dyn AskBridge> {
    Arc::new(ScreenAndVoice {
        screen,
        voice: VoiceBridge::new(Arc::clone(host) as Arc<dyn VoiceLine>, Arc::clone(&away), log),
        host: Arc::clone(host),
        away,
    })
}

struct ScreenAndVoice {
    screen: Arc<dyn AskBridge>,
    voice: VoiceBridge,
    host: Arc<Voice>,
    away: Arc<AtomicBool>,
}

/// How often a question that is not in front looks again whether voice is on and away mode is off. A question in front
/// does not poll: its voice question runs until the front changes or the screen answers.
const VOICE_POLL: Duration = Duration::from_millis(250);

impl AskBridge for ScreenAndVoice {
    fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
        // Not in front until the screen says so: voice never reads a question the screen does not show.
        self.ask_shown(req, tokio::sync::watch::channel(false).0)
    }

    fn ask_shown(&self, req: AskRequest, front: tokio::sync::watch::Sender<bool>) -> BoxFuture<'_, Answer> {
        Box::pin(self.race(req, front))
    }
}

impl ScreenAndVoice {
    /// The screen's question and the voice's, as the front of the screen allows (see [`AskBridge::ask_shown`]).
    async fn race(&self, req: AskRequest, front: tokio::sync::watch::Sender<bool>) -> Answer {
        // The screen's question runs all the time; the voice one only while the screen has this one in front.
        let mut in_front = front.subscribe();
        let mut screen = self.screen.ask_shown(req.clone(), front);
        // A dropped sender means never in front: from then on the screen decides alone.
        let mut alive = true;
        loop {
            let voice_now =
                alive && *in_front.borrow_and_update() && self.host.is_on() && !self.away.load(Ordering::SeqCst);
            if !voice_now {
                tokio::select! {
                    biased;
                    answer = &mut screen => return answer,
                    changed = in_front.changed(), if alive => alive = changed.is_ok(),
                    () = tokio::time::sleep(VOICE_POLL) => {}
                }
                continue;
            }
            // biased: when both are ready, the screen's click is the answer; a front change comes before the voice
            tokio::select! {
                biased;
                answer = &mut screen => return answer,
                changed = in_front.changed() => alive = changed.is_ok(),
                answer = self.voice.ask(req.clone()) => return answer,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_final_takes_the_start_of_its_own_id() {
        let mut questions = Questions::new(100);
        questions.begin(1, 10, false);
        questions.begin(2, 900, true);
        // the second one's final comes first: its id names its start, whatever its voiced ms
        assert_eq!(
            questions.final_of(Some(2)),
            Some(Begun {
                at: 1_000,
                over_speech: true
            })
        );
        assert_eq!(
            questions.final_of(Some(1)),
            Some(Begun {
                at: 110,
                over_speech: false
            })
        );
        assert_eq!(questions.final_of(Some(1)), None, "a final takes its start once");
    }

    #[test]
    fn a_final_without_an_id_or_with_an_unknown_one_is_no_answer() {
        let mut questions = Questions::new(0);
        questions.begin(1, 10, false);
        assert_eq!(questions.final_of(None), None, "no id, no start");
        assert_eq!(questions.final_of(Some(9)), None, "an id that never began");
        assert!(questions.final_of(Some(1)).is_some(), "the start is still there");
    }

    #[test]
    fn a_full_list_drops_the_oldest_start_and_its_final_has_no_match() {
        let mut questions = Questions::new(0);
        questions.begin(1, 10, false);
        for utt in 2..=KEPT as u64 + 1 {
            questions.begin(utt, 100 + utt * 10, false);
        }
        assert_eq!(questions.final_of(Some(1)), None, "the oldest is gone");
        assert!(questions.final_of(Some(2)).is_some(), "the next one stays");
    }

    #[test]
    fn utterances_that_overlap_in_the_list_keep_their_own_starts() {
        // the helper started a second utterance before the first one's final came: both wait, each for its own final
        let mut questions = Questions::new(0);
        questions.begin(1, 10, false);
        questions.begin(2, 500, false);
        assert_eq!(questions.final_of(Some(2)).map(|b| b.at), Some(500));
        assert_eq!(questions.final_of(Some(1)).map(|b| b.at), Some(10));
    }

    #[test]
    fn a_no_words_notice_removes_its_own_start_only() {
        let mut questions = Questions::new(0);
        questions.begin(1, 10, false);
        questions.begin(2, 500, false);
        questions.no_words(1);
        assert_eq!(questions.final_of(Some(1)), None, "its notice came: no final will");
        assert_eq!(questions.final_of(Some(2)).map(|b| b.at), Some(500));
    }

    #[test]
    fn a_played_line_puts_the_helper_clock_on_this_one() {
        // the helper's clock lags 3 s behind this one (a slow start): once its line played, its starts are on this clock
        let mut questions = Questions::new(0);
        questions.begin(1, 1_000, false);
        questions.rebase(10_000, 7_000);
        questions.begin(2, 7_500, false);
        // a start stored before the played line keeps its time; the one 500 ms after it is on this clock
        assert_eq!(questions.final_of(Some(1)).map(|b| b.at), Some(1_000));
        assert_eq!(questions.final_of(Some(2)).map(|b| b.at), Some(10_500));
    }

    #[test]
    fn a_window_holds_the_starts_from_its_opening_to_its_close() {
        let mut questions = Questions::new(0);
        questions.windows.push((100, None));
        assert!(questions.in_window(100));
        assert!(!questions.in_window(99));
        questions.windows.last_mut().expect("window").1 = Some(200);
        assert!(questions.in_window(150));
        assert!(!questions.in_window(200), "a start after the close is the user's again");
    }
}

// The stand-in for the helper is a shell command.
#[cfg(test)]
#[cfg(unix)]
mod dialog_tests {
    use super::super::helper_tests::session;
    use super::super::talk::{Manners, Talk, voice_prompt};
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use spidair_tui::app::{App, AppCommand, UiRequest, approval_bridge};
    use spidair_tui::theme::Theme;
    use spidair_types::VOICE_TAG;
    use spidair_voice::protocol::Event;
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    use std::time::Duration as StdDuration;
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    /// A voice session whose helper takes commands and says nothing; the agent's prompts come out of `prompts`.
    fn voice_session() -> (
        Arc<Voice>,
        UnboundedReceiver<AppCommand>,
        UnboundedSender<AppCommand>,
        UnboundedReceiver<UiRequest>,
    ) {
        let (mut live, shown) = session();
        let (commands, prompts) = unbounded_channel();
        live.link.commands = commands.downgrade();
        let voice = Arc::new(Voice::default());
        *voice.lock() = Some(live);
        (voice, prompts, commands, shown)
    }

    fn approval() -> AskRequest {
        AskRequest {
            tool: "edit".into(),
            pattern: "src".into(),
            summary: "edit `src/a.rs`".into(),
            detail: String::new(),
            offers_session: false,
            deny_focused: false,
            rule: None,
        }
    }

    /// A destructive guard question, as the guard puts it.
    fn rm() -> AskRequest {
        AskRequest {
            tool: "bash".into(),
            pattern: "rm.recursive-force-cwd-self bash rm -rf build-cache".into(),
            summary: "bash `rm -rf build-cache` (rm.recursive-force-cwd-self)".into(),
            detail: String::new(),
            offers_session: true,
            deny_focused: false,
            rule: Some("rm.recursive-force-cwd-self".into()),
        }
    }

    /// The screen: a dialog that waits for a click (`click`), and whose future's drop is seen in `dropped`.
    struct Screen {
        click: std::sync::Mutex<Option<oneshot::Receiver<Answer>>>,
        dropped: Arc<AtomicBool>,
        asked: AtomicUsize,
        /// The fronts of the questions, kept: a sender that is dropped would mean never in front.
        fronts: std::sync::Mutex<Vec<tokio::sync::watch::Sender<bool>>>,
    }

    struct Gone(Arc<AtomicBool>);

    impl Drop for Gone {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    impl AskBridge for Screen {
        fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
            self.ask_shown(req, tokio::sync::watch::channel(true).0)
        }

        /// The question is in front when it is asked (the fake shows nothing else).
        fn ask_shown(&self, _req: AskRequest, front: tokio::sync::watch::Sender<bool>) -> BoxFuture<'_, Answer> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            front.send_replace(true);
            self.fronts.lock().unwrap().push(front);
            let click = self.click.lock().unwrap().take();
            let gone = Gone(Arc::clone(&self.dropped));
            Box::pin(async move {
                let _gone = gone;
                match click {
                    Some(click) => click.await.unwrap_or(Answer::Deny),
                    None => std::future::pending().await,
                }
            })
        }
    }

    /// A screen with its click sender (None: the dialog only waits), the drop flag and the count of questions it got.
    fn screen(click: Option<Answer>) -> (Arc<Screen>, Option<oneshot::Sender<Answer>>, Arc<AtomicBool>) {
        let (sender, receiver) = match click {
            Some(_) => {
                let (s, r) = oneshot::channel();
                (Some(s), Some(r))
            }
            None => (None, None),
        };
        let dropped = Arc::new(AtomicBool::new(false));
        let screen = Arc::new(Screen {
            click: std::sync::Mutex::new(receiver),
            dropped: Arc::clone(&dropped),
            asked: AtomicUsize::new(0),
            fronts: std::sync::Mutex::new(Vec::new()),
        });
        (screen, sender, dropped)
    }

    fn inject(voice: &Voice, event: Event) {
        voice.lock().as_mut().expect("a live session").apply(event);
    }

    /// A screen that stacks its questions: each one's front is the test's to say, and each one's click is given in order.
    struct Stack {
        fronts: std::sync::Mutex<Vec<tokio::sync::watch::Sender<bool>>>,
        clicks: std::sync::Mutex<VecDeque<oneshot::Receiver<Answer>>>,
    }

    impl Stack {
        /// The front of the `at`th question asked on the stack.
        fn front(&self, at: usize, on: bool) {
            self.fronts.lock().unwrap()[at].send_replace(on);
        }
    }

    impl AskBridge for Stack {
        fn ask(&self, req: AskRequest) -> BoxFuture<'_, Answer> {
            self.ask_shown(req, tokio::sync::watch::channel(false).0)
        }

        fn ask_shown(&self, _req: AskRequest, front: tokio::sync::watch::Sender<bool>) -> BoxFuture<'_, Answer> {
            self.fronts.lock().unwrap().push(front);
            let click = self.clicks.lock().unwrap().pop_front();
            Box::pin(async move {
                match click {
                    Some(click) => click.await.unwrap_or(Answer::Deny),
                    None => std::future::pending().await,
                }
            })
        }
    }

    /// Waits until the question is on screen (its window is open).
    async fn wait_asked(voice: &Voice) {
        for _ in 0..500 {
            if voice.question_id().is_some() {
                return;
            }
            tokio::time::sleep(StdDuration::from_millis(5)).await;
        }
        panic!("the question was not asked by voice");
    }

    /// The helper reports that the line `generation` was played: the question then listens after its delay.
    fn played(voice: &Voice, generation: u64) {
        inject(
            voice,
            Event::Played {
                generation,
                t_ms: clock_ms(),
                reason: "done".into(),
            },
        );
    }

    /// The question's own speech on the panel (what `Speaking` shows of an own line).
    fn fillers(shown: &mut UnboundedReceiver<UiRequest>) -> Vec<String> {
        std::iter::from_fn(|| shown.try_recv().ok())
            .filter_map(|request| match request {
                UiRequest::Voice(SpeechEvent::Filler(text)) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// An utterance id no other utterance of the test has.
    fn fresh_utt() -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1_000);
        NEXT.fetch_add(1, Ordering::SeqCst)
    }

    /// One utterance of `text` (final, `voiced` ms), heard after the listening of the question has opened.
    async fn say_words(voice: &Voice, text: &str, voiced: u64) {
        tokio::time::sleep(StdDuration::from_millis(350)).await;
        let utt = Some(fresh_utt());
        inject(voice, Event::SpeechStart { t_ms: clock_ms(), utt });
        inject(
            voice,
            Event::SpeechEnd {
                t_ms: clock_ms(),
                voiced_ms: voiced,
                audio_ms: voiced,
                utt,
            },
        );
        inject(
            voice,
            Event::Transcript {
                kind: "final".into(),
                text: text.into(),
                voiced_ms: Some(voiced),
                alone_ms: None,
                faint: false,
                utt,
            },
        );
    }

    /// The question's first line is read: the panel shows it, the helper reports it played.
    async fn read_question(voice: &Voice, shown: &mut UnboundedReceiver<UiRequest>, generation: u64) {
        wait_asked(voice).await;
        inject(
            voice,
            Event::Speaking {
                generation,
                t_ms: clock_ms(),
                audio_ms: Some(900),
                word_ends_ms: None,
            },
        );
        assert!(!fillers(shown).is_empty(), "the question is read on the panel");
        played(voice, generation);
    }

    #[tokio::test]
    async fn an_accept_allows_a_plain_approval_read_by_voice() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, _click, dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        read_question(&voice, &mut shown, 1).await;
        assert_eq!(fillers(&mut shown), Vec::<String>::new());
        say_words(&voice, "accept", 700).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
        assert!(dropped.load(Ordering::SeqCst), "the screen's dialog is dropped");
    }

    #[tokio::test]
    async fn a_destructive_question_needs_two_accepts() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, _click, _dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(rm()).await });
        read_question(&voice, &mut shown, 1).await;
        say_words(&voice, "accept", 700).await;
        // the first accept reads back what will happen (line 2), and the question listens for the second
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        inject(
            &voice,
            Event::Speaking {
                generation: 2,
                t_ms: clock_ms(),
                audio_ms: Some(900),
                word_ends_ms: None,
            },
        );
        played(&voice, 2);
        assert!(!ask.is_finished(), "one accept does not allow a destructive command");
        say_words(&voice, "accept", 700).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }

    #[tokio::test]
    async fn a_reject_denies_and_drops_the_dialog() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, _click, dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        read_question(&voice, &mut shown, 1).await;
        say_words(&voice, "reject", 700).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::Deny);
        assert!(
            dropped.load(Ordering::SeqCst),
            "the dialog is dropped by the voice answer"
        );
    }

    #[tokio::test]
    async fn a_click_wins_and_stops_the_questions_speech() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, click, dropped) = screen(Some(Answer::AllowSession));
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        wait_asked(&voice).await;
        // the question's line is still to be played when the click comes
        click.expect("a click").send(Answer::AllowSession).ok();
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowSession);
        assert!(dropped.load(Ordering::SeqCst));
        let place = voice.lock();
        let live = place.as_ref().expect("the session goes on");
        assert!(!live.talk.sounding(), "the question's own line is stopped");
        assert!(live.questions.asking.is_none(), "the question is closed");
        drop(place);
        assert_eq!(fillers(&mut shown), Vec::<String>::new());
    }

    /// One final of `text` in the open question, with its start; returns whether the question takes it as low confidence.
    fn low_confidence(voice: &Voice, alone_ms: Option<u64>) -> bool {
        let utt = Some(fresh_utt());
        inject(voice, Event::SpeechStart { t_ms: clock_ms(), utt });
        inject(
            voice,
            Event::Transcript {
                kind: "final".into(),
                text: "accept".into(),
                voiced_ms: Some(700),
                alone_ms,
                faint: false,
                utt,
            },
        );
        let mut place = voice.lock();
        let asking = place.as_mut().and_then(|live| live.questions.asking.as_mut());
        asking
            .and_then(|asking| asking.heard.pop_back())
            .expect("the question takes it")
            .low_confidence
    }

    #[tokio::test]
    async fn an_answer_over_speech_or_heard_back_is_low_confidence() {
        let (voice, _prompts, _commands, _shown) = voice_session();
        VoiceLine::open(&*voice);
        assert!(!low_confidence(&voice, None));
        assert!(low_confidence(&voice, Some(100)), "heard back with the reply's words");
        voice.tell("Denied.");
        assert!(
            voice.lock().as_ref().is_some_and(|live| live.talk.sounding()),
            "the result of a question is said"
        );
        assert!(low_confidence(&voice, None), "it began over speech");
    }

    #[tokio::test]
    async fn only_the_last_question_windows_are_kept() {
        let (mut live, _shown) = session();
        for at in 0..WINDOWS_KEPT as u64 {
            live.ask_open(at);
        }
        assert_eq!(live.questions.windows.len(), WINDOWS_KEPT);
        live.ask_open(100);
        assert_eq!(live.questions.windows.len(), WINDOWS_KEPT);
        assert_eq!(live.questions.windows[0].0, 1, "the oldest went");
        live.close();
    }

    #[tokio::test]
    async fn voice_off_leaves_only_the_screen() {
        assert!(!Voice::default().is_on());
        let voice = Arc::new(Voice::default());
        let (screen, _click, _dropped) = screen(None);
        let bridge = with_voice(
            Arc::clone(&screen) as Arc<dyn AskBridge>,
            &voice,
            Arc::new(AtomicBool::new(false)),
            Arc::new(|_| {}),
        );
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        assert_eq!(screen.asked.load(Ordering::SeqCst), 1, "the screen asks");
        assert!(
            voice.question_id().is_none(),
            "no voice question is opened with voice off"
        );
        ask.abort();
    }

    #[tokio::test]
    async fn the_helper_dying_mid_question_leaves_the_screen_to_decide() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, click, _dropped) = screen(Some(Answer::Deny));
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        read_question(&voice, &mut shown, 1).await;
        // the helper is gone: the session ends with its question
        drop(voice.lock().take());
        tokio::time::sleep(StdDuration::from_millis(350)).await;
        click.expect("a click").send(Answer::Deny).ok();
        assert_eq!(ask.await.expect("the ask ends"), Answer::Deny);
    }

    #[tokio::test]
    async fn a_late_transcript_of_an_early_accept_is_not_the_second() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, _click, _dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(rm()).await });
        read_question(&voice, &mut shown, 1).await;
        say_words(&voice, "accept", 700).await;
        // the question queues its confirm line (generation 2) once it has the first accept
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        // an utterance that begins while the confirm line is read: its final comes after the second listening opened
        inject(
            &voice,
            Event::SpeechStart {
                t_ms: clock_ms(),
                utt: Some(501),
            },
        );
        inject(
            &voice,
            Event::SpeechEnd {
                t_ms: clock_ms(),
                voiced_ms: 800,
                audio_ms: 800,
                utt: Some(501),
            },
        );
        inject(
            &voice,
            Event::Speaking {
                generation: 2,
                t_ms: clock_ms(),
                audio_ms: Some(900),
                word_ends_ms: None,
            },
        );
        played(&voice, 2);
        tokio::time::sleep(StdDuration::from_millis(350)).await;
        inject(
            &voice,
            Event::Transcript {
                kind: "final".into(),
                text: "accept".into(),
                voiced_ms: Some(800),
                alone_ms: None,
                faint: false,
                utt: Some(501),
            },
        );
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        assert!(!ask.is_finished(), "the late accept is not the second one");
        say_words(&voice, "accept", 900).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }

    /// The helper's clock: this one's, 3 s behind (its open was slow). Waits until this clock is past the 3 s.
    fn helper_now() -> u64 {
        while clock_ms() < 3_000 {
            std::thread::sleep(StdDuration::from_millis(10));
        }
        clock_ms() - 3_000
    }

    /// An utterance of `text` that began and ended at helper time `at`, with its final.
    fn utterance_at(voice: &Voice, text: &str, at: u64) {
        let utt = Some(fresh_utt());
        inject(voice, Event::SpeechStart { t_ms: at, utt });
        inject(
            voice,
            Event::SpeechEnd {
                t_ms: at + 700,
                voiced_ms: 700,
                audio_ms: 700,
                utt,
            },
        );
        inject(
            voice,
            Event::Transcript {
                kind: "final".into(),
                text: text.into(),
                voiced_ms: Some(700),
                alone_ms: None,
                faint: false,
                utt,
            },
        );
    }

    /// A helper whose clock is behind this one: an accept counts once its line is played (the helper's time is set to this
    /// clock then), and one that began before the line was played does not.
    #[tokio::test]
    async fn a_lagging_helper_clock_counts_the_accept_after_the_played_line_only() {
        let (voice, _prompts, _commands, _shown) = voice_session();
        let (screen, _click, _dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        wait_asked(&voice).await;
        inject(
            &voice,
            Event::Speaking {
                generation: 1,
                t_ms: helper_now(),
                audio_ms: Some(900),
                word_ends_ms: None,
            },
        );
        // an accept that began while the line was still being read: not counted
        utterance_at(&voice, "accept", helper_now());
        tokio::time::sleep(StdDuration::from_millis(100)).await;
        assert!(
            !ask.is_finished(),
            "an accept before the line was played does not count"
        );
        inject(
            &voice,
            Event::Played {
                generation: 1,
                t_ms: helper_now(),
                reason: "done".into(),
            },
        );
        // 500 ms after the line was played: the listening opened 300 ms after it, so this accept counts
        tokio::time::sleep(StdDuration::from_millis(500)).await;
        utterance_at(&voice, "accept", helper_now());
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }

    #[tokio::test]
    async fn the_users_words_after_the_question_go_to_the_agent_and_never_answer() {
        let (voice, mut prompts, _commands, mut shown) = voice_session();
        let (screen, _click, _dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        read_question(&voice, &mut shown, 1).await;
        say_words(&voice, "reject", 700).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::Deny);
        // after the question: the words go to the agent, and "yes" is a prompt, not an answer
        say_words(&voice, "yes please", 700).await;
        let sent: Vec<String> = std::iter::from_fn(|| prompts.try_recv().ok())
            .filter_map(|command| match command {
                AppCommand::Prompt(text) | AppCommand::Steer(text) => Some(text),
                _ => None,
            })
            .collect();
        assert!(sent.iter().any(|text| text.ends_with("yes please")), "{sent:?}");
        assert!(sent.iter().all(|text| text.contains(VOICE_TAG)), "{sent:?}");
    }

    #[tokio::test]
    async fn the_reply_does_not_sound_while_the_question_listens() {
        let now = Instant::now();
        let mut talk = Talk::new(Manners {
            acknowledge: true,
            progress_every: StdDuration::from_secs(30),
            interrupts: true,
        });
        talk.user_message(&voice_prompt(None, "remove the cache"), now);
        talk.open_question(now, &mut Vec::new());
        let mut acts = Vec::new();
        talk.reply_start();
        talk.reply_delta("The cache is gone. Shall I go on? ", now, &mut acts);
        talk.reply_end("", now, &mut acts);
        assert!(!acts.iter().any(|act| matches!(act, Act::Speak { .. })), "{acts:?}");
        talk.close_question(now, &mut acts);
        assert!(
            acts.iter().any(|act| matches!(act, Act::Speak { .. })),
            "the reply goes on after the question"
        );
    }

    #[tokio::test]
    async fn away_mode_asks_the_screen_only() {
        let (voice, _prompts, _commands, _shown) = voice_session();
        let (screen, click, _dropped) = screen(Some(Answer::AllowOnce));
        let away = Arc::new(AtomicBool::new(true));
        let bridge = with_voice(screen, &voice, away, Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        assert!(voice.question_id().is_none(), "away mode: no voice question");
        click.expect("a click").send(Answer::AllowOnce).ok();
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }

    /// The question's read-back and the second listening, as the review's reproduction runs them: the first accept starts
    /// the read-back, a second accept during it is not the answer. Then a cough in the listening window: its notice comes
    /// first, and the early accept's final after it. Nothing runs; a real second accept runs it.
    #[tokio::test]
    async fn a_cough_in_the_listening_window_does_not_turn_an_early_accept_into_the_second() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, _click, _dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(rm()).await });
        read_question(&voice, &mut shown, 1).await;
        say_words(&voice, "accept", 700).await;
        // during the read-back (generation 2): an accept whose final is slow
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        inject(
            &voice,
            Event::SpeechStart {
                t_ms: clock_ms(),
                utt: Some(2),
            },
        );
        inject(
            &voice,
            Event::SpeechEnd {
                t_ms: clock_ms(),
                voiced_ms: 700,
                audio_ms: 700,
                utt: Some(2),
            },
        );
        inject(
            &voice,
            Event::Speaking {
                generation: 2,
                t_ms: clock_ms(),
                audio_ms: Some(900),
                word_ends_ms: None,
            },
        );
        played(&voice, 2);
        // the listening window: a cough, its notice first, then the early accept's final
        tokio::time::sleep(StdDuration::from_millis(350)).await;
        inject(
            &voice,
            Event::SpeechStart {
                t_ms: clock_ms(),
                utt: Some(3),
            },
        );
        inject(
            &voice,
            Event::SpeechEnd {
                t_ms: clock_ms(),
                voiced_ms: 150,
                audio_ms: 150,
                utt: Some(3),
            },
        );
        inject(
            &voice,
            Event::Notice {
                kind: "not_words".into(),
                detail: "too short for words".into(),
                utt: Some(3),
            },
        );
        inject(
            &voice,
            Event::Transcript {
                kind: "final".into(),
                text: "accept".into(),
                voiced_ms: Some(700),
                alone_ms: None,
                faint: false,
                utt: Some(2),
            },
        );
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        assert!(!ask.is_finished(), "the early accept is not the second one");
        say_words(&voice, "accept", 900).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }

    /// The plain question with a late yes from before it: an utterance that began before the question's window, whose
    /// final comes after a cough's notice in the window. Its final is not the answer; a real accept is.
    #[tokio::test]
    async fn a_late_yes_from_before_a_plain_question_is_no_answer_after_a_cough() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        // the yes began and ended in silence, before the question
        inject(
            &voice,
            Event::SpeechStart {
                t_ms: clock_ms(),
                utt: Some(601),
            },
        );
        inject(
            &voice,
            Event::SpeechEnd {
                t_ms: clock_ms(),
                voiced_ms: 700,
                audio_ms: 700,
                utt: Some(601),
            },
        );
        let (screen, _click, _dropped) = screen(None);
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        read_question(&voice, &mut shown, 1).await;
        tokio::time::sleep(StdDuration::from_millis(350)).await;
        inject(
            &voice,
            Event::SpeechStart {
                t_ms: clock_ms(),
                utt: Some(602),
            },
        );
        inject(
            &voice,
            Event::SpeechEnd {
                t_ms: clock_ms(),
                voiced_ms: 150,
                audio_ms: 150,
                utt: Some(602),
            },
        );
        inject(
            &voice,
            Event::Notice {
                kind: "not_words".into(),
                detail: "too short for words".into(),
                utt: Some(602),
            },
        );
        inject(
            &voice,
            Event::Transcript {
                kind: "final".into(),
                text: "yes".into(),
                voiced_ms: Some(700),
                alone_ms: None,
                faint: false,
                utt: Some(601),
            },
        );
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        assert!(!ask.is_finished(), "a yes from before the question is no answer");
        say_words(&voice, "accept", 900).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }

    /// The operator's rule: a question behind the one on screen is not read by voice. Voice goes on while the first one
    /// waits, and two accepts run nothing; once the first is answered on screen, the second one is read.
    #[tokio::test]
    async fn a_question_behind_the_one_on_screen_is_not_read_by_voice() {
        let (live, mut shown) = session();
        let voice = Arc::new(Voice::default());
        let (click_a, first_click) = oneshot::channel();
        let (click_b, second_click) = oneshot::channel();
        let stack = Arc::new(Stack {
            fronts: std::sync::Mutex::new(Vec::new()),
            clicks: std::sync::Mutex::new(VecDeque::from([first_click, second_click])),
        });
        let bridge = with_voice(
            Arc::clone(&stack) as Arc<dyn AskBridge>,
            &voice,
            Arc::new(AtomicBool::new(false)),
            Arc::new(|_| {}),
        );
        // the first question is on screen while voice is off
        let front_bridge = Arc::clone(&bridge);
        let first = tokio::spawn(async move {
            front_bridge
                .ask_shown(approval(), tokio::sync::watch::channel(false).0)
                .await
        });
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        stack.front(0, true);
        *voice.lock() = Some(live);
        tokio::time::sleep(StdDuration::from_millis(600)).await;
        assert_eq!(
            voice.lock().as_ref().expect("live").questions.windows.len(),
            1,
            "the first is read"
        );
        // the second one comes behind it: its front is not in front
        let behind_bridge = Arc::clone(&bridge);
        let second = tokio::spawn(async move {
            behind_bridge
                .ask_shown(rm(), tokio::sync::watch::channel(false).0)
                .await
        });
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        say_words(&voice, "accept", 700).await;
        say_words(&voice, "accept", 700).await;
        assert!(!second.is_finished() && !first.is_finished(), "two accepts run nothing");
        assert_eq!(
            voice.lock().as_ref().expect("live").questions.windows.len(),
            1,
            "nothing of the second one is read"
        );
        assert_eq!(fillers(&mut shown).iter().filter(|t| t.contains("target")).count(), 0);
        // the first is answered on screen: the second comes in front, and voice reads it
        click_a.send(Answer::AllowOnce).ok();
        assert_eq!(first.await.expect("the first ends"), Answer::AllowOnce);
        stack.front(1, true);
        tokio::time::sleep(StdDuration::from_millis(600)).await;
        assert_eq!(
            voice.lock().as_ref().expect("live").questions.windows.len(),
            2,
            "the second one is read once it is in front"
        );
        click_b.send(Answer::Deny).ok();
        assert_eq!(second.await.expect("the second ends"), Answer::Deny);
    }

    /// The read-back fails twice: nothing sounded, so a yes does not count and the screen decides. A click does.
    #[tokio::test]
    async fn a_read_back_that_was_never_heard_does_not_allow_on_a_yes() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (screen, click, _dropped) = screen(Some(Answer::AllowOnce));
        let bridge = with_voice(screen, &voice, Arc::new(AtomicBool::new(false)), Arc::new(|_| {}));
        let ask = tokio::spawn(async move { bridge.ask(rm()).await });
        read_question(&voice, &mut shown, 1).await;
        say_words(&voice, "accept", 700).await;
        tokio::time::sleep(StdDuration::from_millis(50)).await;
        // the read-back (generation 2) is not played: synthesis failed; then its repeat (3) fails too
        for generation in [2, 3] {
            inject(
                &voice,
                Event::Played {
                    generation,
                    t_ms: clock_ms(),
                    reason: "failed".into(),
                },
            );
            tokio::time::sleep(StdDuration::from_millis(50)).await;
        }
        say_words(&voice, "accept", 700).await;
        say_words(&voice, "accept", 700).await;
        assert!(!ask.is_finished(), "a yes on a read-back nobody heard allows nothing");
        click.expect("a click").send(Answer::AllowOnce).ok();
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }

    /// A question asked with plain `ask` is not in front until the screen says it is.
    #[tokio::test]
    async fn a_plain_ask_is_not_read_before_the_screen_shows_it() {
        let (voice, _prompts, _commands, _shown) = voice_session();
        let stack = Arc::new(Stack {
            fronts: std::sync::Mutex::new(Vec::new()),
            clicks: std::sync::Mutex::new(VecDeque::new()),
        });
        let bridge = with_voice(
            Arc::clone(&stack) as Arc<dyn AskBridge>,
            &voice,
            Arc::new(AtomicBool::new(false)),
            Arc::new(|_| {}),
        );
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        tokio::time::sleep(StdDuration::from_millis(600)).await;
        assert_eq!(voice.question_id(), None, "not shown: not read");
        stack.front(0, true);
        wait_asked(&voice).await;
        ask.abort();
    }

    /// The real screen with a select list in front of the approval: voice reads the approval only once the list is gone.
    #[tokio::test]
    async fn an_approval_behind_a_select_list_is_not_read_by_voice() {
        let (voice, _prompts, _commands, mut shown) = voice_session();
        let (ui, mut requests) = unbounded_channel();
        let bridge = with_voice(
            approval_bridge(ui),
            &voice,
            Arc::new(AtomicBool::new(false)),
            Arc::new(|_| {}),
        );
        let mut app = App::new(Theme::default());
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("a terminal");
        let (reply, pick) = oneshot::channel();
        let select = UiRequest::Select {
            title: "Pick".into(),
            items: vec!["one".into()],
            reply,
        };
        app.handle_ui(select, Instant::now());
        let ask = tokio::spawn(async move { bridge.ask(approval()).await });
        app.handle_ui(requests.recv().await.expect("asked"), Instant::now());
        terminal.draw(|frame| app.draw(frame)).expect("drawn");
        tokio::time::sleep(StdDuration::from_millis(600)).await;
        assert_eq!(voice.question_id(), None, "behind the list: not read");
        // the list's requester gives up: the approval is drawn in front
        drop(pick);
        app.handle_ui(UiRequest::SetWorking(None), Instant::now());
        terminal.draw(|frame| app.draw(frame)).expect("drawn");
        read_question(&voice, &mut shown, 1).await;
        say_words(&voice, "accept", 700).await;
        assert_eq!(ask.await.expect("the ask ends"), Answer::AllowOnce);
    }
}
