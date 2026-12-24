//! Typed view events: what the server sends, decoded.

/// One decoded browser frame (a JPEG of the viewed tab).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Server frame sequence number, increasing per session.
    pub seq: u64,
    /// Chrome tab id the frame shows.
    pub tab_id: u64,
    /// Page URL at capture time.
    pub url: String,
    /// Page title at capture time.
    pub title: String,
    /// Capture time in milliseconds since the Unix epoch.
    pub ts: u64,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Layout viewport width in CSS pixels at capture (wire `cssWidth`), if the server sent it.
    pub css_width: Option<u32>,
    /// Layout viewport height in CSS pixels at capture (wire `cssHeight`), if the server sent it.
    pub css_height: Option<u32>,
    /// The JPEG bytes (the wire's base64 `jpeg`, decoded).
    pub jpeg: Vec<u8>,
}

/// Whether a caption begins or ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionPhase {
    /// The agent started a step; the caption text describes it.
    Start,
    /// The step ended.
    End,
}

/// Why the server stopped driving, present only while the agent is not driving because of the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// The operator pressed stop.
    Stop,
    /// The operator took the browser (user input).
    User,
}

/// An event from the view stream. Unknown message types never become events (they are skipped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewEvent {
    /// First message of a session: whether the agent is driving and which tab is attached.
    Hello {
        /// The protocol the server's `hello` carries: 1 (view and stop/resume), 2 (adds input and navigation), 3 (adds
        /// the picker), or higher. A daemon that says 1 cannot take input; spidair replaces it (see `spidair`'s
        /// `browser_host`).
        protocol: u32,
        /// True while the agent drives the browser.
        driving: bool,
        /// Attached tab, if any.
        tab_id: Option<u64>,
        /// Why driving is off, when the operator stopped it.
        reason: Option<PauseReason>,
    },
    /// A new browser frame.
    Frame(Frame),
    /// A caption for the agent's current step.
    Caption {
        /// Tab the caption belongs to, if any.
        tab_id: Option<u64>,
        /// Start or end of the step.
        phase: CaptionPhase,
        /// Caption text.
        text: String,
    },
    /// The driving state or attached tab changed.
    Status {
        /// True while the agent drives the browser.
        driving: bool,
        /// Attached tab, if any.
        tab_id: Option<u64>,
        /// Why driving is off, when the operator stopped it.
        reason: Option<PauseReason>,
    },
    /// The server's answer to a viewer input or navigation sent with an `id`.
    Ack {
        /// The `id` of the viewer message being answered.
        id: u64,
        /// Whether the server carried it out.
        ok: bool,
        /// Why it failed, when `ok` is false.
        error: Option<String>,
    },
    /// The operator picked an element in pick mode (see `ViewCommand::Pick`): its ref and CSS selector.
    Picked {
        /// Tab the pick belongs to, if any.
        tab_id: Option<u64>,
        /// The element's ref, as the agent's tools name it; empty when the page gives none.
        ref_: String,
        /// The element's CSS selector.
        css: String,
    },
    /// The tab's navigation state: its URL, title, and whether back and forward are possible.
    Nav {
        /// Tab the navigation belongs to, if any.
        tab_id: Option<u64>,
        /// Current URL.
        url: String,
        /// Page title, if known.
        title: Option<String>,
        /// Whether history back is possible.
        can_back: bool,
        /// Whether history forward is possible.
        can_forward: bool,
    },
}
