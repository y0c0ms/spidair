//! Mermaid fences in the side panel: a diagram drawn as Unicode text, or a placeholder that points to the panel.
//!
//! The caller renders a fence once with [`render`](fn@render) and caches the result (the panel's transcript keeps the
//! [`Diagram`]); rendering is not repeated per frame, because the layout of a flowchart costs up to a few
//! milliseconds. Then [`fits`] decides the path: a diagram at most as wide as the fit cap (see
//! [`crate::panel::viewer::diagram_cap`], from the full terminal width, never the viewer state) is shown as a
//! [`placeholder`] in the transcript that opens it in the panel; a wider one, or a fence [`render`](fn@render) does not
//! support, is shown as the raw code block. [`DiagramStore`] holds the diagrams the panel
//! has been asked to show and cycles through them; its key bindings belong to the app.
//!
//! Renderer: `mermaid-text` (MIT, pure Rust, text only). It supports flowchart, state, sequence and class
//! diagrams here; other diagram kinds return `None`.

mod fence;
mod render;
mod store;

pub use fence::{drawing_lines, newest_mermaid};
pub use render::{DRAWING_PLACEHOLDER, error, failure, fits, placeholder, render, render_zoomed};
pub use store::DiagramStore;

/// Model hint: the layouts that scroll well in the panel.
pub const PROMPT_HINT: &str = "When a diagram explains structure or flow, write it as a Mermaid fence. Prefer \
`flowchart TD` (top-down) layouts: they are narrow and scroll well in the side panel. Use `flowchart LR`, \
`sequenceDiagram`, `stateDiagram-v2` or `classDiagram` only when the shape needs it, and keep node labels short.";

/// The Mermaid diagram kinds the panel draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `flowchart` or `graph`.
    Flowchart,
    /// `sequenceDiagram`.
    Sequence,
    /// `stateDiagram` or `stateDiagram-v2`.
    State,
    /// `classDiagram`.
    Class,
    /// A fence that does not render: the panel shows the reason (see [`failure`]).
    Error,
}

/// A rendered diagram: plain text lines at their natural width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagram {
    /// The diagram kind.
    pub kind: Kind,
    /// The first node label, or the header line when there is none.
    pub title: String,
    /// The rendered rows, without trailing spaces.
    pub lines: Vec<String>,
    /// Display width of the widest row, in columns (saturating).
    pub width: u16,
    /// Number of rows (saturating).
    pub height: u16,
}
