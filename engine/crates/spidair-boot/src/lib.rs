//! The spidair boot animation: the spider drops, grabs the sheet edge, and climbs. The TUI plays it before the first
//! UI frame. [`pose`] is the timeline, [`scene`] paints one pose, [`player`] runs the timeline on the UI thread.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]
#![warn(clippy::string_slice)] // a byte slice of text can split a character: see the lint, and fix or justify each site

pub mod activity;
pub mod first_frame;
pub mod glyph;
pub mod kitty;
pub mod kitty_path;
pub mod model;
pub mod player;
pub mod pose;
pub mod raster;
pub mod scene;
pub mod welcome;
pub mod welcome_data;
