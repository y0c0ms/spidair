//! The `spidair-pdf` helper: renders PDF pages (hayro) and reads their text (lopdf) for the `pdf` extension. It runs as
//! a process of its own, so the renderer never links into the `spidair` binary. The protocol is in [`wire`]; [`serve`] is
//! the loop the binary runs.

pub mod annot;
pub mod appearance;
#[cfg(test)]
mod fixture;
pub mod geometry;
pub mod metrics;
pub mod paint;
pub mod render;
pub mod serve;
pub mod store;
pub mod text;
pub mod textbox;
pub mod wire;
