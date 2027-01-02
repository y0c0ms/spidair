//! llama-swap: parsing, the local scan (fakes), probes and the connection test (wiremock on loopback), the saved
//! config (tempdir), the provider description and the setup flow (scripted UI). Nothing touches the real config
//! directories, the network beyond 127.0.0.1, or a real llama-swap.

use std::collections::{HashMap, VecDeque};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use spidair_models::llama_swap::{
    Answer, Candidate, Found, Level, LocalSource, RunningModel, SavedLlamaSwap, SetupDeps, SetupUi, State,
    SystemSource, connection_test, detect, listen_from_argv, listen_from_yaml, load_saved, models_config,
    normalize_root, parse_running, profile_root, root_from_listen, run_setup, save_saved, scan_local, state_of,
};
use spidair_models::llama_swap::{running as runtime_running, unload as runtime_unload};
use spidair_types::{Error, ModelCost};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODELS_BODY: &str = r#"{"object":"list","data":[{"id":"qwen3-8b"},{"id":"llama-3"}]}"#;
const RUNNING_BODY: &str = r#"[{"model":"qwen3-8b","state":"ready"}]"#;
const LONG: Duration = Duration::from_secs(5);

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn saved(root: &str, models: &[&str]) -> SavedLlamaSwap {
    SavedLlamaSwap {
        base_url: root.to_owned(),
        models: models.iter().map(|m| (*m).to_owned()).collect(),
    }
}

/// A loopback address with nothing listening on it.
fn closed_root() -> String {
    // Port 1 (tcpmux) is the fallback if the probe bind fails: nothing answers there on a test machine.
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map_or(1, |addr| addr.port());
    format!("http://127.0.0.1:{port}")
}

/// A mock llama-swap answering `/v1/models` with `MODELS_BODY` and `/running` with `RUNNING_BODY`.
async fn llama_swap() -> MockServer {
    let server = MockServer::start().await;
    mount_models(
        &server,
        ResponseTemplate::new(200).set_body_raw(MODELS_BODY, "application/json"),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/running"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(RUNNING_BODY, "application/json"))
        .mount(&server)
        .await;
    server
}

async fn mount_models(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(response)
        .mount(server)
        .await;
}

/// Mounts a `/v1/models` answer for one request only (the probe), so the next request gets the next mock.
async fn mount_once(server: &MockServer, response: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(response)
        .up_to_n_times(1)
        .mount(server)
        .await;
}

fn ok_models(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_owned(), "application/json")
}

// ---- parsing -------------------------------------------------------------------------------------------------

#[test]
fn normalize_root_table() {
    let cases = [
        ("127.0.0.1:8080", Some("http://127.0.0.1:8080")),
        ("  http://127.0.0.1:8080/  ", Some("http://127.0.0.1:8080")),
        ("http://127.0.0.1:8080/v1", Some("http://127.0.0.1:8080")),
        ("http://127.0.0.1:8080/v1/", Some("http://127.0.0.1:8080")),
        ("https://llm.example.org/x/v1", Some("https://llm.example.org/x")),
        ("https://llm.example.org/proxy", Some("https://llm.example.org/proxy")),
        ("http://Host.Example:80/v1", Some("http://host.example")),
        ("https://h:443", Some("https://h")),
        ("http://h:8080/v1?x=1#frag", Some("http://h:8080")),
        ("localhost:8080", Some("http://localhost:8080")),
        ("http://[::1]:8080/v1", Some("http://[::1]:8080")),
        ("", None),
        ("   ", None),
        ("http://", None),
        ("http://bad host", None),
    ];
    for (input, want) in cases {
        assert_eq!(normalize_root(input).as_deref(), want, "input {input:?}");
    }
}

#[test]
fn root_from_listen_table() {
    let cases = [
        (":8080", Some("http://127.0.0.1:8080")),
        ("0.0.0.0:8080", Some("http://127.0.0.1:8080")),
        ("\":8080\"", Some("http://127.0.0.1:8080")),
        ("'0.0.0.0:9000'", Some("http://127.0.0.1:9000")),
        ("203.0.113.5:8080", Some("http://203.0.113.5:8080")),
        ("  :11435  ", Some("http://127.0.0.1:11435")),
        ("", None),
        ("\"\"", None),
    ];
    for (input, want) in cases {
        assert_eq!(root_from_listen(input).as_deref(), want, "input {input:?}");
    }
}

#[test]
fn listen_from_argv_forms() {
    assert_eq!(listen_from_argv(&argv(&["-listen", ":8080"])), Some(":8080"));
    assert_eq!(listen_from_argv(&argv(&["--listen", ":8081"])), Some(":8081"));
    assert_eq!(listen_from_argv(&argv(&["-listen=:8082"])), Some(":8082"));
    assert_eq!(
        listen_from_argv(&argv(&["--listen=0.0.0.0:8083"])),
        Some("0.0.0.0:8083")
    );
    assert_eq!(
        listen_from_argv(&argv(&["-config", "x.yaml", "-listen", ":1"])),
        Some(":1")
    );
    assert_eq!(listen_from_argv(&argv(&["-listenx", ":1"])), None);
    assert_eq!(listen_from_argv(&argv(&["-listen"])), None, "flag without value");
    assert_eq!(listen_from_argv(&argv(&["-config", "x"])), None, "no flag");
}

#[test]
fn listen_from_yaml_comments_and_quotes() {
    let text = "# llama-swap\nmodels:\n  a: 1\nlisten: \":8080\"   # local only\nhealthCheckTimeout: 60\n";
    assert_eq!(listen_from_yaml(text), Some("\":8080\""));
    assert_eq!(listen_from_yaml("listen: 0.0.0.0:9090\n"), Some("0.0.0.0:9090"));
    assert_eq!(listen_from_yaml("listen:   ':7000'  # x\r\n"), Some("':7000'"));
    assert_eq!(listen_from_yaml("listen: # only a comment\n"), None);
    assert_eq!(
        listen_from_yaml("  listen: :8080\n"),
        None,
        "indented key is not top level"
    );
    assert_eq!(listen_from_yaml("models: {}\n"), None);
}

// ---- local scan (fakes) --------------------------------------------------------------------------------------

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

#[test]
fn scan_finds_running_process_and_home_config() {
    let home = Path::new("/home/op");
    let fake = FakeLocal {
        processes: vec![
            argv(&["/usr/local/bin/llama-swap", "-listen", ":8080"]),
            argv(&["/usr/bin/python3", "-listen", ":9999"]),
            argv(&[]),
        ],
        files: HashMap::from([(
            home.join(".config/llama-swap/config.yaml"),
            "listen: 0.0.0.0:11500\n".to_owned(),
        )]),
    };
    assert_eq!(
        scan_local(&fake, home),
        vec![
            Candidate {
                root: "http://127.0.0.1:8080".to_owned(),
                source: "running process".to_owned(),
            },
            Candidate {
                root: "http://127.0.0.1:11500".to_owned(),
                // The source is the joined path as the OS displays it (`\` after the home dir on Windows).
                source: home.join(".config/llama-swap/config.yaml").display().to_string(),
            },
        ]
    );
}

#[test]
fn scan_with_nothing_is_empty() {
    assert_eq!(
        scan_local(&FakeLocal::default(), Path::new("/nowhere")),
        Vec::<Candidate>::new()
    );
}

#[test]
fn scan_skips_process_without_listen_flag_or_a_bad_listen() {
    let fake = FakeLocal {
        processes: vec![
            argv(&["llama-swap", "-config", "c.yaml"]),
            argv(&["llama-swap", "-listen"]),
            argv(&["C:\\bin\\llama-swap.exe", "-listen", ":7777"]),
        ],
        ..FakeLocal::default()
    };
    let found = scan_local(&fake, Path::new("/nowhere"));
    assert_eq!(found.len(), 1, "only the windows-style exe with a listen");
    assert_eq!(found[0].root, "http://127.0.0.1:7777");
}

#[test]
fn system_source_reads_processes_without_empty_vectors() {
    assert!(SystemSource.process_argvs().iter().all(|a| !a.is_empty()));
    let missing = Path::new("/definitely/not/here/config.yaml");
    assert_eq!(SystemSource.read_text(missing), None);
}

#[cfg(target_os = "linux")]
#[test]
fn system_source_lists_a_live_process_with_its_arguments() {
    let marker = format!("spidair-process-marker-{}", std::process::id());
    let mut child = std::process::Command::new("sh")
        .args(["-c", "sleep 1; :", marker.as_str()])
        .spawn()
        .expect("spawn sh");
    let found = (0..50).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        SystemSource
            .process_argvs()
            .iter()
            .any(|argv| argv.iter().any(|arg| arg == &marker))
    });
    let own: Vec<String> = std::env::args().collect();
    let copies = SystemSource
        .process_argvs()
        .iter()
        .filter(|argv| argv.as_slice() == own.as_slice())
        .count();
    let _ = child.wait();
    assert!(found, "the process list must carry a live child's argument");
    assert_eq!(
        copies, 1,
        "a process is listed once, from its pid, not also from /proc/self"
    );
}

// ---- probes and connection test (wiremock on loopback) -------------------------------------------------------

#[tokio::test]
async fn detect_reads_models_and_optional_running() {
    let server = llama_swap().await;
    let found = detect(&[server.uri()], LONG).await;
    assert_eq!(
        found,
        vec![Found {
            root: server.uri(),
            models: vec!["qwen3-8b".to_owned(), "llama-3".to_owned()],
            running: vec!["qwen3-8b".to_owned()],
        }]
    );
}

#[tokio::test]
async fn detect_accepts_a_server_without_running() {
    let server = MockServer::start().await;
    mount_models(&server, ok_models(MODELS_BODY)).await;
    let found = detect(&[server.uri()], LONG).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].models.len(), 2);
    assert!(found[0].running.is_empty(), "/running is optional (404)");
}

#[tokio::test]
async fn detect_rejects_wrong_or_failing_models() {
    let not_a_list = MockServer::start().await;
    mount_models(&not_a_list, ok_models(r#"{"hello":1}"#)).await;
    let failing = MockServer::start().await;
    mount_models(&failing, ResponseTemplate::new(500)).await;
    let not_json = MockServer::start().await;
    mount_models(&not_json, ok_models("not json")).await;
    let roots = [not_a_list.uri(), failing.uri(), not_json.uri()];
    assert_eq!(detect(&roots, LONG).await, Vec::<Found>::new());
}

#[tokio::test]
async fn detect_probes_each_root_once_after_normalising() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ok_models(MODELS_BODY))
        .expect(1)
        .mount(&server)
        .await;
    let uri = server.uri();
    let roots = vec![
        uri.clone(),
        format!("{uri}/v1/"),
        format!("{uri}/v1"),
        "  ".to_owned(),
        "http://".to_owned(),
    ];
    let found = detect(&roots, LONG).await;
    assert_eq!(found.len(), 1);
}

#[tokio::test]
async fn detect_keeps_live_servers_and_skips_dead_ones() {
    let alive = llama_swap().await;
    let dead = closed_root();
    let found = detect(&[dead, alive.uri()], LONG).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].root, alive.uri());
}

#[tokio::test]
async fn detect_gives_up_after_its_timeout() {
    let slow = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ok_models(MODELS_BODY).set_delay(Duration::from_secs(3)))
        .mount(&slow)
        .await;
    let started = std::time::Instant::now();
    let found = detect(&[slow.uri()], Duration::from_millis(200)).await;
    assert_eq!(found, Vec::<Found>::new());
    assert!(started.elapsed() < Duration::from_secs(2), "bounded by the timeout");
}

#[tokio::test]
async fn connection_test_returns_the_models() {
    let server = llama_swap().await;
    assert_eq!(
        connection_test(&server.uri(), LONG).await,
        Ok(vec!["qwen3-8b".to_owned(), "llama-3".to_owned()])
    );
}

#[tokio::test]
async fn connection_test_error_texts() {
    let status = MockServer::start().await;
    mount_models(&status, ResponseTemplate::new(503)).await;
    assert_eq!(connection_test(&status.uri(), LONG).await, Err("HTTP 503".to_owned()));

    let shape = MockServer::start().await;
    mount_models(&shape, ok_models(r#"{"x":1}"#)).await;
    assert_eq!(
        connection_test(&shape.uri(), LONG).await,
        Err("not an OpenAI model list".to_owned())
    );

    let dead = closed_root();
    assert_eq!(connection_test(&dead, LONG).await, Err("fetch failed".to_owned()));

    let slow = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ok_models(MODELS_BODY).set_delay(Duration::from_secs(3)))
        .mount(&slow)
        .await;
    assert_eq!(
        connection_test(&slow.uri(), Duration::from_millis(200)).await,
        Err("The operation was aborted due to timeout".to_owned())
    );
}

// ---- saved entry and provider description --------------------------------------------------------------------

#[test]
fn load_missing_file_and_missing_namespace_are_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    assert_eq!(load_saved(&path).expect("missing file"), None);
    std::fs::write(&path, r#"{"subagents":{"depthLimit":2}}"#).expect("write");
    assert_eq!(load_saved(&path).expect("no namespace"), None);
}

#[test]
fn save_then_load_round_trip_keeps_other_namespaces_and_is_0600() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("sub").join("config.json");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path, r#"{"subagents":{"depthLimit":2},"other":[1,2]}"#).expect("write");

    let value = saved("http://127.0.0.1:8080", &["qwen3-8b", "llama-3"]);
    save_saved(&value, &path).expect("save");

    assert_eq!(load_saved(&path).expect("load"), Some(value));
    let all: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(all["subagents"]["depthLimit"], 2);
    assert_eq!(all["other"], json!([1, 2]));
    assert_eq!(all["llama-swap"]["baseUrl"], "http://127.0.0.1:8080");
    let leftovers = std::fs::read_dir(dir.path().join("sub"))
        .expect("dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(leftovers, 0, "no temp file left behind");

    save_saved(&saved("http://127.0.0.1:9", &[]), &path).expect("second save replaces the entry");
    assert_eq!(
        load_saved(&path).expect("load").map(|s| s.base_url),
        Some("http://127.0.0.1:9".to_owned())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[test]
fn save_creates_the_config_directory() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("new").join("spidair").join("config.json");
    save_saved(&saved("http://127.0.0.1:8080", &["m"]), &path).expect("save");
    assert_eq!(
        load_saved(&path).expect("load"),
        Some(saved("http://127.0.0.1:8080", &["m"]))
    );
}

#[test]
fn broken_config_is_an_error_and_is_never_overwritten() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    for broken in ["{ not json", "[1,2,3]", "\"text\""] {
        std::fs::write(&path, broken).expect("write");
        assert!(load_saved(&path).is_err(), "load of {broken:?}");
        assert!(
            save_saved(&saved("http://h", &[]), &path).is_err(),
            "save over {broken:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).expect("read"), broken, "file untouched");
    }
}

#[test]
fn saved_entry_without_base_url_is_none() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"llama-swap":{"models":["m"]}}"#).expect("write");
    assert_eq!(load_saved(&path).expect("load"), None);
}

#[test]
fn provider_description_matches_the_node_registration() {
    let cfg = models_config(&saved("http://127.0.0.1:8080", &["qwen3-8b", "llama-3"])).expect("provider");
    let provider = cfg.providers.get("llama-swap").expect("named llama-swap");
    assert_eq!(provider.base_url.as_deref(), Some("http://127.0.0.1:8080/v1"));
    assert_eq!(provider.api.as_deref(), Some("openai-completions"));
    assert_eq!(provider.api_key.as_ref().map(|k| k.0.as_str()), Some("none"));

    let models = cfg.models().expect("resolves");
    assert_eq!(models.len(), 2);
    let first = &models[0];
    assert_eq!(first.id, "qwen3-8b");
    assert_eq!(first.name, "qwen3-8b");
    assert_eq!(first.provider, "llama-swap");
    assert_eq!(first.api, "openai-completions");
    assert_eq!(first.base_url, "http://127.0.0.1:8080/v1");
    assert!(!first.reasoning && !first.supports_images());
    assert_eq!((first.context_window, first.max_tokens), (131_072, 32_768));
    assert_eq!(first.cost, ModelCost::default());
}

#[test]
fn provider_description_is_none_without_models() {
    assert!(
        models_config(&saved("http://h", &[])).is_none(),
        "empty model list is no provider"
    );
}

// ---- setup flow (scripted UI) --------------------------------------------------------------------------------

#[derive(Default)]
struct Scripted {
    selects: VecDeque<Option<usize>>,
    inputs: VecDeque<Option<String>>,
    select_titles: Vec<String>,
    select_options: Vec<Vec<String>>,
    notes: Vec<(String, Level)>,
}

impl Scripted {
    fn with(selects: &[Option<usize>], inputs: &[Option<&str>]) -> Self {
        Self {
            selects: selects.iter().copied().collect(),
            inputs: inputs.iter().map(|s| s.map(str::to_owned)).collect(),
            ..Self::default()
        }
    }
}

impl SetupUi for Scripted {
    fn select<'a>(&'a mut self, title: &'a str, options: &'a [String]) -> Answer<'a, usize> {
        self.select_titles.push(title.to_owned());
        self.select_options.push(options.to_vec());
        Box::pin(std::future::ready(self.selects.pop_front().flatten()))
    }

    fn input<'a>(&'a mut self, _title: &'a str, _placeholder: &'a str) -> Answer<'a, String> {
        Box::pin(std::future::ready(self.inputs.pop_front().flatten()))
    }

    fn notify(&mut self, message: &str, level: Level) {
        self.notes.push((message.to_owned(), level));
    }
}

/// What a setup run produced: the outcome, the saves and the registrations.
struct Run {
    outcome: spidair_types::Result<Option<SavedLlamaSwap>>,
    saves: Vec<SavedLlamaSwap>,
    registers: Vec<SavedLlamaSwap>,
}

async fn setup(ui: &mut Scripted, candidates: &[String], save_fails: bool) -> Run {
    let mut saves = Vec::new();
    let mut registers = Vec::new();
    let mut save = |v: &SavedLlamaSwap| {
        if save_fails {
            return Err(Error::Config("disk full".into()));
        }
        saves.push(v.clone());
        Ok(())
    };
    let mut register = |v: &SavedLlamaSwap| registers.push(v.clone());
    let outcome = run_setup(
        ui,
        SetupDeps {
            candidates,
            probes: &[],
            save: &mut save,
            register: &mut register,
        },
    )
    .await;
    Run {
        outcome,
        saves,
        registers,
    }
}

#[tokio::test]
async fn setup_happy_path_saves_and_registers_the_found_server() {
    let server = llama_swap().await;
    let mut ui = Scripted::with(&[Some(0)], &[]);
    let run = setup(&mut ui, &[server.uri()], false).await;
    let expected = saved(&server.uri(), &["qwen3-8b", "llama-3"]);
    assert_eq!(run.outcome.expect("ok"), Some(expected.clone()));
    assert_eq!(run.saves, vec![expected.clone()]);
    assert_eq!(run.registers, vec![expected]);
    assert_eq!(
        ui.select_options[0],
        [
            format!("Use {}", server.uri()),
            "Type another URL".to_owned(),
            "Cancel".to_owned()
        ]
    );
    assert!(
        ui.select_titles[0].contains("qwen3-8b, llama-3"),
        "details list the models"
    );
    assert!(
        ui.notes
            .iter()
            .any(|(m, l)| *l == Level::Info && m.contains("connected, 2 models"))
    );
}

#[tokio::test]
async fn setup_cancel_at_the_found_list_saves_nothing() {
    let server = llama_swap().await;
    let mut ui = Scripted::with(&[Some(1)], &[]);
    let run = setup(&mut ui, &[server.uri()], false).await;
    assert_eq!(run.outcome.expect("ok"), None);
    assert!(run.saves.is_empty() && run.registers.is_empty());
}

#[tokio::test]
async fn setup_types_another_url_when_the_found_one_is_not_it() {
    let found = llama_swap().await;
    let other = MockServer::start().await;
    mount_models(&other, ok_models(r#"{"data":[{"id":"big"}]}"#)).await;
    let typed = other.uri().trim_start_matches("http://").to_owned();
    let mut ui = Scripted::with(&[Some(1)], &[Some(typed.as_str())]);
    let run = setup(&mut ui, &[found.uri()], false).await;
    let expected = saved(&other.uri(), &["big"]);
    assert_eq!(run.outcome.expect("ok"), Some(expected.clone()));
    assert_eq!(run.saves, vec![expected]);
}

#[tokio::test]
async fn setup_nothing_found_asks_for_a_url() {
    let server = llama_swap().await;
    let typed = server.uri().trim_start_matches("http://").to_owned();
    let mut ui = Scripted::with(&[], &[Some(typed.as_str())]);
    let run = setup(&mut ui, &[], false).await;
    assert_eq!(run.outcome.expect("ok").map(|s| s.base_url), Some(server.uri()));
    assert!(ui.select_titles.is_empty(), "no found list, no select");
}

#[tokio::test]
async fn setup_empty_or_invalid_url_ends_the_flow() {
    let mut empty = Scripted::with(&[], &[None]);
    assert_eq!(setup(&mut empty, &[], false).await.outcome.expect("ok"), None);

    let mut invalid = Scripted::with(&[], &[Some("http://")]);
    assert_eq!(setup(&mut invalid, &[], false).await.outcome.expect("ok"), None);
    assert!(
        invalid
            .notes
            .iter()
            .any(|(m, l)| *l == Level::Error && m.starts_with("Not a valid URL"))
    );
}

#[tokio::test]
async fn setup_retries_then_succeeds_on_a_second_url() {
    // The found server lists its models for the probe, then fails the connection test.
    let flaky = MockServer::start().await;
    mount_once(&flaky, ok_models(MODELS_BODY)).await;
    mount_models(&flaky, ResponseTemplate::new(500)).await;
    let second = MockServer::start().await;
    mount_models(&second, ok_models(r#"{"data":[{"id":"second"}]}"#)).await;
    let typed = second.uri().trim_start_matches("http://").to_owned();
    let mut ui = Scripted::with(&[Some(0), Some(0)], &[Some(typed.as_str())]);
    let run = setup(&mut ui, &[flaky.uri()], false).await;
    assert_eq!(run.outcome.expect("ok").map(|s| s.base_url), Some(second.uri()));
    assert_eq!(run.saves.len(), 1);
    let failure = format!("Connection test failed for {}: HTTP 500", flaky.uri());
    assert!(ui.notes.iter().any(|(m, l)| *l == Level::Error && *m == failure));
}

#[tokio::test]
async fn setup_cancel_after_a_failed_test() {
    let flaky = MockServer::start().await;
    mount_once(&flaky, ok_models(MODELS_BODY)).await;
    mount_models(&flaky, ResponseTemplate::new(500)).await;
    let mut ui = Scripted::with(&[Some(0), Some(1)], &[]);
    let run = setup(&mut ui, &[flaky.uri()], false).await;
    assert_eq!(run.outcome.expect("ok"), None);
    assert!(run.saves.is_empty() && run.registers.is_empty());
    assert_eq!(ui.select_options[1], ["Type another URL", "Cancel"]);
}

#[tokio::test]
async fn setup_gives_up_after_three_failed_attempts() {
    let flaky = MockServer::start().await;
    mount_once(&flaky, ok_models(MODELS_BODY)).await;
    mount_models(&flaky, ResponseTemplate::new(500)).await;
    let second = MockServer::start().await;
    mount_models(&second, ResponseTemplate::new(500)).await;
    let third = MockServer::start().await;
    mount_models(&third, ResponseTemplate::new(500)).await;
    let second_typed = second.uri().trim_start_matches("http://").to_owned();
    let third_typed = third.uri().trim_start_matches("http://").to_owned();
    let mut ui = Scripted::with(
        &[Some(0), Some(0), Some(0)],
        &[Some(second_typed.as_str()), Some(third_typed.as_str())],
    );
    let run = setup(&mut ui, &[flaky.uri()], false).await;
    assert_eq!(run.outcome.expect("ok"), None);
    assert_eq!(run.saves, Vec::<SavedLlamaSwap>::new());
    let failures = ui.notes.iter().filter(|(_, l)| *l == Level::Error).count();
    assert_eq!(failures, 3, "three attempts, three failures reported");
    let retries = ui
        .select_titles
        .iter()
        .filter(|t| t.starts_with("The connection test failed"))
        .count();
    assert_eq!(retries, 2, "no prompt after the last attempt");
}

#[tokio::test]
async fn setup_save_error_is_returned_and_nothing_registered() {
    let server = llama_swap().await;
    let mut ui = Scripted::with(&[Some(0)], &[]);
    let run = setup(&mut ui, &[server.uri()], true).await;
    assert!(run.outcome.is_err());
    assert!(run.registers.is_empty(), "no provider for a config that was not saved");
}

#[tokio::test]
async fn setup_probes_the_fixed_ports_too() {
    // The fixed probes are plain roots: a server given as a fixed probe is found without a candidate.
    let server = llama_swap().await;
    let mut ui = Scripted::with(&[Some(0)], &[]);
    let mut save = |_: &SavedLlamaSwap| Ok(());
    let mut register = |_: &SavedLlamaSwap| {};
    let probe = [server.uri()];
    let probes: Vec<&str> = probe.iter().map(String::as_str).collect();
    let outcome = run_setup(
        &mut ui,
        SetupDeps {
            candidates: &[],
            probes: &probes,
            save: &mut save,
            register: &mut register,
        },
    )
    .await;
    assert_eq!(outcome.expect("ok").map(|s| s.base_url), Some(server.uri()));
}

#[tokio::test]
async fn detect_reaches_an_ipv6_loopback_server() {
    // The old std client broke on bracketed IPv6 authorities; reqwest must reach `[::1]:port` (skipped without IPv6).
    let Ok(listener) = TcpListener::bind("[::1]:0") else {
        return;
    };
    let port = listener.local_addr().map_or(0, |a| a.port());
    let server = MockServer::builder().listener(listener).start().await;
    mount_models(&server, ok_models(MODELS_BODY)).await;
    let root = format!("http://[::1]:{port}");
    let found = detect(std::slice::from_ref(&root), LONG).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].root, root);
}

// ---- runtime: GET /running and GET /unload (Node `node-guard/llamaswap.ts`) -----------------------------------

#[test]
fn parse_running_keeps_model_state_ttl_and_cmd() {
    let body = json!({"running": [
        {"model": "qwen3-8b", "state": "ready", "ttl": 300, "cmd": "llama-server -m qwen.gguf"},
        {"model": "inkling-2-mini", "state": "starting"},
    ]});
    let list = parse_running(&body).expect("a good payload");
    assert_eq!(
        list,
        vec![
            RunningModel {
                model: "qwen3-8b".into(),
                state: "ready".into(),
                ttl: Some(300),
                cmd: Some("llama-server -m qwen.gguf".into()),
            },
            RunningModel {
                model: "inkling-2-mini".into(),
                state: "starting".into(),
                ttl: None,
                cmd: None,
            },
        ]
    );
    assert_eq!(list[0].kind(), State::Ready);
    assert_eq!(list[1].kind(), State::Starting);
    assert_eq!(list[1].kind().note(), Some("starting"));
    assert_eq!(State::Ready.note(), None);
    assert_eq!(State::Other.note(), None);
    assert_eq!(State::parse("stopping").note(), Some("stopping"));
}

#[test]
fn parse_running_rejects_a_missing_or_malformed_list() {
    for body in [
        json!({}),
        json!({"running": null}),
        json!({"running": {"model": "qwen3-8b"}}),
        json!([]),
    ] {
        assert_eq!(
            parse_running(&body),
            Err("llama-swap: /running has no running array".to_owned()),
            "{body}"
        );
    }
    for entry in [
        json!({"state": "ready"}),
        json!({"model": "qwen3-8b"}),
        json!({"model": 7, "state": "ready"}),
        json!({"model": "qwen3-8b", "state": true}),
        json!("qwen3-8b"),
    ] {
        assert_eq!(
            parse_running(&json!({"running": [entry]})),
            Err("llama-swap: /running entry without model or state".to_owned()),
            "{entry}"
        );
    }
}

#[test]
fn state_of_reads_the_list_and_counts_a_leaving_model() {
    let list = vec![
        RunningModel {
            model: "a".into(),
            state: "ready".into(),
            ttl: None,
            cmd: None,
        },
        RunningModel {
            model: "b".into(),
            state: "stopping".into(),
            ttl: None,
            cmd: None,
        },
    ];
    assert_eq!(state_of(&list, "a"), Some(State::Ready));
    assert_eq!(state_of(&list, "b"), Some(State::Stopping));
    assert_eq!(state_of(&list, "c"), None);
}

#[tokio::test]
async fn running_reads_the_server_state_and_fails_on_a_bad_payload() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/running"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "running": [{"model": "qwen3-8b", "state": "starting", "ttl": 60}]
        })))
        .mount(&server)
        .await;
    let list = runtime_running(&server.uri(), LONG).await.expect("the list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].kind(), State::Starting);

    let broken = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/running"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("{\"models\":[]}", "application/json"))
        .mount(&broken)
        .await;
    assert_eq!(
        runtime_running(&broken.uri(), LONG).await,
        Err("llama-swap: /running has no running array".to_owned()),
        "a malformed payload is a protocol error, not an empty list"
    );
}

#[tokio::test]
async fn running_reports_a_non_2xx_status_and_a_dead_server() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/running"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    assert_eq!(
        runtime_running(&server.uri(), LONG).await,
        Err("llama-swap /running: HTTP 503".to_owned())
    );
    let dead = format!("{}/", closed_root());
    assert!(runtime_running(&dead, LONG).await.is_err(), "nothing listens there");
}

#[tokio::test]
async fn unload_calls_the_endpoint_and_reports_a_failure() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/unload"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("OK", "text/plain"))
        .mount(&server)
        .await;
    assert_eq!(runtime_unload(&server.uri(), LONG).await, Ok(()));

    let failing = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/unload"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&failing)
        .await;
    assert_eq!(
        runtime_unload(&failing.uri(), LONG).await,
        Err("llama-swap /unload: HTTP 500".to_owned())
    );
}

#[test]
fn profile_root_reads_the_catalogs_llama_swap_provider() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("model-profiles.json");
    std::fs::write(
        &path,
        r#"{"providers":{"llama-swap":{"baseUrl":"http://198.51.100.3:11435/v1","api":"openai-completions"}}}"#,
    )
    .unwrap();
    assert_eq!(profile_root(&path).as_deref(), Some("http://198.51.100.3:11435"));
    std::fs::write(&path, r#"{"providers":{"other":{"baseUrl":"http://h:1/v1"}}}"#).unwrap();
    assert_eq!(profile_root(&path), None, "no llama-swap provider");
    assert_eq!(profile_root(&dir.path().join("missing.json")), None);
}
