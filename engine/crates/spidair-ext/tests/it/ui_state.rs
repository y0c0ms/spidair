//! Tests for the host UI state that extensions read and write.

use spidair_ext::ui_state::{HiddenThinking, UiState};

#[test]
fn defaults_show_working_row_collapse_tools_and_no_open_prompts() {
    // spec: EXT.md B8; fork set_working_visible_hides_working_row / tools_expanded_toggle
    let mut state = UiState::default();
    assert!(state.working_visible());
    assert_eq!(state.hidden_thinking_label(), &HiddenThinking::Builtin);
    assert!(!state.tools_expanded());
    assert!(!state.ui_prompt_close("ext.alpha"), "no prompt is open by default");
}

#[test]
fn working_visible_survives_other_changes() {
    // spec: EXT.md B8 "setWorkingVisible sticks across turns"
    let mut state = UiState::default();
    state.set_working_visible(false);
    state.set_hidden_thinking_label(Some("thinking"));
    state.toggle_tools_expanded();
    state.set_tools_expanded(false);
    assert!(state.ui_prompt_open("ext.alpha"));
    assert!(state.ui_prompt_close("ext.alpha"));
    assert!(!state.working_visible(), "nothing else resets the working row");

    state.set_working_visible(true);
    state.set_hidden_thinking_label(None);
    assert!(state.working_visible());
}

#[test]
fn hidden_thinking_label_rules() {
    // spec: EXT.md B8 "setHiddenThinkingLabel("") hides; null restores"
    let mut state = UiState::default();
    state.set_hidden_thinking_label(Some(""));
    assert_eq!(state.hidden_thinking_label(), &HiddenThinking::Hidden);

    state.set_hidden_thinking_label(Some("reasoning…"));
    assert_eq!(
        state.hidden_thinking_label(),
        &HiddenThinking::Custom("reasoning…".to_string())
    );

    state.set_hidden_thinking_label(None);
    assert_eq!(state.hidden_thinking_label(), &HiddenThinking::Builtin);
}

#[test]
fn tools_toggle_and_set_return_values_and_share_state() {
    // spec: EXT.md B8 "getToolsExpanded / setToolsExpanded share state with ctrl+o; pushed once per change"
    let mut state = UiState::default();
    assert!(state.toggle_tools_expanded(), "toggle returns the new value (true)");
    assert!(state.tools_expanded());
    assert!(!state.toggle_tools_expanded(), "toggle returns the new value (false)");
    assert!(!state.tools_expanded());

    assert!(state.set_tools_expanded(true), "a real change reports true");
    assert!(
        !state.toggle_tools_expanded(),
        "toggle sees the value set by the extension"
    );
    assert!(!state.set_tools_expanded(false), "no change reports false");
    assert!(state.set_tools_expanded(true));
    assert!(!state.set_tools_expanded(true), "repeat set is not a change");
    assert!(state.tools_expanded());
}

#[test]
fn ui_prompt_nested_opens_fire_once_and_close_at_zero_is_false() {
    // spec: EXT.md B8 "ui_prompt_start / ui_prompt_end fire for the outermost dialog only"
    let mut state = UiState::default();
    let starts = (0..3).filter(|_| state.ui_prompt_open("ext.alpha")).count();
    assert_eq!(starts, 1, "only the outermost open fires");

    let ends = (0..3).filter(|_| state.ui_prompt_close("ext.alpha")).count();
    assert_eq!(ends, 1, "only the outermost close fires");

    assert!(!state.ui_prompt_close("ext.alpha"), "close at depth 0 is false");
    assert!(state.ui_prompt_open("ext.alpha"), "next dialog is outermost again");
    assert!(state.ui_prompt_close("ext.alpha"));
}

#[test]
fn ui_prompt_depth_is_independent_per_extension_and_never_negative() {
    // spec: EXT.md B8 per-extension outermost; fork ui_prompt_depth_is_tracked_per_extension
    let mut state = UiState::default();
    assert!(state.ui_prompt_open("ext.alpha"));
    assert!(state.ui_prompt_open("ext.beta"), "beta is its own outermost");
    assert!(!state.ui_prompt_open("ext.beta"), "beta nested open is not outermost");
    assert!(!state.ui_prompt_close("ext.beta"), "beta inner close is silent");
    assert!(state.ui_prompt_close("ext.beta"), "beta outermost close fires");
    assert!(state.ui_prompt_close("ext.alpha"), "alpha closes its own outermost");

    for _ in 0..5 {
        assert!(
            !state.ui_prompt_close("ext.alpha"),
            "unmatched closes never report an end"
        );
    }
    assert!(state.ui_prompt_open("ext.alpha"), "depth never went negative");
}
