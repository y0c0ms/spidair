//! Integration tests of the `spidair-tui` crate, one binary (`cargo nextest run -p spidair-tui`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

use std::sync::{Mutex, MutexGuard, PoisonError};

/// The lock of the timing tests that assert a wall-clock budget: they run one at a time, so the other timing tests do
/// not time them. The other tests of the process still share the CPU, so a budget is set with room for that.
pub(crate) fn timing_lock() -> MutexGuard<'static, ()> {
    static TIMING: Mutex<()> = Mutex::new(());
    TIMING.lock().unwrap_or_else(PoisonError::into_inner)
}

mod app;
mod approval;
mod ask_card;
mod ask_dialog;
mod boot_first_frame;
mod boot_player;
mod browser_urlbar_app;
mod chrome;
mod commands;
mod commands_models;
mod commands_session;
mod edit_view;
mod editor;
mod editor_frame;
mod editor_perf;
mod editor_render;
mod esc_focus;
mod external_editor;
mod find_bar;
mod git_status;
mod import_panel;
mod io_cmds;
mod key_record_flood;
mod keys;
mod keys_app;
mod login_panel;
mod mermaid_stream;
mod model_favorites;
mod model_panel;
mod mouse_select;
mod nerd_glyphs;
mod overlay;
mod overlay_frame;
mod overlay_paste;
mod panel;
mod panel_browser;
mod panel_browser_app;
mod panel_diagram;
mod panel_image;
mod panel_perf;
mod panel_settings;
mod panel_side_app;
mod panel_viewer;
mod panel_width;
mod paste_clipboard_app;
mod paste_file;
mod paste_file_app;
mod plan;
mod prompt_frame;
mod queue_app;
mod replay;
mod request_wait;
mod resume_panel;
mod rewind;
mod run_keys;
mod scrollbar;
mod session_cmds;
mod settings_page;
mod settings_tab;
mod side_browser_tab;
mod side_collapse;
mod side_files_local;
mod side_files_refresh;
mod side_images;
mod side_notes;
mod skills_panel;
mod stop_request;
mod todo_resume;
mod transcript;
mod transcript_markdown;
mod transcript_perf;
mod transcript_view;
mod tree_click;
