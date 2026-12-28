//! Paths in the conversation as links: which texts on the screen may name a file or a folder ([`scan`]), and what is there
//! ([`resolve`]). The transcript hands out its text ([`crate::transcript`]); the app draws the links over it and opens them
//! (`app/links.rs`). It is display only: no message and no request changes.

pub(crate) mod resolve;
pub(crate) mod scan;
