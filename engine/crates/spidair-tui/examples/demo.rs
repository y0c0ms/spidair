//! The app without an agent: plays the demo script (or a recorded Pi session) and echoes prompts back.
//!
//! `cargo run -p spidair-tui --example demo [-- --replay <session.jsonl>] [--speed N] [--no-script] [--fill N] [--hold]`
//!
//! `--no-script` starts idle, `--fill N` first loads N finished transcript blocks, `--hold` ends with a run that
//! never finishes (the working indicator keeps animating); `engine/tools/tui-bench.py` measures with them.
//!
//! Type `/select`, `/input`, `/confirm` or `/notify <text>` to try the extension UI; anything else is answered
//! with an echo. Ctrl+C twice or Ctrl+D quits.

use std::time::Duration;

use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::footer::FooterData;
use spidair_tui::source::{demo_script, echo_run, pause_before, replay_session};
use spidair_tui::widgets::Level;
use spidair_types::{AgentEvent, AssistantMessage, ContentBlock, Message, UserMessage};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (mut replay, mut speed) = (None, 1.0_f64);
    let (mut no_script, mut fill, mut hold) = (false, 0_usize, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--replay" => replay = args.next(),
            "--speed" => {
                speed = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .ok_or("--speed needs a number")?;
            }
            "--no-script" => no_script = true,
            "--fill" => fill = args.next().and_then(|s| s.parse().ok()).ok_or("--fill needs a count")?,
            "--hold" => hold = true,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    let mut script = match replay {
        Some(path) => replay_session(&std::fs::read_to_string(path)?)?
            .into_iter()
            .map(|ev| (pause_before(&ev), ev))
            .collect(),
        None if no_script => Vec::new(),
        None => demo_script(),
    };
    script.splice(0..0, history(fill));
    if hold {
        script.push((Duration::ZERO, AgentEvent::AgentStart));
    }
    let (agent_tx, agent_rx) = unbounded_channel();
    let (ui_tx, ui_rx) = unbounded_channel();
    let (out_tx, mut out_rx) = unbounded_channel();
    ui_tx.send(UiRequest::SetFooterData(Box::new(FooterData {
        cwd: "~/src/spidair".into(),
        git_branch: Some("main".into()),
        model: Some("claude-demo".into()),
        provider: Some("anthropic".into()),
        thinking_level: Some("medium".into()),
        context_window: 200_000,
        ..FooterData::default()
    })))?;
    // One run at a time, like the agent: prompts typed meanwhile are answered after the current run.
    let (runs_tx, mut runs_rx) = unbounded_channel::<Script>();
    runs_tx.send(script)?;
    tokio::spawn(async move {
        while let Some(script) = runs_rx.recv().await {
            play(script, speed, &agent_tx).await;
        }
    });
    let fake_agent = tokio::spawn(async move {
        while let Some(cmd) = out_rx.recv().await
            && answer(cmd, &runs_tx, &ui_tx)
        {}
    });
    App::run(|| App::new(Theme::default()), agent_rx, ui_rx, out_tx).await?;
    fake_agent.abort();
    Ok(())
}

/// Agent events, each with the pause before it.
type Script = Vec<(Duration, AgentEvent)>;

/// `n` finished transcript blocks at once: prompts and markdown answers by turns.
fn history(n: usize) -> Script {
    (0..n)
        .map(|i| {
            let message = if i % 2 == 0 {
                Message::User(UserMessage::new(format!("Question {i}: what does step {i} do?")))
            } else {
                let text =
                    format!("Step **{i}** reads the input, checks it and writes `out-{i}.json`.\n\n- one\n- two");
                Message::Assistant(AssistantMessage {
                    content: vec![ContentBlock::text(text)],
                    ..AssistantMessage::default()
                })
            };
            (
                Duration::ZERO,
                AgentEvent::MessageEnd {
                    message: Box::new(message),
                },
            )
        })
        .collect()
}

/// Sends `script` to the app, each event after its pause divided by `speed`.
async fn play(script: Script, speed: f64, tx: &UnboundedSender<AgentEvent>) {
    for (pause, ev) in script {
        // A zero pause still costs a timer tick (1 ms); `--fill` sends thousands of events.
        if !pause.is_zero() {
            tokio::time::sleep(pause.div_f64(speed.max(0.01))).await;
        }
        if tx.send(ev).is_err() {
            return;
        }
    }
}

/// The fake agent's answer to `cmd`; `false` on quit.
#[expect(clippy::too_many_lines, reason = "one arm per command: a list, not logic")]
fn answer(cmd: AppCommand, runs: &UnboundedSender<Script>, ui: &UnboundedSender<UiRequest>) -> bool {
    match cmd {
        AppCommand::Prompt(t) | AppCommand::Steer(t) | AppCommand::FollowUp(t) | AppCommand::Continuation(t) => {
            command(&t, runs, ui);
        }
        AppCommand::InterruptTools | AppCommand::Abort | AppCommand::EndWait => notify(ui, "no stop in the demo"),
        AppCommand::Shell { .. } | AppCommand::StopShell => notify(ui, "no commands in the demo"),
        AppCommand::Dequeue => {
            // The demo keeps no queue: nothing to take back.
            ui.send(UiRequest::Dequeued(Vec::new())).ok();
        }
        AppCommand::SetModel { .. }
        | AppCommand::SetSubagentModel { .. }
        | AppCommand::RefreshModels
        | AppCommand::SetThinking(_)
        | AppCommand::SetSwarm(_) => {
            notify(ui, "the demo has no models or swarm: nothing changed");
        }
        AppCommand::NewSession
        | AppCommand::Resume(_)
        | AppCommand::ResumeFile(_)
        | AppCommand::ResumeData
        | AppCommand::DeleteSession { .. }
        | AppCommand::RenameSession { .. }
        | AppCommand::DeleteSesyncSession { .. }
        | AppCommand::ResumePreview { .. }
        | AppCommand::ResumeImport { .. }
        | AppCommand::SkillsData
        | AppCommand::SkillsSet { .. }
        | AppCommand::SkillsRefresh
        | AppCommand::SkillsInstall { .. }
        | AppCommand::Tree
        | AppCommand::TreeTo(_)
        | AppCommand::Revert => {
            notify(ui, "the demo has no sessions: nothing changed");
        }
        AppCommand::Voice(_) => notify(ui, "the demo has no voice helper: nothing changed"),
        AppCommand::Compact => notify(ui, "the demo has nothing to compact"),
        AppCommand::Rewind => notify(ui, "the demo has no files to rewind"),
        AppCommand::Usage => notify(ui, "the demo has no providers to report usage for"),
        AppCommand::Update(_) => notify(ui, "the demo has no release install to update"),
        // The panel width is the host's to persist: the demo has no settings file.
        AppCommand::SetPanelWidth(_) => {}
        AppCommand::Quit => return false,
        AppCommand::Fork
        | AppCommand::Clone
        | AppCommand::Name(_)
        | AppCommand::Reload
        | AppCommand::SessionInfo
        | AppCommand::Export(_)
        | AppCommand::Share
        | AppCommand::Copy
        | AppCommand::SaveSetting { .. }
        | AppCommand::Login(_)
        | AppCommand::Logout(_)
        | AppCommand::ExternalEditor
        | AppCommand::Trust
        | AppCommand::Changelog
        | AppCommand::Bug(_)
        | AppCommand::Todo(_)
        | AppCommand::Afk(_)
        | AppCommand::AfkInline(_)
        | AppCommand::AutoCompact(_)
        | AppCommand::Loop(_)
        | AppCommand::SetFavorite { .. }
        | AppCommand::SetSubagentCapability { .. }
        | AppCommand::ImportProviders(_)
        | AppCommand::OpenBrowser(_)
        | AppCommand::CloseBrowser
        | AppCommand::Restart(_)
        | AppCommand::RestartFailed(_)
        | AppCommand::CancelJob(_)
        | AppCommand::StopRun(_)
        | AppCommand::ReplyRun { .. }
        | AppCommand::AnswerQuestion { .. }
        | AppCommand::InboxDone(_)
        | AppCommand::InboxDismissAll(_)
        | AppCommand::StartQueued
        | AppCommand::OpenSettingsTab
        | AppCommand::McpData
        | AppCommand::McpSetEnabled { .. }
        | AppCommand::McpReconnect(_)
        | AppCommand::McpSignIn(_)
        | AppCommand::FromProgram(_)
        | AppCommand::OpenEditView { .. } => notify(ui, "the demo does not have this command yet"),
    }
    true
}

/// Runs a slash command, or plays an echo of `text`.
fn command(text: &str, runs: &UnboundedSender<Script>, ui: &UnboundedSender<UiRequest>) {
    let ui2 = ui.clone();
    match text.split_once(' ').map_or(text, |(c, _)| c) {
        "/notify" => notify(ui, text.trim_start_matches("/notify").trim()),
        "/select" => {
            let (reply, rx) = oneshot::channel();
            let items = ["claude-sonnet-4-5", "claude-opus-4-1", "gpt-5", "gemini-2.5-pro"];
            let items: Vec<String> = items.map(Into::into).into();
            let shown = items.clone();
            ui.send(UiRequest::Select {
                title: "Select model".into(),
                items,
                reply,
            })
            .ok();
            tokio::spawn(async move {
                let answer = rx.await.ok().flatten().map(|i| shown[i].clone());
                notify(&ui2, &format!("selected: {answer:?}"));
            });
        }
        "/input" => {
            let (reply, rx) = oneshot::channel();
            ui.send(UiRequest::Input {
                title: "Session name".into(),
                placeholder: Some("my session".into()),
                masked: false,
                reply,
            })
            .ok();
            tokio::spawn(async move { notify(&ui2, &format!("input: {:?}", rx.await.ok().flatten())) });
        }
        "/confirm" => {
            let (reply, rx) = oneshot::channel();
            ui.send(UiRequest::Confirm {
                title: "Delete the scratch files?".into(),
                message: "This cannot be undone.".into(),
                reply,
            })
            .ok();
            tokio::spawn(async move { notify(&ui2, &format!("confirmed: {:?}", rx.await.unwrap_or(false))) });
        }
        _ => drop(runs.send(echo_run(text))),
    }
}

fn notify(ui: &UnboundedSender<UiRequest>, text: &str) {
    ui.send(UiRequest::Notify {
        text: text.into(),
        level: Level::Info,
    })
    .ok();
}
