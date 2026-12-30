//! `/login llama-swap`: the setup the Node build runs in `extensions/model-panels/llama-swap.ts`, behind the TUI's
//! dialogs. Detection first (the saved URL, the catalog's `llama-swap` provider and a read-only look at this machine,
//! plus the usual local ports), then the user's choice, one connection test with up to three attempts, then the URL
//! and the model names go to the spidair config (never to the repo, never a key store: llama-swap is local).
//!
//! The provider is registered from that config file when the engine starts (see `setup::register_llama_swap`), like
//! the endpoints `/import-providers` adds; the dialogs return before the engine can take a new provider list.

use std::path::{Path, PathBuf};

use spidair::config::Env;
use spidair_models::llama_swap::{
    Answer, DEFAULT_PROBES, Level, LocalSource, SavedLlamaSwap, SetupDeps, SetupUi, SystemSource, load_saved,
    profile_root, run_setup, save_saved, scan_local,
};
use spidair_tui::app::UiRequest;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::notify;

/// The provider name `/login` takes for the row (`config/login-providers.json`).
pub(crate) const PROVIDER: &str = "llama-swap";

/// The TUI dialogs of [`SetupUi`]: each request goes to the UI and the answer comes back on its channel.
struct Dialogs {
    ui: UnboundedSender<UiRequest>,
}

impl Dialogs {
    /// One `Select` over `options`; `None` when the user cancelled or the UI is gone.
    async fn ask_select(&self, title: &str, options: &[String]) -> Option<usize> {
        let (reply, chosen) = oneshot::channel();
        let request = UiRequest::Select {
            title: title.to_owned(),
            items: options.to_vec(),
            reply,
        };
        self.ui.send(request).ok()?;
        chosen.await.ok().flatten()
    }

    /// One `Input`; `None` when the user cancelled or the UI is gone.
    async fn ask_input(&self, title: &str, placeholder: &str) -> Option<String> {
        let (reply, typed) = oneshot::channel();
        let request = UiRequest::Input {
            title: title.to_owned(),
            placeholder: Some(placeholder.to_owned()),
            masked: false,
            reply,
        };
        self.ui.send(request).ok()?;
        typed.await.ok().flatten()
    }
}

impl SetupUi for Dialogs {
    fn select<'a>(&'a mut self, title: &'a str, options: &'a [String]) -> Answer<'a, usize> {
        Box::pin(self.ask_select(title, options))
    }

    fn input<'a>(&'a mut self, title: &'a str, placeholder: &'a str) -> Answer<'a, String> {
        Box::pin(self.ask_input(title, placeholder))
    }

    fn notify(&mut self, message: &str, level: Level) {
        let level = match level {
            Level::Info => spidair_tui::widgets::Level::Info,
            Level::Error => spidair_tui::widgets::Level::Error,
        };
        notify(&self.ui, message.to_owned(), level);
    }
}

/// The roots probed first: the saved one, the catalog's `llama-swap` provider, and what the local scan finds. Read
/// only: nothing is probed from these until the user picks the row.
pub(crate) fn candidates(
    config_file: &Path,
    catalog: Option<&Path>,
    home: &Path,
    source: &dyn LocalSource,
) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    if let Ok(Some(saved)) = load_saved(config_file) {
        roots.push(saved.base_url);
    }
    roots.extend(catalog.and_then(profile_root));
    roots.extend(scan_local(source, home).into_iter().map(|c| c.root));
    let mut seen: Vec<String> = Vec::new();
    roots.retain(|root| {
        let new = !seen.contains(root);
        if new {
            seen.push(root.clone());
        }
        new
    });
    roots
}

/// The roots and fixed ports of a setup on this machine.
fn probing(config_file: &Path, env: &Env) -> (Vec<String>, Vec<&'static str>) {
    let catalog = env.get("SPIDAIR_MODEL_PROFILES").map(PathBuf::from);
    let home = PathBuf::from(env.get("HOME").or_else(|| env.get("USERPROFILE")).unwrap_or_default());
    let roots = candidates(config_file, catalog.as_deref(), &home, &SystemSource);
    (roots, DEFAULT_PROBES.to_vec())
}

/// Runs the setup and saves the entry to `config_file`. Notices say what happened; a cancelled flow saves nothing.
/// `Some` is the saved entry, so the caller can tell the session about it.
pub(crate) async fn run(
    ui: &UnboundedSender<UiRequest>,
    config_file: &Path,
    candidates: &[String],
    probes: &[&str],
) -> Option<SavedLlamaSwap> {
    let mut dialogs = Dialogs { ui: ui.clone() };
    let mut save = |value: &SavedLlamaSwap| save_saved(value, config_file);
    let mut register = |_: &SavedLlamaSwap| {};
    let outcome = run_setup(
        &mut dialogs,
        SetupDeps {
            candidates,
            probes,
            save: &mut save,
            register: &mut register,
        },
    )
    .await;
    match outcome {
        Ok(saved) => saved,
        Err(e) => {
            notify(
                ui,
                format!("llama-swap setup could not save the spidair config: {e}"),
                spidair_tui::widgets::Level::Error,
            );
            None
        }
    }
}

/// `/login llama-swap` on this machine: the roots of the saved config, the catalog and the local scan, plus the usual
/// local ports. Runs in a task of its own; the dialogs come from the TUI. Returns at once: the local scan is a
/// blocking read (on Windows a PowerShell listing can take up to 10 s) and runs on a blocking thread.
pub(crate) fn start(ui: &UnboundedSender<UiRequest>, env: &Env, on_saved: super::OnStored) {
    let config_file = crate::skills::config_path(env);
    let (env, path) = (env.clone(), config_file.clone());
    start_scanned(ui, config_file, move || probing(&path, &env), on_saved);
}

/// [`start`] with the blocking scan given: it runs off the async workers, so the caller is not held up by it.
fn start_scanned(
    ui: &UnboundedSender<UiRequest>,
    config_file: PathBuf,
    scan: impl FnOnce() -> (Vec<String>, Vec<&'static str>) + Send + 'static,
    on_saved: super::OnStored,
) {
    let ui = ui.clone();
    tokio::spawn(async move {
        let Ok((roots, probes)) = tokio::task::spawn_blocking(scan).await else {
            return;
        };
        let Some(_) = run(&ui, &config_file, &roots, &probes).await else {
            return;
        };
        notify(
            &ui,
            format!(
                "{PROVIDER}: restart spidair to use it. The provider and its models are read from the spidair config \
                 at start, as the endpoints /import-providers adds are."
            ),
            spidair_tui::widgets::Level::Info,
        );
        // The `/login` marker reads the saved URL, so the next open of the panel shows llama-swap as set up.
        on_saved(PROVIDER);
    });
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    /// A [`LocalSource`] of test processes and files.
    #[derive(Default)]
    struct FakeLocal {
        processes: Vec<Vec<String>>,
        files: HashMap<PathBuf, String>,
    }

    impl LocalSource for FakeLocal {
        fn process_argvs(&self) -> Vec<Vec<String>> {
            self.processes.clone()
        }

        fn read_text(&self, path: &Path) -> Option<String> {
            self.files.get(path).cloned()
        }
    }

    /// The scan is really run (an empty `start_scanned` would leave the channel silent).
    #[tokio::test]
    async fn start_scanned_runs_its_scan() {
        let (done, mut scan_done) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (ui, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        start_scanned(
            &ui,
            dir.path().join("config.json"),
            move || {
                let _ = done.send(());
                (Vec::new(), Vec::new())
            },
            std::sync::Arc::new(|_: &str| {}),
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), scan_done.recv())
            .await
            .expect("the scan runs")
            .expect("the sender");
    }

    /// `start` builds the scan from the environment and runs the setup (it asks the UI; an empty `start` would not).
    /// Unix only: the real machine scan of `start` lists processes, which is slow and platform-specific on Windows.
    #[cfg(unix)]
    #[tokio::test]
    async fn start_runs_the_setup_and_asks_the_ui() {
        let (ui, mut ui_rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_str().expect("utf8 home");
        let env = Env::fixed([("HOME", home)]);
        start(&ui, &env, std::sync::Arc::new(|_: &str| {}));
        tokio::time::timeout(std::time::Duration::from_secs(10), ui_rx.recv())
            .await
            .expect("the setup asks the UI")
            .expect("a request");
    }

    /// The local scan runs on a blocking thread: `start_scanned` comes back before a slow scan has finished.
    #[tokio::test]
    async fn start_returns_before_the_local_scan_has_finished() {
        let (done, mut scan_done) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (ui, _ui_rx) = tokio::sync::mpsc::unbounded_channel();
        let dir = tempfile::tempdir().unwrap();
        start_scanned(
            &ui,
            dir.path().join("config.json"),
            move || {
                // A slow scan: the PowerShell listing on Windows can take seconds.
                std::thread::sleep(std::time::Duration::from_secs(3));
                let _ = done.send(());
                (Vec::new(), Vec::new())
            },
            std::sync::Arc::new(|_: &str| {}),
        );
        assert!(
            scan_done.try_recv().is_err(),
            "start_scanned waited for the scan to finish"
        );
    }

    #[test]
    fn candidates_are_the_saved_root_the_catalog_and_the_local_scan_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(
            &config,
            r#"{"llama-swap":{"baseUrl":"http://127.0.0.1:8080","models":["qwen3-8b"]}}"#,
        )
        .unwrap();
        let catalog = dir.path().join("model-profiles.json");
        std::fs::write(
            &catalog,
            r#"{"providers":{"llama-swap":{"baseUrl":"http://198.51.100.3:11435/v1"}}}"#,
        )
        .unwrap();
        let yaml = dir.path().join(".config/llama-swap/config.yaml");
        std::fs::create_dir_all(yaml.parent().unwrap()).unwrap();
        std::fs::write(&yaml, "listen: :9000\n").unwrap();
        let fake = FakeLocal {
            processes: vec![vec!["llama-swap".into(), "-listen".into(), "0.0.0.0:8080".into()]],
            files: HashMap::from([(yaml, "listen: :9000\n".to_owned())]),
        };

        let roots = candidates(&config, Some(&catalog), dir.path(), &fake);

        assert_eq!(
            roots,
            [
                "http://127.0.0.1:8080",
                "http://198.51.100.3:11435",
                "http://127.0.0.1:9000"
            ],
            "the saved root, the catalog's, then what the machine shows; each once"
        );
    }

    /// The next request of the UI, within a minute.
    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) -> UiRequest {
        tokio::time::timeout(std::time::Duration::from_mins(1), rx.recv())
            .await
            .expect("a request in time")
            .expect("an open channel")
    }

    /// Runs the setup flow in a task of its own, over `ui`; no fixed probe ports, so the machine's own servers do not
    /// count.
    fn start_setup(
        ui: &UnboundedSender<UiRequest>,
        config: &Path,
        roots: &[String],
    ) -> tokio::task::JoinHandle<Option<SavedLlamaSwap>> {
        let (ui, config, roots) = (ui.clone(), config.to_path_buf(), roots.to_vec());
        tokio::spawn(async move { run(&ui, &config, &roots, &[]).await })
    }

    /// A mock llama-swap listing `models` on `/v1/models`.
    async fn llama_swap(models: &[&str]) -> wiremock::MockServer {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let data: Vec<serde_json::Value> = models.iter().map(|id| serde_json::json!({ "id": id })).collect();
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": data })))
            .mount(&server)
            .await;
        server
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_found_server_is_offered_then_saved_to_the_spidair_config() {
        let server = llama_swap(&["qwen3-8b", "inkling-2-mini"]).await;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let roots = vec![server.uri()];
        let setup = start_setup(&ui, &config, &roots);

        let UiRequest::Select { title, items, reply } = next(&mut rx).await else {
            panic!("the found list")
        };
        assert!(
            title.starts_with("Found llama-swap on this machine:") && title.contains("qwen3-8b, inkling-2-mini"),
            "{title}"
        );
        assert_eq!(items[0], format!("Use {}", server.uri()));
        assert_eq!(items[1], "Type another URL");
        assert_eq!(items[2], "Cancel");
        reply.send(Some(0)).unwrap();

        let UiRequest::Notify { text, level } = next(&mut rx).await else {
            panic!("the setup's notice")
        };
        assert_eq!(level, spidair_tui::widgets::Level::Info);
        assert_eq!(
            text,
            format!(
                "llama-swap at {}: connected, 2 models. Saved to the spidair config.",
                server.uri()
            )
        );
        let saved = setup.await.unwrap().expect("the saved entry");
        assert_eq!(saved.base_url, server.uri());
        assert!(
            rx.try_recv().is_err(),
            "the restart notice is the caller's, not the flow's"
        );

        let saved = load_saved(&config).unwrap().expect("the entry");
        assert_eq!(saved.base_url, server.uri());
        assert_eq!(saved.models, ["qwen3-8b", "inkling-2-mini"]);
        let text = std::fs::read_to_string(&config).unwrap();
        assert!(!text.contains("apiKey") && !text.contains("sk-"), "never a key: {text}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_at_the_found_list_saves_nothing() {
        let server = llama_swap(&["qwen3-8b"]).await;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        let (ui, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let roots = vec![server.uri()];
        let setup = start_setup(&ui, &config, &roots);
        let UiRequest::Select { reply, .. } = next(&mut rx).await else {
            panic!("the found list")
        };
        reply.send(Some(2)).unwrap();
        setup.await.unwrap();
        assert!(!config.exists(), "nothing is written when the user cancels");
        assert!(rx.try_recv().is_err(), "no notice");
    }

    #[test]
    fn candidates_without_a_saved_entry_or_catalog_are_the_local_scan() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeLocal::default();
        let roots = candidates(&dir.path().join("missing.json"), None, dir.path(), &fake);
        assert_eq!(roots, Vec::<String>::new());
    }
}
