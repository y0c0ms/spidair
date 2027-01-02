//! spidair: the lean Rust engine of the spidair coding harness (library part of the binary crate).
//!
//! The whole CLI lives here: [`run_cli_with`] is the entry point of the `spidair` binary and of the binary that
//! `spidair ext build` generates (`spidair-userexts`), which links the user extensions in through its arguments.
#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]
#![cfg_attr(
    all(test, not(unix)),
    allow(
        dead_code,
        reason = "many tests are unix-only (fake shell tools, file modes, /proc), so their helpers are unused off unix"
    )
)]

// The modules name the library by its package name (`spidair::config`), as they did when they were the binary's.
extern crate self as spidair;

pub use spidair_config as config;
pub mod ext_host;
mod google_adc;
pub mod guard;
pub mod inbox;
pub mod input;
mod local_state;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub mod malloc_tuning;
pub mod mcp_tools;
mod packs;
pub mod panel_host;
pub mod rewind;
pub mod todo;
pub mod tools;
pub mod voice_answer;
pub mod welcome_recent;

mod app;
mod approval_forward;
mod approve;
mod args;
mod behind_main;
mod browser_desk;
mod browser_host;
mod browser_lookup;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod browser_setup;
mod browser_tool;
mod bug_report;
mod build_identity;
mod cache_notice;
mod changelog;
mod cmd_auto_compact;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod cmd_choices;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod cmd_install;
mod cmd_io;
mod cmd_login;
#[expect(
    clippy::print_stderr,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod cmd_providers;
mod cmd_rewind;
mod cmd_session;
mod cmd_todo;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod cmd_update;
mod cmd_usage;
mod compact_headless;
mod compact_host;
mod document_tool;
mod edit_baseline;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod ext_build;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod ext_cli;
mod ext_effects;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod ext_install;
#[expect(
    clippy::print_stderr,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod ext_port;
mod ext_screen;
mod ext_settings;
mod external_host;
mod external_trust;
mod footer_data;
mod google_oauth;
mod guard_settings;
mod interactive;
mod jobs_shell;
#[cfg(windows)]
mod launcher;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod mcp_auth;
mod mcp_host;
mod mcp_login;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod mcp_refresh;
mod navigation_tool;
pub mod oauth;
mod oauth_page;
mod older_history;
mod paste_file_host;
mod profile;
mod prompt;
mod rail_prefs;
mod render;
mod restart;
mod resume_hint;
mod resume_host;
mod resume_loads;
mod resume_preview;
mod resume_rows;
mod resumed_effort;
#[expect(
    clippy::print_stderr,
    reason = "rpc mode: stdout is the protocol and stderr carries its notices; no TUI runs in this mode"
)]
mod rpc_host;
#[expect(
    clippy::print_stderr,
    reason = "rpc mode: stdout is the protocol and stderr carries its notices; no TUI runs in this mode"
)]
mod rpc_mode;
#[expect(
    clippy::print_stderr,
    clippy::print_stdout,
    reason = "the `spidair <command>` CLI: it prints its output and its errors, and no TUI runs in this command"
)]
mod send;
mod session_folder;
mod session_lookup;
mod session_page;
mod settings_rows;
mod settings_voice;
mod setup;
mod signals;
mod skills;
mod skills_host;
mod subagents;
mod swarm_tool;
mod usage_host;
mod usage_tool;
mod wiring;

use std::ffi::OsString;
use std::io::{IsTerminal as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use spidair_ext::registry::Extension;
use spidair_extmgr::{ExtConfig, ExtState, Loaded, Manifest, Origin, Scanned, builtin_manifests, check_api, resolve};
use spidair_tui::app::Opening;

use crate::args::Args;

/// The compiled-in user extensions handed to `run_cli_with`: the extensions and their `extension.toml` texts.
struct Compiled {
    extra: Vec<Box<dyn Extension>>,
    manifests: Vec<&'static str>,
}

async fn run(args: Args, extra: Vec<Box<dyn Extension>>, side_views: SideViewsFn) -> spidair_types::Result<u8> {
    // Before anything is read: whatever holds this start, there is a picture that says so (see `interactive::opening`).
    let opening = (interactive::wanted(&args) && !args.restart_preflight && args.mode != Some(args::Mode::Rpc))
        .then(interactive::opening::start)
        .flatten();
    let code = run_mode(args, extra, side_views, opening).await;
    // The external provider programs stop with the engine, whatever the mode and the outcome.
    spidair_provider::external::shutdown_all().await;
    code
}

async fn run_mode(
    mut args: Args,
    extra: Vec<Box<dyn Extension>>,
    side_views: SideViewsFn,
    opening: Option<Arc<Opening>>,
) -> spidair_types::Result<u8> {
    // The log sink is set before any extension runs, in every mode: a command an extension runs at session start
    // (herdr's first pane report) logs its failure to spidair.log like the later ones. A missing agent dir is reported
    // by the config load below.
    if let Ok(dir) = config::AgentDir::locate() {
        ext_host::set_spidair_log(dir.path().join("spidair.log"));
        if interactive::wanted(&args) {
            // While a picture has the terminal, a panic is reported here only.
            spidair_tui::app::set_panic_log(dir.path().join("spidair.log"));
        }
        // The folders no start can do without. One on a network drive that is not connected holds the start here, by its name.
        session_folder::wait_for("the settings folder", dir.path());
    }
    if let Some(home) = spidair_types::home::home_dir() {
        session_folder::wait_for("the home folder", &home);
    }
    if let Ok(cwd) = std::env::current_dir() {
        session_folder::wait_for("the folder", &cwd);
    }
    ext_host::log_refusals();
    // A session recorded in another folder is started in that folder, before anything reads the folder. Before the
    // preflight too, so the preflight answers for the start the engine makes.
    session_folder::enter(&mut args)?;
    // The write-ahead check a restart candidate runs: argument parsing happened above; the real startup path (config,
    // models, the session open) runs here, then the version line and exit 0. Never the TUI.
    if args.restart_preflight {
        restart::preflight_startup(&args).await?;
        return Ok(0);
    }
    // The first line of every start: which build this is (`spidair.log` says it, as `--version` does).
    ext_host::log_line(&format!("start {}", build_identity::version_string()));
    if let Some(text) = args.folder_notice.as_ref().filter(|_| !interactive::wanted(&args)) {
        writeln!(std::io::stderr(), "spidair: {text}").ok();
    }
    if args.mode == Some(args::Mode::Rpc) {
        return rpc_mode::run(&args, extra).await;
    }
    if interactive::wanted(&args) {
        return interactive::run(&args, extra, side_views, opening).await;
    }
    let app = app::App::start(&args, extra).await?;
    spidair_types::startup_steps::started();
    Ok(if args.print_mode() {
        app.print(&args).await
    } else {
        app.lines(&args).await
    })
}

/// What `--version` prints: the engine's version and the commit it was built from (`SPIDAIR_BUILD_COMMIT`, which the
/// release workflow sets; a local build says `dev`).
pub(crate) fn version_string() -> String {
    build_identity::version_string()
}

/// The engine's runtime: a worker for each CPU, and at least two. With one CPU (a container, a small machine) a single
/// worker was all there was, so whatever held it held everything: an extension's slow handler stopped the 2 s wait that
/// is there to go on without it, and a restart left the screen still for half a second.
fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    // Who sets tokio's own variable has decided.
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
        builder.worker_threads(std::thread::available_parallelism().map_or(2, |cpus| cpus.get().max(2)));
    }
    builder.enable_all().build()
}

/// Runs the whole CLI with the process arguments. `extra` are compiled-in user extensions and `user_manifests` their
/// `extension.toml` texts (the generated binary passes both; `spidair` passes none). The manifests feed `ext list`
/// and `ext doctor` (source user). Passing nothing keeps the behaviour of `spidair` without user extensions.
///
/// In print, line and rpc mode the extensions run after the default-on ones, in the order given, unless
/// `nativeExtensions.disabled` names them (see [`ext_host::ExtHost`]).
pub fn run_cli_with(extra: Vec<Box<dyn Extension>>, user_manifests: Vec<&'static str>) -> ExitCode {
    run_cli_with_views(extra, user_manifests, pack_side_views)
}

/// Where a binary's side-panel tabs come from: a function, called once on the UI thread at start. The `spidair` binary
/// passes none. A binary that adds tabs (an optional extension) passes its own.
pub type SideViewsFn = fn() -> Vec<Box<dyn spidair_tui::panel::side::SideView>>;

/// [`run_cli_with`] with `side_views` adding tabs to the interactive UI.
pub fn run_cli_with_views(
    extra: Vec<Box<dyn Extension>>,
    user_manifests: Vec<&'static str>,
    side_views: SideViewsFn,
) -> ExitCode {
    spidair_types::startup_mark("start");
    run_with_views(std::env::args_os(), extra, user_manifests, side_views)
}

fn no_side_views() -> Vec<Box<dyn spidair_tui::panel::side::SideView>> {
    Vec::new()
}

/// The side tabs of the enabled packs (`spidair ext install <pack>`): the PDF tab when the `pdf` pack is on.
fn pack_side_views() -> Vec<Box<dyn spidair_tui::panel::side::SideView>> {
    let mut views = Vec::new();
    if packs::enabled(ext_pdf::PACK) {
        views.extend(ext_pdf::side_views());
    }
    views
}

/// Drops the compiled-in user extensions the registry marks `Incompatible` (its API requirement does not admit
/// `spidair_ext::API_VERSION`), so no mode dispatches them, and prints one stderr line for each. The extensions are
/// matched to their manifests by id: a manifest's `id` against the extension's `name()`. An extension with no
/// manifest is kept, as before. Other refusals `resolve` gives (a duplicate of a built-in id) are dropped the same way.
#[expect(
    clippy::print_stderr,
    reason = "startup, before any mode runs: the incompatible extensions are named once on the terminal"
)]
fn skip_incompatible(extra: Vec<Box<dyn Extension>>, manifests: &[&'static str]) -> Vec<Box<dyn Extension>> {
    let host = ext_cli::host_version();
    let user: Vec<Scanned> = manifests
        .iter()
        .enumerate()
        .map(|(n, text)| {
            let file = format!("compiled-in:{n}/extension.toml");
            let loaded = Manifest::parse(text, &file).map(|manifest| Loaded { manifest, schema: None });
            let dir = loaded
                .as_ref()
                .map_or_else(|_| format!("compiled-in-{n}"), |l| l.manifest.id.clone());
            Scanned { dir, file, loaded }
        })
        .collect();
    ext_host::set_user_manifests(user.clone());
    let entries = resolve(&builtin_manifests(), &user, &ExtConfig::default(), &host, &[]);
    let mut dropped: Vec<String> = Vec::new();
    for entry in entries {
        if entry.origin != Origin::User || entry.state != ExtState::Incompatible {
            continue;
        }
        let api = user
            .iter()
            .find_map(|s| s.loaded.as_ref().ok().filter(|l| l.manifest.id == entry.id));
        match api.map(|l| check_api(&l.manifest, &host).map_err(|_| l.manifest.api.to_string())) {
            Some(Err(req)) => eprintln!(
                "[ext] {} needs spidair API {req}, this spidair provides {host}: skipped",
                entry.id
            ),
            _ => eprintln!("[ext] {}: {}", entry.id, entry.message.unwrap_or_default()),
        }
        dropped.push(entry.id);
    }
    extra
        .into_iter()
        .filter(|e| !dropped.iter().any(|d| d == e.name()))
        .collect()
}

/// [`run_cli_with`] with `args` in place of the process arguments (the first item is the program name, as in
/// `std::env::args_os`). Public for the engine's tests, which cannot pass arguments through `run_cli_with`.
#[doc(hidden)]
pub fn run_with_args<I, T>(args: I, extra: Vec<Box<dyn Extension>>, user_manifests: Vec<&'static str>) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_with_views(args, extra, user_manifests, no_side_views)
}

/// [`run_with_args`] with `side_views` adding tabs, as [`run_cli_with_views`] does. Public for the engine's tests.
#[doc(hidden)]
pub fn run_with_args_and_views<I, T>(args: I, side_views: SideViewsFn) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_with_views(args, Vec::new(), Vec::new(), side_views)
}

/// One line of the start's watchdog: to the terminal while neither the loading screen nor the app has it, and to spidair.log. The
/// terminal is first: the log can be on the drive that does not answer.
#[expect(
    clippy::print_stderr,
    reason = "a start that hangs before anything has the terminal: the line is what the user sees of it"
)]
fn report_slow(line: &str) {
    if std::io::stderr().is_terminal() && !spidair_tui::app::terminal_taken() {
        eprintln!("spidair: {line}");
    }
    ext_host::log_line(line);
}

/// Ends every browser this process started: those of the web search and the one of the browser view, with its daemon.
pub(crate) fn stop_browsers() {
    spidair_search::stop_browsers();
    browser_host::stop_started();
}

/// The body of [`run_with_args`], with the side views of [`SideViewsFn`].
fn run_with_views<I, T>(
    args: I,
    extra: Vec<Box<dyn Extension>>,
    user_manifests: Vec<&'static str>,
    side_views: SideViewsFn,
) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    run_engine(args, extra, user_manifests, side_views)
}

fn run_engine<I, T>(
    args: I,
    extra: Vec<Box<dyn Extension>>,
    user_manifests: Vec<&'static str>,
    side_views: SideViewsFn,
) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    // Its drop runs last: when this thread panics, the terminal is given back although another thread draws on it.
    let _screen = spidair_tui::app::GiveBackOnPanic;
    // Before anything is started, also by the launcher and the subcommands.
    spidair_proctree::keep_std_handles();
    let compiled = Compiled {
        extra,
        manifests: user_manifests,
    };
    // The binary this process was started from, before a rebuild can replace it (a restart resumes it by path).
    restart::remember_exe();
    let process_args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    // The restart variables and the launcher's variable are taken before anything else runs, so no child of this engine
    // inherits them (see `restart::take_start_env`).
    restart::take_start_env();
    let launcher_handover = spidair_proctree::take_env(spidair_tui::app::LAUNCHER_HANDOVER_ENV).map(PathBuf::from);
    let mut args = Args::parse_from(process_args.iter().cloned());
    args.launcher_handover = launcher_handover;
    if let Some(args::Command::Ext { cmd }) = &args.command {
        return ext_cli::run(cmd, &compiled.manifests);
    }
    if let Some(args::Command::Providers { cmd }) = &args.command {
        return cmd_providers::run(cmd);
    }
    if let Some(args::Command::Mcp { cmd }) = &args.command {
        return mcp_auth::run(cmd);
    }
    if let Some(args::Command::Browser {
        cmd: args::BrowserCommand::Setup { dir, repo },
    }) = &args.command
    {
        return browser_setup::run(&browser_setup::Options {
            dir: dir.clone(),
            repo: repo.clone(),
        });
    }
    if let Some(args::Command::Update(update)) = &args.command {
        return cmd_update::run(update);
    }
    if let Some(args::Command::Install) = &args.command {
        return cmd_install::run();
    }
    if let Some(args::Command::Choices(choices)) = &args.command {
        return cmd_choices::run(choices);
    }
    if let Some(args::Command::Send(message)) = &args.command {
        return send::run(message);
    }
    if let Err(e) = args.check() {
        e.exit();
    }
    // Windows: an interactive engine runs under a launcher that owns the console (see `launcher`); the launcher starts this
    // binary again with the hand-over file, and that engine goes on below.
    #[cfg(windows)]
    if launcher::wanted(&args) {
        launcher::run(&process_args);
    }
    spidair_types::startup_steps::watch_slow(report_slow);
    // The profile is resolved once here (--profile, SPIDAIR_PROFILE, else interactive) and read by every mode through the config.
    profile::settle(&mut args, &config::Env::process());
    let extra = skip_incompatible(compiled.extra, &compiled.manifests);
    if args.print_mode() {
        spidair_tools::process::end_everything_at_exit();
    }
    let code = match runtime() {
        Ok(rt) => {
            let code = rt.block_on(run(args, extra, side_views));
            // The cancelled bash jobs still have their process groups to end.
            spidair_tools::process::finish_group_kills();
            // stdin is read on a blocking thread that may never return: do not wait for it
            rt.shutdown_background();
            // Whatever the mode and the outcome: their processes do not outlive the engine.
            stop_browsers();
            code
        }
        Err(e) => Err(e.into()),
    };
    match code {
        Ok(code) => leave(code),
        Err(e) => {
            // Not `eprintln!`: it panics when the terminal is gone.
            writeln!(std::io::stderr(), "spidair: {e}").ok();
            leave(1)
        }
    }
}

/// Ends the process at once. A return from `main` would first run the exit handlers of the C libraries while this engine's
/// threads still work: one that opened a TLS connection then found the crypto library's locks gone, and the engine ended with
/// SIGABRT instead of its code (core dump, 2026-12-24). A coverage build writes its counts in such a handler, so it keeps them.
fn leave(code: u8) -> ExitCode {
    std::io::stdout().flush().ok();
    #[cfg(unix)]
    if std::env::var_os("LLVM_PROFILE_FILE").is_none() {
        signal_hook::low_level::exit(i32::from(code));
    }
    ExitCode::from(code)
}

#[cfg(all(test, target_os = "linux"))]
mod runtime_tests {
    /// Set for the process the test below starts, which is the one that counts.
    const COUNT: &str = "SPIDAIR_TEST_COUNT_WORKERS";

    #[test]
    fn count_the_workers_when_asked() {
        if std::env::var_os(COUNT).is_some() {
            let workers = super::runtime().unwrap().metrics().num_workers();
            assert!(workers >= 2, "{workers} worker");
        }
    }

    #[test]
    fn with_one_cpu_the_runtime_still_has_two_workers() {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let allowed = status
            .lines()
            .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
            .unwrap();
        let first = allowed.trim().split([',', '-']).next().unwrap();
        let out = std::process::Command::new("taskset")
            .args(["--cpu-list", first])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "runtime_tests::count_the_workers_when_asked"])
            .env(COUNT, "1")
            .env_remove("TOKIO_WORKER_THREADS")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
    }
}
