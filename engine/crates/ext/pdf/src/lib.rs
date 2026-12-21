//! The `pdf` extension: the PDF tab of the side panel. The tab draws a PDF's pages with the image widget; the pages come
//! from the `spidair-pdf` helper (hayro renders, lopdf reads text), which runs as a process of its own and is started on
//! the first PDF. The pack is off by default: `spidair ext install pdf` turns it on. Without it a `.pdf` opens nothing,
//! and the Files tab says what to install.

#[cfg(test)]
mod app_tests;
pub mod highlight;
pub mod ink;
pub mod layout;
pub mod synctex;
pub mod toolbar;
pub mod view;
pub mod worker;

pub use view::PdfView;

/// The pack id `spidair ext install` and the settings use.
pub const PACK: &str = "pdf";

/// The side tabs this pack adds, after the built-in ones. The `spidair` binary calls this only when the pack is on.
#[must_use]
pub fn side_views() -> Vec<Box<dyn spidair_tui::panel::side::SideView>> {
    vec![Box::new(PdfView::new())]
}
