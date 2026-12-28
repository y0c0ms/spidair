//! The footer's values: the cwd, model and thinking level from startup, and the session totals (tokens, cost, context
//! use) from the assistant messages the agent finishes. The git branch is not here: the prompt frame's git watch reads
//! it (and the dirty count) off the UI thread.

use std::path::Path;

use spidair_tui::footer::FooterData;
use spidair_types::{Message, Model, ThinkingLevel};

/// The footer values at startup: the cwd, the model, and the totals of `messages` (a resumed conversation). The
/// session name is not shown yet: the session format has no name entry.
pub(crate) fn startup(cwd: &Path, model: &Model, thinking: ThinkingLevel, messages: &[Message]) -> FooterData {
    let mut data = FooterData {
        cwd: display_cwd(cwd, std::env::home_dir().as_deref()),
        model: Some(model.id.clone()),
        provider: Some(model.provider.clone()),
        thinking_level: model.reasoning.then(|| thinking.as_str().to_owned()),
        context_window: model.context_window,
        ..FooterData::default()
    };
    for message in messages {
        data.add_message(message);
    }
    // The whole-context estimate merges the system messages, as Pi's does; without messages the context stays unknown.
    if !messages.is_empty() {
        data.set_context(messages);
    }
    data
}

/// `path` with the home dir shown as `~` (`~` itself, or `~/...`); other paths unchanged.
fn display_cwd(cwd: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| cwd.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => cwd.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Cell;
    use spidair_tui::app::{App, UiRequest};
    use spidair_tui::theme::Theme;
    use spidair_types::{AgentEvent, AssistantMessage, Cost, StopReason, Usage, UserMessage};

    use super::*;

    fn model(reasoning: bool) -> Model {
        Model {
            id: "claude-x".into(),
            provider: "anthropic".into(),
            reasoning,
            context_window: 200_000,
            ..Model::default()
        }
    }

    fn answer(input: u64, output: u64, cost: f64) -> AssistantMessage {
        AssistantMessage {
            stop_reason: StopReason::Stop,
            usage: Usage {
                input,
                output,
                cache_read: 7,
                cache_write: 3,
                total_tokens: input + output + 10,
                cost: Cost {
                    total: cost,
                    ..Cost::default()
                },
                ..Usage::default()
            },
            ..AssistantMessage::default()
        }
    }

    fn end(message: Message) -> AgentEvent {
        AgentEvent::MessageEnd {
            message: Box::new(message),
        }
    }

    #[test]
    fn startup_shows_model_and_thinking_only_for_reasoning_models() {
        let data = startup(Path::new("/nowhere/p"), &model(true), ThinkingLevel::High, &[]);
        assert_eq!(data.model.as_deref(), Some("claude-x"));
        assert_eq!(data.provider.as_deref(), Some("anthropic"));
        assert_eq!(data.thinking_level.as_deref(), Some("high"));
        assert_eq!(
            (data.context_window, data.context_used, data.cost),
            (200_000, None, 0.0)
        );
        assert_eq!(data.cwd, "/nowhere/p");
        let plain = startup(Path::new("/nowhere/p"), &model(false), ThinkingLevel::High, &[]);
        assert_eq!(plain.thinking_level, None);
    }

    #[test]
    fn startup_totals_the_resumed_answers() {
        let messages = [
            Message::User(UserMessage::new("hi")),
            Message::Assistant(answer(100, 20, 0.5)),
            Message::Assistant(answer(200, 30, 0.25)),
        ];
        let data = startup(Path::new("/p"), &model(true), ThinkingLevel::Off, &messages);
        assert_eq!((data.tokens_in, data.tokens_out), (300, 50));
        assert_eq!((data.cache_read, data.cache_write), (14, 6));
        assert_eq!(data.cost, 0.75);
        assert_eq!(data.context_used, Some(240));
    }

    #[test]
    fn finished_answers_add_usage_and_other_events_do_not() {
        let mut data = FooterData::default();
        assert!(data.add_event(&end(Message::Assistant(answer(10, 5, 0.1)))));
        assert_eq!((data.tokens_in, data.tokens_out, data.context_used), (10, 5, Some(25)));
        assert!(
            data.add_event(&end(Message::User(UserMessage::new("q")))),
            "the context estimate moves"
        );
        assert_eq!(
            data.context_used,
            Some(26),
            "one character is one estimated token, plus the answer"
        );
        assert!(!data.add_event(&AgentEvent::AgentStart));
        assert_eq!(data.tokens_in, 10);
    }

    #[test]
    fn home_is_shown_as_tilde() {
        let home = Path::new("h").join("u");
        let tilde_src = Path::new("~").join("src");
        assert_eq!(display_cwd(&home, Some(&home)), "~");
        assert_eq!(
            display_cwd(&home.join("src"), Some(&home)),
            tilde_src.display().to_string()
        );
        assert_eq!(display_cwd(Path::new("/x/y"), Some(&home)), "/x/y");
        assert_eq!(
            display_cwd(&home.join("src"), None),
            home.join("src").display().to_string()
        );
    }

    /// The rendered screen as text, one row per line.
    fn screen(app: &mut App) -> String {
        let mut term = Terminal::new(TestBackend::new(100, 12)).unwrap();
        term.draw(|f| app.draw(f)).unwrap();
        let buffer = term.backend().buffer();
        let width = usize::from(buffer.area.width);
        buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(Cell::symbol).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A repository on `branch` with one commit, in a temp directory.
    fn repository(branch: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .arg("-C")
                .arg(dir.path())
                .args(args)
                .stdin(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-q", "-b", branch]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ]);
        dir
    }

    /// The host's footer reaches the frame: the branch is not in the frame until the git watch has polled, and then it
    /// is (the host itself never runs git for it).
    #[test]
    fn a_branch_shows_in_the_frame_once_the_watch_polls() {
        let dir = repository("feature/host");
        let footer = startup(dir.path(), &model(true), ThinkingLevel::Off, &[]);
        let mut app = App::new(Theme::default());
        let t0 = Instant::now();
        app.handle_ui(UiRequest::SetFooterData(Box::new(footer)), t0);
        assert!(!screen(&mut app).contains("feature/host"), "no poll yet, no branch");
        let stop = Instant::now() + Duration::from_secs(20);
        loop {
            app.tick(Instant::now());
            if screen(&mut app).contains("feature/host") {
                break;
            }
            assert!(
                Instant::now() < stop,
                "the branch never reached the frame:\n{}",
                screen(&mut app)
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
