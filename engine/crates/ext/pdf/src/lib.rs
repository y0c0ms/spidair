//! The `pdf` extension: the PDF view of the side panel. The view is hosted by the Canvas tab (it has no tab of its own):
//! a PDF opened from the Files tab is listed there, and the pages come
//! from the `spidair-pdf` helper (hayro renders, lopdf reads text), which runs as a process of its own and is started on
//! the first PDF. The pack is off by default: `spidair ext install pdf` turns it on. Without it a `.pdf` opens nothing,
//! and the Files tab says what to install.

#[cfg(test)]
mod app_tests;
mod docx;
#[cfg(test)]
#[cfg(unix)]
mod fake_helper;
#[cfg(test)]
mod frame_tests;
pub mod highlight;
pub mod ink;
pub mod layout;
pub mod marks;
pub mod notes_sync;
pub mod overlay;
pub mod pages;
pub mod shapes;
pub mod sheet;
pub mod synctex;
pub mod texts;
pub mod toolbar;
pub mod view;
mod word;
pub mod worker;

pub use view::PdfView;

/// The pack id `spidair ext install` and the settings use.
pub const PACK: &str = "pdf";

/// The side views this pack adds: the PDF view, which the Canvas tab hosts. The `spidair` binary calls this only when the pack is on.
#[must_use]
pub fn side_views() -> Vec<Box<dyn spidair_tui::panel::side::SideView>> {
    vec![Box::new(PdfView::new())]
}
