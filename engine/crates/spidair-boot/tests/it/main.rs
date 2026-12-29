//! Integration tests of the `spidair-boot` crate, one binary (`cargo nextest run -p spidair-boot`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod boot_art;
mod boot_glyph;
mod boot_kitty;
mod boot_kitty_bench;
mod boot_kitty_path;
mod boot_model;
mod boot_parity;
mod boot_raster;
mod boot_scene;
mod boot_welcome;
