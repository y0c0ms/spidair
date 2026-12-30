//! The prompt frame's status items: the model, state, folder, branch and cost on the editor's top border, and the
//! context, duration, tokens, cache hit, speed and time to first token on its bottom border.
//!
//! Port of the Node `status-line/format.ts` layout. [`borders`] only decides which items are shown and in what order,
//! and what they say. The app draws them with the editor frame and does the tweening: it passes plain values here.

mod fit;
pub mod format;
pub mod icons;
mod items;

use crate::editor::FrameItem;
use fit::{cells, content_width, fit_items};
use icons::Glyphs;

/// Frame cells around the content: `╭─ ` and ` ─╮` on top, `╰─ ` and ` ─╯` on the bottom.
const FRAME_COLS: i64 = 5;

/// Model state of the `spidair:model-state` channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateName {
    /// The model is loading.
    Loading,
    /// The model is ready.
    Ready,
    /// The model is being swapped.
    Swapping,
    /// The model is busy.
    Busy,
    /// The model is blocked.
    Blocked,
    /// The model is leaving (`stopping` in llama-swap's `/running`): a local model that is being unloaded says so
    /// instead of looking idle.
    Stopping,
}

/// Model state with an optional detail shown after the state name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelState {
    /// The state.
    pub state: StateName,
    /// Shown as `state: detail` when non-empty.
    pub detail: Option<String>,
}

/// The live run: the spinner frame and the run so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Working {
    /// Index into the spinner frames.
    pub spinner_frame: usize,
    /// Run time so far.
    pub elapsed_ms: u64,
}

/// Raw usage of the latest response, for the cache hit rate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Latest {
    /// Input tokens.
    pub input: f64,
    /// Tokens read from the cache.
    pub cache_read: f64,
    /// Tokens written to the cache.
    pub cache_write: f64,
}

/// Time to first token and decode speed of a response.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Timing {
    /// Milliseconds from the request to the first token.
    pub ttft_ms: Option<f64>,
    /// Output tokens per second after the first token.
    pub decode_tps: Option<f64>,
}

/// The context window fill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Context {
    /// Percent of the window, `None` when unknown.
    pub percent: Option<f64>,
}

/// The live child count of this agent's swarm. Shown only when `total` is above zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swarm {
    /// Active children.
    pub total: usize,
}

/// Everything the prompt frame shows. Plain values: the app does the tweening.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the display switches are the input contract"
)]
pub struct FrameInput {
    /// Model name. Empty means no model.
    pub model: String,
    /// Thinking level (`off` .. `max`). `None` when the model does not reason.
    pub thinking: Option<String>,
    /// Working folder, shortened for display.
    pub cwd_label: String,
    /// Git branch, `None` outside a repository.
    pub branch: Option<String>,
    /// Files changed in the worktree (modified, renamed or conflicted).
    pub changed: usize,
    /// New files (untracked or staged-new).
    pub added: usize,
    /// Files deleted.
    pub deleted: usize,
    /// The live run, present only while the agent works.
    pub working: Option<Working>,
    /// Duration of the last finished answer, shown frozen until the next run starts.
    pub last_run_ms: Option<u64>,
    /// Show the duration item. `false` hides it.
    pub elapsed: bool,
    /// Model state, when the model reports one.
    pub state: Option<ModelState>,
    /// The on phase of the pulse. Bold is drawn only for loading and blocked.
    pub pulse: bool,
    /// Session cost in dollars.
    pub cost: f64,
    /// Input tokens of the session.
    pub tokens_in: f64,
    /// Output tokens of the session.
    pub tokens_out: f64,
    /// A local provider: it has no cost, so the cost item says `local`.
    pub local: bool,
    /// Usage of the latest response.
    pub latest: Option<Latest>,
    /// Context window fill.
    pub context: Context,
    /// Thinking tokens of the current turn, `None` outside thinking.
    pub thinking_tokens: Option<f64>,
    /// Timing of the latest response.
    pub timing: Option<Timing>,
    /// Show the time to first token.
    pub show_ttft: bool,
    /// Swarm child count.
    pub swarm: Option<Swarm>,
    /// Running background jobs. Shown as a bottom item only when above zero.
    pub jobs: usize,
    /// The transcript is scrolled up with nothing new below: the top border ends with [`SCROLL_HINT`].
    pub scrolled_up: bool,
    /// Ctrl+c was pressed once: the top border ends with [`QUIT_HINT`], which wins over the other hints.
    pub quit_armed: bool,
    /// Esc was pressed once at the prompt while a run goes on: the top border ends with [`STOP_HINT`], the second Esc
    /// stops the run. Yields to [`Self::quit_armed`].
    pub stop_armed: bool,
    /// Who holds the keys when it is not the prompt (`editor`, `side panel · Git`): the top border starts with it, in
    /// the accent colour, and ends with [`ESC_HINT`] (the prompt is dimmed by the app). `None` while the prompt has them.
    pub keys_owner: Option<String>,
    /// The browser is the owner and keeps Esc: the hint names the key that gives the keys back ([`BROWSER_HINT`]).
    pub in_browser: bool,
    /// The prompt is the feedback box of a plan's comment: the top border ends with [`FEEDBACK_HINT`], and the prompt
    /// has the keys (no owner).
    pub feedback: bool,
    /// The prompt is a command the user runs themselves (`!command`): `Some(true)` when the model is not told of it (`!!`).
    pub shell: Option<bool>,
    /// Provider usage text (the host's `footer_text`), a bottom border item. Not in Node's frame: shown only when set.
    pub usage: Option<String>,
    /// Note while the agent waits for a usage reset, a top border item after the state. Not in Node's frame: shown
    /// only when set.
    pub wait_note: Option<String>,
    /// The session is not being saved: the top border says `NOT SAVED`, at any width.
    pub not_saved: bool,
}

/// A hint at the right end of the top border.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hint {
    /// The text, with its surrounding spaces.
    pub text: &'static str,
    /// Drawn in the warning colour instead of the accent.
    pub warning: bool,
    /// Drawn dim instead of the accent (the muted state of a box that does not have the keys).
    pub dim: bool,
}

/// Shown while the transcript is scrolled up and nothing new is below (then the chat has a button of its own, see
/// `Transcript::has_news`).
pub const SCROLL_HINT: Hint = Hint {
    text: " scrolled up · ctrl+end ",
    warning: false,
    dim: false,
};
/// Shown for 2 s after a first ctrl+c. The prompt is kept.
pub const QUIT_HINT: Hint = Hint {
    text: " ctrl+c again to quit · prompt kept ",
    warning: true,
    dim: false,
};
/// Shown for 1 s after an Esc at the prompt while a run goes on: the next Esc stops the run.
pub const STOP_HINT: Hint = Hint {
    text: " esc again to stop the run ",
    warning: true,
    dim: false,
};
/// Shown while the keys step through the links of the conversation: Enter opens the one, Esc leaves.
pub const LINKS_HINT: Hint = Hint {
    text: " enter opens · esc ",
    warning: false,
    dim: false,
};

/// Shown while the prompt is a plan's feedback box: Enter sends it, Esc goes back to the plan's choice.
pub const FEEDBACK_HINT: Hint = Hint {
    text: " feedback for the model · enter sends · esc back ",
    warning: false,
    dim: false,
};
/// Shown while the prompt is a command of the user's own (`!command`): Enter runs it. It names the form that keeps the output
/// to the user.
pub const SHELL_HINT: Hint = Hint {
    text: " enter runs it here · !! hides it from the model ",
    warning: false,
    dim: false,
};
/// In place of [`SHELL_HINT`] for `!!command`.
pub const SHELL_HIDDEN_HINT: Hint = Hint {
    text: " enter runs it here · not sent to the model ",
    warning: false,
    dim: false,
};
/// In place of both on a frame too narrow for them.
pub const SHELL_SHORT_HINT: Hint = Hint {
    text: " enter runs it here ",
    warning: false,
    dim: false,
};
/// Shown while another box or panel than the prompt has the keys: the prompt's box is muted and this says how to get
/// the keys back (the owner is on the left of the same border).
pub const ESC_HINT: Hint = Hint {
    text: " esc to prompt ",
    warning: false,
    dim: true,
};

/// In place of [`ESC_HINT`] while the browser has the keys: Esc is the page's then.
pub const BROWSER_HINT: Hint = Hint {
    text: " ctrl+\\ to prompt ",
    warning: false,
    dim: true,
};

/// True when a frame `width` cells wide is wide enough to carry `hint` on its top border.
fn hint_fits(hint: &Hint, width: u16) -> bool {
    i64::from(width) - FRAME_COLS >= cells(hint.text) + 20
}

/// The one-line legend of the frame's glyphs, in the glyph set of the frame (`?` on an empty prompt shows it): what
/// each symbol of the bottom row counts.
#[must_use]
pub fn legend(g: &Glyphs) -> String {
    format!(
        "{} context used · {} input tokens · {} output tokens · {} cache hit of input · {} decode speed · {} last run · {} thinking",
        g.context, g.up, g.down, g.cache_hit, g.speed, g.duration, g.think_tokens
    )
}

/// True when a frame `width` cells wide shows the quit hint on its top border (0: not drawn yet, so no).
pub fn quit_hint_fits(width: u16) -> bool {
    hint_fits(&QUIT_HINT, width)
}

/// The two borders of the prompt frame, as items, plus the hint on the top border when one is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Borders {
    /// Items of the top border, left to right.
    pub top: Vec<FrameItem>,
    /// Items of the bottom border, left to right.
    pub bottom: Vec<FrameItem>,
    /// The hint at the right end of the top border.
    pub hint: Option<Hint>,
}

/// Lays out the items of both borders for a frame `width` cells wide.
///
/// The top budget is the width less the frame and the hint. The hint is shown only when wanted and the frame is wide
/// enough for it: the quit hint first, then the stop hint, then the esc hint while another box has the keys, then the
/// scroll hint. When only the model is left and the top still overflows, the model name is shortened.
pub fn borders(input: &FrameInput, width: u16, glyphs: &Glyphs) -> Borders {
    let cols = i64::from(width);
    let wanted = if input.quit_armed {
        Some(QUIT_HINT)
    } else if input.feedback {
        Some(FEEDBACK_HINT)
    } else if input.stop_armed {
        Some(STOP_HINT)
    } else if input
        .keys_owner
        .as_deref()
        .is_some_and(|owner| owner.starts_with("links "))
    {
        Some(LINKS_HINT)
    } else if input.keys_owner.is_some() && input.in_browser {
        Some(BROWSER_HINT)
    } else if input.keys_owner.is_some() {
        Some(ESC_HINT)
    } else if let Some(hidden) = input.shell {
        let full = if hidden { SHELL_HIDDEN_HINT } else { SHELL_HINT };
        Some(if hint_fits(&full, width) {
            full
        } else {
            SHELL_SHORT_HINT
        })
    } else if input.scrolled_up {
        Some(SCROLL_HINT)
    } else {
        None
    };
    let hint = wanted.filter(|h| hint_fits(h, width));
    let budget = cols - FRAME_COLS - hint.map_or(0, |h| cells(h.text));

    let mut top = fit_items(items::top_items(input, glyphs, None), budget);
    // A wait note that does not fit whole keeps only its second part, the time (`resumes 14:05 (in 2h 13m)`), and where that does
    // not fit either (a reset on another day is `Thu 24 Dec 01:02`) only the countdown (`resumes in 2h 13m`).
    let mut shortened: Option<FrameInput> = None;
    for note in input.wait_note.as_deref().map(shorter_wait_notes).unwrap_or_default() {
        if items::shows_wait_note(&top, shortened.as_ref().unwrap_or(input)) {
            break;
        }
        let next = FrameInput {
            wait_note: Some(note),
            ..input.clone()
        };
        top = fit_items(items::top_items(&next, glyphs, None), budget);
        shortened = Some(next);
    }
    let input = shortened.as_ref().unwrap_or(input);
    let over = content_width(&top) - budget;
    if over > 0 {
        let name = if input.model.is_empty() {
            "no-model"
        } else {
            input.model.as_str()
        };
        let name_max = usize::try_from((cells(name) - over).max(1)).unwrap_or(1);
        top = fit_items(items::top_items(input, glyphs, Some(name_max)), budget);
    }

    let bottom = fit_items(items::bottom_items(input, glyphs), cols - FRAME_COLS);
    Borders { top, bottom, hint }
}

/// The shorter forms of a wait note (`5-hour usage limit · resumes Thu 24 Dec 01:02 (in 2h 13m)`), the longest first: its time, then its countdown.
fn shorter_wait_notes(note: &str) -> Vec<String> {
    let Some(time) = note.split(" · ").nth(1) else {
        return Vec::new();
    };
    let countdown = time.split_once(" (in ").and_then(|(at, left)| {
        let verb = at.strip_prefix("next try").map_or("resumes", |_| "next try");
        Some(format!("{verb} in {}", left.strip_suffix(')')?))
    });
    std::iter::once(time.to_owned()).chain(countdown).collect()
}
