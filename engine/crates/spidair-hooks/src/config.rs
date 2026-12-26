//! The `hooks` settings: commands per event, selected by a matcher.

use serde::Deserialize;

/// The `hooks` settings value: commands per Claude Code event. Events not listed here are ignored.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct HooksConfig {
    /// Before a tool call runs.
    #[serde(rename = "PreToolUse", default)]
    pub pre_tool_use: Vec<Group>,
    /// After a tool result (also its partial updates).
    #[serde(rename = "PostToolUse", default)]
    pub post_tool_use: Vec<Group>,
    /// When a user prompt is submitted.
    #[serde(rename = "UserPromptSubmit", default)]
    pub user_prompt_submit: Vec<Group>,
    /// When a turn without tool calls ends.
    #[serde(rename = "Stop", default)]
    pub stop: Vec<Group>,
    /// When the session starts.
    #[serde(rename = "SessionStart", default)]
    pub session_start: Vec<Group>,
    /// When the session ends.
    #[serde(rename = "SessionEnd", default)]
    pub session_end: Vec<Group>,
    /// Notifications (fired by [`crate::ShellHooks::fire_notification`]).
    #[serde(rename = "Notification", default)]
    pub notification: Vec<Group>,
}

/// A matcher and the commands it selects.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Group {
    /// `""` or `"*"`: every tool. Otherwise `|`-separated exact tool names (Claude Code takes a regex). Only tool
    /// events use it; the other events run every group.
    #[serde(default)]
    pub matcher: String,
    /// The commands of this group, in order.
    #[serde(default)]
    pub hooks: Vec<HookCommand>,
}

/// One hook command.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct HookCommand {
    /// Only `"command"` runs; another type is reported and skipped.
    #[serde(rename = "type", default = "command_type")]
    pub kind: String,
    /// The command line, run with `sh -c` (Git Bash or `cmd /C` on Windows). A hook of another type has none; one of type
    /// `command` without it is reported and skipped.
    #[serde(default)]
    pub command: String,
    /// Seconds before the command and its process group are killed (default 30, at least 1).
    #[serde(default = "default_timeout")]
    pub timeout: u64,
}

fn command_type() -> String {
    "command".to_owned()
}

fn default_timeout() -> u64 {
    30
}

impl Group {
    /// True when the group runs for `tool`; `None` (a non-tool event) selects every group.
    pub(crate) fn selects(&self, tool: Option<&str>) -> bool {
        let matcher = self.matcher.trim();
        match tool {
            None => true,
            Some(name) => matcher.is_empty() || matcher == "*" || matcher.split('|').any(|p| p.trim() == name),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(matcher: &str) -> Group {
        Group {
            matcher: matcher.to_owned(),
            hooks: Vec::new(),
        }
    }

    #[test]
    fn empty_and_star_match_every_tool() {
        assert!(group("").selects(Some("bash")));
        assert!(group("*").selects(Some("bash")));
    }

    #[test]
    fn pipe_list_matches_exact_names_only() {
        let g = group("bash | edit");
        assert!(g.selects(Some("bash")));
        assert!(g.selects(Some("edit")));
        assert!(!g.selects(Some("bashful")));
        assert!(!g.selects(Some("read")));
    }

    #[test]
    fn non_tool_events_select_every_group() {
        assert!(group("bash").selects(None));
    }

    #[test]
    fn settings_shape_parses_with_defaults() {
        let json = r#"{"PreToolUse":[{"matcher":"bash","hooks":[{"type":"command","command":"x"}]}],
            "Stop":[{"hooks":[{"command":"y","timeout":5}]}],"Other":[]}"#;
        let cfg: HooksConfig = serde_json::from_str(json).expect("parses");
        assert_eq!(cfg.pre_tool_use[0].hooks[0].command, "x");
        assert_eq!(cfg.pre_tool_use[0].hooks[0].timeout, 30);
        assert_eq!(cfg.pre_tool_use[0].hooks[0].kind, "command");
        assert_eq!(cfg.stop[0].matcher, "");
        assert_eq!(cfg.stop[0].hooks[0].timeout, 5);
        assert_eq!(cfg.post_tool_use, Vec::<Group>::new());
    }
}
