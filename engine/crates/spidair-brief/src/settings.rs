//! On/off decision for the brief. Pure: the caller passes the profile and any saved value.

/// True when the brief is on for a session WITH a UI (the TUI, the line mode, rpc). A saved value wins; unset, it is
/// on except in the `headless` profile.
pub fn brief_enabled(profile: Option<&str>, saved: Option<bool>) -> bool {
    saved.unwrap_or_else(|| profile != Some("headless"))
}

/// True when the brief is on for a print run (`-p`). Measured on the wire (2026-12-01): Node's `-p` sends a
/// 36-character user turn and no `<workspace>` block, whatever profile it is on — so a print run gets no brief unless
/// the operator turns it on explicitly. It cost ~3.7k tokens per run before this and the benchmark runs print.
pub fn brief_enabled_for_print(saved: Option<bool>) -> bool {
    saved.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::brief_enabled;

    #[test]
    fn a_print_run_gets_no_brief_unless_asked() {
        assert!(
            !super::brief_enabled_for_print(None),
            "print (-p) matches Node: no brief"
        );
        assert!(super::brief_enabled_for_print(Some(true)), "an explicit yes wins");
        assert!(!super::brief_enabled_for_print(Some(false)));
    }

    #[test]
    fn unset_is_on_for_interactive_and_off_for_headless() {
        assert!(brief_enabled(Some("interactive"), None));
        assert!(brief_enabled(None, None), "an unknown profile behaves like interactive");
        assert!(
            !brief_enabled(Some("headless"), None),
            "print/benchmark runs do not pay for the brief"
        );
    }

    #[test]
    fn a_saved_value_wins_for_every_profile() {
        assert!(brief_enabled(Some("headless"), Some(true)));
        assert!(!brief_enabled(Some("interactive"), Some(false)));
    }
}
