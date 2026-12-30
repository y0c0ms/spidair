//! `spidair update` and the terminal UI's `/update`: the release install under `~/.local/lib/spidair`.
//!
//! Only the layout under `~/.local/lib/spidair` is updated. A spidair that runs from anywhere else (a checkout's build, a
//! program copied by hand) is told why, and that `spidair install` sets the layout up (`cmd_install`). [`spidair_update`]
//! does the work; this module is the command line's and the terminal's wording.

use std::fmt::Write as _;
use std::io::{IsTerminal as _, Write as _};
use std::path::Path;
use std::process::ExitCode;

use spidair_tui::app::UiRequest;
use spidair_tui::widgets::Level;
use spidair_update::{
    Check, InstallOutcome, Layout, ReleaseClient, ReleaseTrust, UpdateConfig, UpdateError, check, check_version,
    install, rollback,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use crate::args::UpdateArgs;

/// `spidair update [--check] [--channel stable] [--rollback] [--to <version>] [--yes]`.
pub(crate) fn run(args: &UpdateArgs) -> ExitCode {
    let result = settings_update().and_then(|update| {
        let config = UpdateConfig::from_process(&update).map_err(UpdateError::Refused)?;
        let layout = Layout::locate()?;
        run_inner(args, config, &layout)
    });
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("spidair update: {}", explain(&error));
            ExitCode::FAILURE
        }
    }
}

fn run_inner(args: &UpdateArgs, config: UpdateConfig, layout: &Layout) -> Result<ExitCode, UpdateError> {
    // Only stable releases are published; the flag is there so a script can say so out loud.
    match args.channel {
        crate::args::UpdateChannel::Stable => {}
    }
    let current = spidair_update::running_version();
    println!("spidair {}", crate::build_identity::version_string());
    if args.rollback {
        require_managed(layout, &config)?;
        let (from, to) = rollback(layout)?;
        println!("rolled back from spidair {from} to {to}");
        println!("restart spidair to run {to}");
        return Ok(ExitCode::SUCCESS);
    }
    // A spidair outside the layout is told how to install itself before any network request.
    if !args.check {
        require_managed(layout, &config)?;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| UpdateError::Refused(format!("runtime: {e}")))?;
    runtime.block_on(async {
        let client = ReleaseClient::new(config)?;
        // `--to` names the release: asking for the newest one first would answer "up to date" on a downgrade and show
        // the wrong version in the prompt.
        let found = match &args.to {
            Some(wanted) => check_version(&client, &current, wanted).await?,
            None => check(&client, &current).await?,
        };
        let Check::Available { version, .. } = &found else {
            println!("spidair {current} is up to date");
            return Ok(ExitCode::SUCCESS);
        };
        print!("{}", describe(&found, args.to.is_some()));
        if args.check {
            return Ok(ExitCode::SUCCESS);
        }
        if !args.yes && !confirm(&format!("Install spidair {version}?"))? {
            println!("nothing changed");
            return Ok(ExitCode::SUCCESS);
        }
        let trust = ReleaseTrust::embedded()?;
        let wanted = args.to.clone();
        let outcome = install(&client, layout, &trust, wanted.as_ref(), &current).await?;
        println!("{}", installed(&outcome, layout));
        Ok(ExitCode::SUCCESS)
    })
}

/// The `update` block of `settings.json` (the agent dir's), or nothing when there is no settings file.
fn settings_update() -> Result<serde_json::Value, UpdateError> {
    let dir = spidair_config::AgentDir::locate().map_err(|e| UpdateError::Refused(format!("spidair's config: {e}")))?;
    let settings = spidair_config::Settings::load(&dir.path().join("settings.json"))
        .map_err(|e| UpdateError::Refused(format!("spidair's settings: {e}")))?;
    Ok(settings.update)
}

/// Why this spidair cannot be updated or rolled back, or `None` when it can.
fn refusal(layout: &Layout, config: &UpdateConfig) -> Result<Option<String>, UpdateError> {
    let exe = std::env::current_exe().map_err(UpdateError::Io)?;
    refusal_of(&exe, layout, config)
}

/// [`refusal`] for the program `exe`: it has to run from the layout, and nothing else may lie where the `current` link
/// belongs. A link that is only missing is no reason: the update makes it.
fn refusal_of(exe: &Path, layout: &Layout, config: &UpdateConfig) -> Result<Option<String>, UpdateError> {
    let link_can_be_made = || Ok::<_, UpdateError>(layout.current()?.is_some() || !layout.current_link().exists());
    if layout.is_managed(exe) && link_can_be_made()? {
        return Ok(None);
    }
    let dev = crate::build_identity::is_dev_build();
    Ok(Some(refusal_text(exe, layout, config, dev)))
}

fn require_managed(layout: &Layout, config: &UpdateConfig) -> Result<(), UpdateError> {
    refusal(layout, config)?.map_or(Ok(()), |text| Err(UpdateError::Refused(text)))
}

/// The refusal: what is wrong, and the command that puts it right, on a line of its own. The command is for the program's
/// own folder, so it is the same in cmd and PowerShell, with or without a space in the path. Short: `/update` shows it in
/// a dialog of ten rows.
fn refusal_text(exe: &Path, layout: &Layout, config: &UpdateConfig, dev: bool) -> String {
    let folder = exe.parent().unwrap_or(exe).display();
    let install = crate::cmd_install::COMMAND;
    if layout.is_managed(exe) {
        return format!(
            "Nothing was changed: something else is in the place of the link to the active version.\n  its place: \
             {}\nTo put that right, run this in a terminal in {folder}:\n  {install}",
            layout.current_link().display()
        );
    }
    if dev {
        return format!(
            "Nothing was changed: this spidair is a development build, which no release updates.\n  it runs from: \
             {folder}\nTo get a release, download its archive from {}, unpack it, and run this in a terminal in its \
             folder:\n  {install}",
            config.releases_page()
        );
    }
    format!(
        "Nothing was changed: this spidair was put in its folder by hand, so there is no install to update.\n  it runs \
         from: {folder}\nTo make an install of the files you have (no download, no admin rights), run this in a terminal \
         in that folder:\n  {install}\nSettings, keys and sessions stay as they are."
    )
}

/// The error in words, with a way on when the network refuses the download.
fn explain(error: &UpdateError) -> String {
    match error {
        UpdateError::Http {
            status: 403 | 407 | 451,
            ..
        } => format!(
            "{error}\nThe server, or a filter of this network, refuses this download; nothing was changed. On a company \
             network, ask IT to allow it. A release archive that you may download is installed with `{}` in its unpacked \
             folder.",
            crate::cmd_install::COMMAND
        ),
        _ => error.to_string(),
    }
}

/// The release and its notes: `latest` is the newest stable one; `target` is the version `--to` named (which can be
/// older than the running one).
fn describe(found: &Check, named: bool) -> String {
    match found {
        Check::UpToDate { current } => format!("spidair {current} is up to date\n"),
        Check::Available {
            current,
            version,
            notes,
        } => {
            let label = if named { "target:" } else { "latest:" };
            let mut text = format!("current: {current}\n{label}  {version}\n");
            if !notes.is_empty() {
                text.push('\n');
                text.push_str(notes.trim_end());
                text.push('\n');
            }
            text
        }
    }
}

fn installed(outcome: &InstallOutcome, layout: &Layout) -> String {
    let mut text = match &outcome.commit {
        Some(commit) => format!("spidair {} installed ({commit})\n", outcome.version),
        None => format!("spidair {} installed\n", outcome.version),
    };
    if outcome.replaced_broken {
        let _ = writeln!(
            text,
            "the copy of spidair {} on disk did not run and was replaced by the download",
            outcome.version
        );
    }
    if let Some(previous) = &outcome.previous {
        let _ = writeln!(text, "spidair {previous} is kept for `spidair update --rollback`");
    }
    let _ = write!(
        text,
        "restart spidair to run {} (installed in {})",
        outcome.version,
        layout.version_dir(&outcome.version).display()
    );
    text
}

/// Asks on the terminal; without one (a script) the install needs `--yes`.
fn confirm(question: &str) -> Result<bool, UpdateError> {
    if !std::io::stdin().is_terminal() {
        return Err(UpdateError::Refused(
            "stdin is not a terminal: pass --yes to install without asking".to_owned(),
        ));
    }
    print!("{question} [y/N] ");
    std::io::stdout().flush().map_err(UpdateError::Io)?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).map_err(UpdateError::Io)?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// `/update [check|rollback]` in the terminal UI: the host runs it in a task of its own, so the command loop keeps
/// reading, and asks for the install with a dialog.
///
/// After an install the notice points at `/restart`: with no path it runs the `current` version of a release install
/// (the one just installed), through the restart's preflight and hand-over, so the session carries on in it.
pub(crate) fn spawn_tui(ui: UnboundedSender<UiRequest>, agent_dir: &Path, args: &str) {
    let settings = spidair_config::Settings::load(&agent_dir.join("settings.json")).unwrap_or_default();
    let action = args.trim().to_owned();
    let dev = crate::build_identity::is_dev_build().then(crate::build_identity::version_string);
    tokio::spawn(async move {
        let outcome = match Layout::locate() {
            Ok(layout) => match UpdateConfig::from_process(&settings.update) {
                Ok(config) => run_tui(&ui, config, &layout, &action, dev.as_deref()).await,
                Err(why) => Err(UpdateError::Refused(why)),
            },
            Err(error) => Err(error),
        };
        if let Err(error) = outcome {
            tell_failure(&ui, &explain(&error));
        }
    });
}

async fn run_tui(
    ui: &UnboundedSender<UiRequest>,
    config: UpdateConfig,
    layout: &Layout,
    action: &str,
    dev: Option<&str>,
) -> Result<(), UpdateError> {
    let current = spidair_update::running_version();
    let client = ReleaseClient::new(config)?;
    match action {
        "rollback" => {
            if !managed_here(ui, layout, client.config())? {
                return Ok(());
            }
            let (from, to) = rollback(layout)?;
            notify(
                ui,
                &format!("rolled back from spidair {from} to {to}; /restart runs it in this session"),
                Level::Info,
            );
            Ok(())
        }
        "" | "check" => {
            if action.is_empty() && !managed_here(ui, layout, client.config())? {
                return Ok(());
            }
            if action == "check" {
                notify(ui, "Checking for a new version…", Level::Info);
            }
            let found = check(&client, &current).await?;
            let Check::Available { version, notes, .. } = &found else {
                offer(ui, None);
                // Short lines: a notice is cut at the panel's edge.
                let text = match dev {
                    Some(_) => format!("no release is newer than this dev build ({current})"),
                    None => format!("spidair {current} is up to date"),
                };
                notify(ui, &text, Level::Info);
                return Ok(());
            };
            // A development build is not a release, so a check never calls one an update; a bare /update in a release
            // install still asks to install it.
            if dev.is_some() && action == "check" {
                offer(ui, None);
                notify(
                    ui,
                    &format!("{version} is released; not offered to a dev build"),
                    Level::Info,
                );
                if layout.is_managed(&std::env::current_exe().map_err(UpdateError::Io)?) {
                    notify(ui, "/update installs it over this dev build", Level::Info);
                }
                return Ok(());
            }
            // Installed by an earlier /update and not restarted into: there is nothing left to install.
            if layout.current()?.as_ref() == Some(version) {
                offer(ui, None);
                notify(
                    ui,
                    &format!("spidair {version} is installed; /restart runs it in this session"),
                    Level::Info,
                );
                return Ok(());
            }
            if dev.is_none() {
                offer(ui, Some(version.to_string()));
            }
            // `check` only reports (as the command line's `--check` does): the install is the bare `/update`'s job.
            if action == "check" {
                report_release(ui, version, notes);
                return Ok(());
            }
            show_available(ui, layout, &client, &found).await
        }
        other => {
            notify(
                ui,
                &format!("/update: unknown argument {other:?} (check | rollback)"),
                Level::Error,
            );
            Ok(())
        }
    }
}

/// `/update check`: the newer release and its notes as notices. It installs nothing; the bare `/update` does.
fn report_release(ui: &UnboundedSender<UiRequest>, version: &semver::Version, notes: &str) {
    notify(
        ui,
        &format!("spidair {version} is released; /update installs it"),
        Level::Info,
    );
    for line in notes.lines().filter(|line| !line.trim().is_empty()).take(4) {
        notify(ui, line, Level::Info);
    }
}

/// The release and its notes, then the install if it is confirmed and the binary is a release install.
async fn show_available(
    ui: &UnboundedSender<UiRequest>,
    layout: &Layout,
    client: &ReleaseClient,
    found: &Check,
) -> Result<(), UpdateError> {
    let Check::Available {
        current,
        version,
        notes,
    } = found
    else {
        return Ok(());
    };
    let mut message = format!("spidair {current} -> {version}");
    if !notes.is_empty() {
        message.push_str("\n\n");
        message.push_str(notes.trim_end());
    }
    let (reply, yes) = oneshot::channel();
    if ui
        .send(UiRequest::Confirm {
            title: format!("Install spidair {version}?"),
            message,
            reply,
        })
        .is_err()
    {
        return Ok(());
    }
    if !yes.await.unwrap_or(false) {
        return Ok(());
    }
    let trust = ReleaseTrust::embedded()?;
    let outcome = install(client, layout, &trust, None, current).await?;
    offer(ui, None);
    if outcome.replaced_broken {
        notify(
            ui,
            &format!(
                "the copy of spidair {} on disk did not run and was downloaded again",
                outcome.version
            ),
            Level::Info,
        );
    }
    notify(ui, &format!("spidair {} installed", outcome.version), Level::Info);
    notify(
        ui,
        &format!(
            "/restart runs {} in this session; `/update rollback` goes back to the previous version",
            outcome.version
        ),
        Level::Info,
    );
    Ok(())
}

/// Whether this binary can be updated; one that cannot is told why and how to change that, and the command stops there.
fn managed_here(ui: &UnboundedSender<UiRequest>, layout: &Layout, config: &UpdateConfig) -> Result<bool, UpdateError> {
    let refused = refusal(layout, config)?;
    if let Some(text) = &refused {
        tell_failure(ui, text);
    }
    Ok(refused.is_none())
}

/// Why an update did not happen: one line is a notice; a text with steps to take is a dialog, because a notice joins the
/// lines, is cut after a few of them and fades.
fn tell_failure(ui: &UnboundedSender<UiRequest>, text: &str) {
    if text.contains('\n') {
        ui.send(UiRequest::Report {
            title: "spidair was not updated".to_owned(),
            lines: text.lines().map(str::to_owned).collect(),
        })
        .ok();
    } else {
        notify(ui, &format!("update: {text}"), Level::Error);
    }
}

/// Tells the Settings tab which newer release its button installs (`None`: the button checks again).
fn offer(ui: &UnboundedSender<UiRequest>, version: Option<String>) {
    ui.send(UiRequest::SetUpdate(version)).ok();
}

fn notify(ui: &UnboundedSender<UiRequest>, text: &str, level: Level) {
    ui.send(UiRequest::Notify {
        text: text.to_owned(),
        level,
    })
    .ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use semver::Version;
    use serde_json::json;

    #[test]
    fn the_refusal_says_why_and_names_the_install_command() {
        let layout = Layout::for_home(Path::new("/home/user"));
        let exe = Path::new("/opt/my tools/spidair");
        let hand = refusal_text(exe, &layout, &UpdateConfig::github(), false);
        for part in [
            "Nothing was changed",
            "by hand",
            "it runs from: /opt/my tools\n",
            &format!("\n  {}\n", crate::cmd_install::COMMAND),
            "Settings, keys and sessions stay",
        ] {
            assert!(hand.contains(part), "{part:?} in {hand}");
        }
        assert!(
            !hand.contains("development build") && !hand.contains("install.sh"),
            "{hand}"
        );
        // A checkout's build is no release: it is sent to one, not told to install itself.
        let dev = refusal_text(exe, &layout, &UpdateConfig::github(), true);
        assert!(
            dev.contains("development build") && dev.contains("https://github.com/y0c0ms/spidair/releases"),
            "{dev}"
        );
        assert!(dev.contains(crate::cmd_install::COMMAND), "{dev}");
        // In the layout, but with a folder in the place of `current`.
        let inside = layout.binary(&Version::new(0, 2, 13));
        let broken = refusal_text(&inside, &layout, &UpdateConfig::github(), true);
        let link = layout.current_link().display().to_string();
        assert!(broken.contains(&link) && broken.contains("something else"), "{broken}");
        assert!(broken.contains(crate::cmd_install::COMMAND), "{broken}");
        // The path of the machine that built this binary is never named (CI's workspace, on a release build).
        assert!(!dev.contains(env!("CARGO_MANIFEST_DIR")), "{dev}");
    }

    #[test]
    fn only_an_install_that_an_update_can_replace_is_not_refused() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        let version = Version::new(0, 1, 0);
        let exe = layout.binary(&version);
        std::fs::create_dir_all(layout.version_dir(&version)).unwrap();
        std::fs::write(&exe, "x").unwrap();
        let refused = |exe: &Path| refusal_of(exe, &layout, &UpdateConfig::github()).unwrap().is_some();
        // A crash in the middle of a swap leaves no link: the update makes it again.
        assert!(!refused(&exe), "a missing link");
        layout.swap_to(&version).unwrap();
        assert!(!refused(&exe), "a whole install");
        assert!(
            refused(&home.path().join("Downloads/spidair")),
            "a program put there by hand"
        );
        // An install laid out by hand: a real folder in the place of the link.
        let other = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(other.path());
        std::fs::create_dir_all(layout.current_link()).unwrap();
        let inside = layout.current_link().join("spidair");
        assert!(refusal_of(&inside, &layout, &UpdateConfig::github()).unwrap().is_some());
    }

    #[test]
    fn a_failure_of_one_line_is_a_notice() {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tell_failure(&ui, "network: no route");
        let Some(UiRequest::Notify { text, level }) = rx.try_recv().ok() else {
            panic!("a notice")
        };
        assert_eq!((text.as_str(), level), ("update: network: no route", Level::Error));
    }

    #[test]
    fn a_download_that_a_filter_refuses_is_explained_and_other_errors_are_not() {
        let refused = |status| UpdateError::Http {
            status,
            url: "https://github.com/x".to_owned(),
        };
        let text = explain(&refused(403));
        assert!(text.starts_with("http 403 from https://github.com/x\n"), "{text}");
        assert!(
            text.contains("ask IT") && text.contains(crate::cmd_install::COMMAND),
            "{text}"
        );
        assert_eq!(explain(&refused(500)), "http 500 from https://github.com/x");
    }

    #[test]
    fn the_wording_names_both_versions_and_notes() {
        let found = Check::Available {
            current: Version::new(0, 1, 0),
            version: Version::new(0, 1, 1),
            notes: "- a fix\n".to_owned(),
        };
        let text = describe(&found, false);
        assert!(text.contains("current: 0.1.0"), "{text}");
        assert!(text.contains("latest:  0.1.1"), "{text}");
        assert!(text.contains("- a fix"), "{text}");
        assert!(
            describe(
                &Check::UpToDate {
                    current: spidair_update::running_version()
                },
                false
            )
            .contains("up to date")
        );
    }

    #[test]
    fn a_named_target_is_labelled_as_the_target_not_the_latest() {
        let found = Check::Available {
            current: Version::new(0, 1, 0),
            version: Version::new(0, 0, 9),
            notes: String::new(),
        };
        let text = describe(&found, true);
        assert!(text.contains("current: 0.1.0"), "{text}");
        assert!(text.contains("target:  0.0.9"), "{text}");
        assert!(!text.contains("latest"), "{text}");
    }

    #[test]
    fn the_outcome_names_the_commit_and_the_previous_version() {
        let layout = Layout::for_home(Path::new("/home/x"));
        let outcome = InstallOutcome {
            version: Version::new(0, 1, 1),
            previous: Some(Version::new(0, 1, 0)),
            commit: Some("deadbeef".to_owned()),
            restart: false,
            replaced_broken: false,
        };
        let text = installed(&outcome, &layout);
        assert!(text.contains("0.1.1 installed (deadbeef)"), "{text}");
        assert!(text.contains("0.1.0 is kept"), "{text}");
        assert!(text.contains("restart spidair"), "{text}");
        assert!(!text.contains("did not run"), "{text}");
    }

    #[test]
    fn the_outcome_of_a_broken_copy_replaced_says_so() {
        let layout = Layout::for_home(Path::new("/home/x"));
        let outcome = InstallOutcome {
            version: Version::new(0, 1, 1),
            previous: None,
            commit: Some("deadbeef".to_owned()),
            restart: false,
            replaced_broken: true,
        };
        let text = installed(&outcome, &layout);
        assert!(
            text.contains("the copy of spidair 0.1.1 on disk did not run and was replaced by the download"),
            "{text}"
        );
    }

    /// A Forgejo release listing at the API path, answering `body`.
    async fn releases_at(server: &wiremock::MockServer, body: serde_json::Value) {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/api/v1/repos/y0c0ms/spidair/releases"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    fn newer_release() -> serde_json::Value {
        let asset = |name: &str| json!({"name": name, "browser_download_url": format!("/d/{name}"), "size": 1});
        let archive = if cfg!(windows) {
            "spidair-9.9.9-x86_64-pc-windows-gnu.zip"
        } else {
            "spidair-9.9.9-x86_64-unknown-linux-gnu.tar.gz"
        };
        json!([{"tag_name": "v9.9.9", "body": "- faster", "draft": false, "prerelease": false,
            "assets": [asset(archive), asset("SHA384SUMS"), asset("SHA384SUMS.mldsa")]}])
    }

    fn source(server: &wiremock::MockServer) -> UpdateConfig {
        UpdateConfig::new(server.uri(), "y0c0ms/spidair", None)
    }

    fn update_args(check: bool, to: Option<Version>) -> UpdateArgs {
        UpdateArgs {
            check,
            channel: crate::args::UpdateChannel::Stable,
            rollback: false,
            to,
            yes: false,
        }
    }

    async fn notice_of(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> (String, Level) {
        let Some(UiRequest::Notify { text, level, .. }) = rx.recv().await else {
            panic!("a notice")
        };
        (text, level)
    }

    /// The dialog of a refusal, in which the command can be read whole.
    async fn report_of(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> (String, Vec<String>) {
        let Some(UiRequest::Report { title, lines }) = rx.recv().await else {
            panic!("a dialog")
        };
        (title, lines)
    }

    fn seen_as(request: UiRequest) -> String {
        match request {
            UiRequest::SetUpdate(version) => format!("offer {version:?}"),
            UiRequest::Notify { text, .. } => text,
            UiRequest::Confirm { title, reply, .. } => {
                reply.send(false).unwrap();
                title
            }
            _ => panic!("an unexpected request"),
        }
    }

    /// What a run sent to the screen: the offers on the Settings button, the notices, and the titles of the dialogs
    /// (answered no).
    async fn screen_of(server: &wiremock::MockServer, layout: &Layout, action: &str, dev: Option<&str>) -> Vec<String> {
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let seen = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(request) = rx.recv().await {
                seen.push(seen_as(request));
            }
            seen
        });
        run_tui(&ui, source(server), layout, action, dev).await.unwrap();
        drop(ui);
        seen.await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_command_reads_the_source_of_the_settings_file_and_answers_on_the_screen() {
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let agent = tempfile::tempdir().unwrap();
        let settings = json!({"update": {"baseUrl": server.uri(), "repo": "y0c0ms/spidair"}});
        std::fs::write(agent.path().join("settings.json"), settings.to_string()).unwrap();
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        spawn_tui(ui, agent.path(), " check ");
        let first = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv()).await;
        let Ok(Some(UiRequest::Notify { text, .. })) = first else {
            panic!("a notice")
        };
        assert_eq!(text, "Checking for a new version…");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_offers_only_a_newer_release_on_the_settings_button() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let seen = screen_of(&server, &layout, "check", None).await;
        assert_eq!(
            seen,
            [
                "Checking for a new version…",
                "offer Some(\"9.9.9\")",
                "spidair 9.9.9 is released; /update installs it",
                "- faster"
            ]
        );

        let older = wiremock::MockServer::start().await;
        releases_at(&older, json!([{"tag_name": "v0.0.1"}])).await;
        let seen = screen_of(&older, &layout, "check", None).await;
        assert_eq!(seen[1], "offer None");
        assert!(seen[2].ends_with("is up to date"), "{seen:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_development_build_is_never_offered_an_update() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let build = "0.2.11 (dev, abc123, built 2026-12-24)";
        let current = spidair_update::running_version();
        let seen = screen_of(&server, &layout, "check", Some(build)).await;
        assert_eq!(seen[1], "offer None", "{seen:?}");
        assert_eq!(seen[2], "9.9.9 is released; not offered to a dev build");
        assert_eq!(seen.len(), 3, "no dialog: {seen:?}");

        let older = wiremock::MockServer::start().await;
        releases_at(&older, json!([])).await;
        let seen = screen_of(&older, &layout, "check", Some(build)).await;
        assert_eq!(seen[2], format!("no release is newer than this dev build ({current})"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_release_already_installed_asks_for_a_restart_and_is_not_offered_again() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        let installed = Version::new(9, 9, 9);
        std::fs::create_dir_all(layout.version_dir(&installed)).unwrap();
        std::fs::write(layout.binary(&installed), "x").unwrap();
        layout.swap_to(&installed).unwrap();
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let seen = screen_of(&server, &layout, "check", None).await;
        assert_eq!(
            seen[1..],
            [
                "offer None",
                "spidair 9.9.9 is installed; /restart runs it in this session"
            ]
        );
    }

    /// `run_inner` on a blocking thread: it builds its own runtime.
    async fn run_on_thread(args: UpdateArgs, config: UpdateConfig, layout: Layout) -> Result<ExitCode, UpdateError> {
        tokio::task::spawn_blocking(move || run_inner(&args, config, &layout))
            .await
            .expect("the update task")
    }

    /// The source a child of [`printed_by_check`] checks; unset in the parent.
    const CHECK_SOURCE_VAR: &str = "SPIDAIR_TEST_CHECK_SOURCE";

    /// What `--check` (with `--to`) prints against `server`. A test cannot read its own `println!`, so the test `test`
    /// runs again in a child process, where [`ran_as_check_child`] runs the command, and its output is read here.
    async fn printed_by_check(test: &str, server: &wiremock::MockServer) -> String {
        let module = module_path!().split_once("::").map_or("", |(_, module)| module);
        let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
        child
            .arg(format!("{module}::{test}"))
            .args(["--exact", "--nocapture", "--test-threads=1"])
            .env(CHECK_SOURCE_VAR, server.uri());
        let out = tokio::task::spawn_blocking(move || child.output())
            .await
            .expect("the wait")
            .expect("the child runs");
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).expect("text")
    }

    /// In the child of [`printed_by_check`], runs the check of `to` and returns true.
    async fn ran_as_check_child(to: Option<Version>) -> bool {
        let Ok(uri) = std::env::var(CHECK_SOURCE_VAR) else {
            return false;
        };
        let home = tempfile::tempdir().unwrap();
        let config = UpdateConfig::new(uri, "y0c0ms/spidair", None);
        let out = run_on_thread(update_args(true, to), config, Layout::for_home(home.path())).await;
        assert!(matches!(out, Ok(code) if code == ExitCode::SUCCESS), "{out:?}");
        true
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_names_the_newer_release_and_writes_nothing() {
        if ran_as_check_child(None).await {
            return;
        }
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let home = tempfile::tempdir().unwrap();
        let out = run_on_thread(update_args(true, None), source(&server), Layout::for_home(home.path())).await;
        assert!(matches!(out, Ok(code) if code == ExitCode::SUCCESS), "{out:?}");
        assert!(!home.path().join(".local").exists(), "a check installs nothing");
        let printed = printed_by_check("a_check_names_the_newer_release_and_writes_nothing", &server).await;
        assert!(printed.contains("latest:  9.9.9"), "{printed}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_check_of_the_running_version_or_an_older_release_is_up_to_date() {
        if ran_as_check_child(None).await {
            return;
        }
        let server = wiremock::MockServer::start().await;
        releases_at(
            &server,
            json!([{"tag_name": "v0.0.1", "draft": false, "prerelease": false}]),
        )
        .await;
        let home = tempfile::tempdir().unwrap();
        let out = run_on_thread(update_args(true, None), source(&server), Layout::for_home(home.path())).await;
        assert!(matches!(out, Ok(code) if code == ExitCode::SUCCESS), "{out:?}");
        let printed = printed_by_check(
            "a_check_of_the_running_version_or_an_older_release_is_up_to_date",
            &server,
        )
        .await;
        let current = spidair_update::running_version();
        assert!(
            printed.contains(&format!("spidair {current} is up to date")),
            "{printed}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_named_version_that_is_not_a_stable_release_is_refused() {
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let home = tempfile::tempdir().unwrap();
        let out = run_on_thread(
            update_args(true, Some(Version::new(0, 0, 5))),
            source(&server),
            Layout::for_home(home.path()),
        )
        .await;
        let Err(UpdateError::Refused(message)) = out else {
            panic!("a refusal: {out:?}")
        };
        assert!(message.contains("there is no stable release v0.0.5"), "{message}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_named_version_that_is_a_release_is_the_target_of_the_check() {
        if ran_as_check_child(Some(Version::new(0, 0, 5))).await {
            return;
        }
        let server = wiremock::MockServer::start().await;
        releases_at(
            &server,
            json!([{"tag_name": "v0.0.5", "body": "old", "draft": false, "prerelease": false}]),
        )
        .await;
        let home = tempfile::tempdir().unwrap();
        let out = run_on_thread(
            update_args(true, Some(Version::new(0, 0, 5))),
            source(&server),
            Layout::for_home(home.path()),
        )
        .await;
        assert!(matches!(out, Ok(code) if code == ExitCode::SUCCESS), "{out:?}");
        let printed = printed_by_check("a_named_version_that_is_a_release_is_the_target_of_the_check", &server).await;
        assert!(printed.contains("target:  0.0.5"), "{printed}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_release_listing_is_an_error_with_its_status_and_a_private_repo_hint() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let home = tempfile::tempdir().unwrap();
        let out = run_on_thread(update_args(true, None), source(&server), Layout::for_home(home.path())).await;
        assert!(matches!(out, Err(UpdateError::Http { status: 500, .. })), "{out:?}");

        let private = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(404))
            .mount(&private)
            .await;
        let out = run_on_thread(update_args(true, None), source(&private), Layout::for_home(home.path())).await;
        let Err(UpdateError::Refused(message)) = out else {
            panic!("a refusal: {out:?}")
        };
        assert!(
            message.contains("no releases API there") && message.contains("update.token"),
            "{message}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_checkout_refuses_to_install_or_roll_back_and_names_the_install_command() {
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let home = tempfile::tempdir().unwrap();
        let install = run_on_thread(update_args(false, None), source(&server), Layout::for_home(home.path())).await;
        let Err(UpdateError::Refused(message)) = install else {
            panic!("a refusal: {install:?}")
        };
        assert!(
            message.contains("development build") && message.contains(crate::cmd_install::COMMAND),
            "{message}"
        );

        let mut rollback = update_args(false, None);
        rollback.rollback = true;
        let out = run_on_thread(rollback, source(&server), Layout::for_home(home.path())).await;
        assert!(
            matches!(out, Err(UpdateError::Refused(ref m)) if m.contains("development build")),
            "{out:?}"
        );
    }

    /// Answers the next Confirm dialog with No, checking it names the release and its notes.
    async fn answer_the_install_question_with_no(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) {
        let request = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("asks for confirmation")
            .expect("a request");
        let UiRequest::Confirm { title, message, reply } = request else {
            panic!("expected a Confirm dialog");
        };
        assert_eq!(title, "Install spidair 9.9.9?");
        assert!(message.contains("spidair 1.0.0 -> 9.9.9"), "{message}");
        assert!(message.contains("- faster"), "{message}");
        reply.send(false).expect("the answer reaches the flow");
    }

    /// `show_available` really asks the screen: the Confirm dialog is sent with the new version and notes, and a No
    /// installs nothing. (An empty body would ask nothing and return Ok.)
    #[tokio::test(flavor = "multi_thread")]
    async fn the_tui_asks_before_installing_a_release_and_a_no_installs_nothing() {
        let server = wiremock::MockServer::start().await;
        let client = ReleaseClient::new(source(&server)).expect("client");
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let found = Check::Available {
            current: Version::new(1, 0, 0),
            version: Version::new(9, 9, 9),
            notes: "- faster".into(),
        };
        let (out, ()) = tokio::join!(
            show_available(&ui, &layout, &client, &found),
            answer_the_install_question_with_no(&mut rx)
        );
        assert!(out.is_ok(), "{out:?}");
        assert!(!home.path().join(".local").exists(), "a No installs nothing");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_tui_check_says_when_the_running_version_is_the_newest() {
        let server = wiremock::MockServer::start().await;
        releases_at(
            &server,
            json!([{"tag_name": "v0.0.1", "draft": false, "prerelease": false}]),
        )
        .await;
        let home = tempfile::tempdir().unwrap();
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let layout = Layout::for_home(home.path());
        run_tui(&ui, source(&server), &layout, "check", None).await.unwrap();
        assert_eq!(notice_of(&mut rx).await.0, "Checking for a new version…");
        assert!(matches!(rx.recv().await, Some(UiRequest::SetUpdate(None))));
        let (text, level) = notice_of(&mut rx).await;
        assert_eq!(level, Level::Info);
        assert_eq!(
            text,
            format!("spidair {} is up to date", spidair_update::running_version())
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_tui_check_reports_the_release_and_installs_nothing() {
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        let seen = screen_of(&server, &layout, "check", None).await;
        assert_eq!(
            seen,
            [
                "Checking for a new version…",
                "offer Some(\"9.9.9\")",
                "spidair 9.9.9 is released; /update installs it",
                "- faster"
            ],
            "reports, asks no dialog"
        );
        assert!(!home.path().join(".local").exists(), "check installs nothing");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_tui_check_with_no_window_left_to_ask_in_returns_quietly() {
        let server = wiremock::MockServer::start().await;
        releases_at(&server, newer_release()).await;
        let home = tempfile::tempdir().unwrap();
        let (ui, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let layout = Layout::for_home(home.path());
        run_tui(&ui, source(&server), &layout, "check", None).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_tui_refuses_a_rollback_or_an_empty_action_in_a_checkout_and_names_an_unknown_one() {
        let home = tempfile::tempdir().unwrap();
        let layout = Layout::for_home(home.path());
        let server = wiremock::MockServer::start().await;
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for action in ["rollback", ""] {
            run_tui(&ui, source(&server), &layout, action, None).await.unwrap();
            let (title, lines) = report_of(&mut rx).await;
            assert_eq!(title, "spidair was not updated");
            assert!(lines[0].contains("development build"), "{action}: {lines:?}");
            let command = format!("  {}", crate::cmd_install::COMMAND);
            assert!(lines.contains(&command), "on a line of its own: {lines:?}");
        }
        run_tui(&ui, source(&server), &layout, "bogus", None).await.unwrap();
        let (text, level) = notice_of(&mut rx).await;
        assert_eq!(level, Level::Error);
        assert!(text.contains("unknown argument \"bogus\""), "{text}");
    }
}
