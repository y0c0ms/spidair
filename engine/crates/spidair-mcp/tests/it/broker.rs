//! The MCP broker, against the fake stdio server. Children (broker clients) share the parent's bundles, so one server
//! process serves them all; start counts come from a wrapper script that appends a line each time it runs.
//! The endpoint is a unix socket or a Windows named pipe (see `endpoint_in`); the same tests run on both.

use spidair_mcp::Allow;

/// The fake server: nextest's runtime path first (an archived run happens on another machine, where the build's path
/// does not exist), else the build's.
fn fake() -> String {
    std::env::var("NEXTEST_BIN_EXE_spidair-mcp-fake-server")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair-mcp-fake-server").to_owned())
}

#[test]
fn allow_parse_keywords_and_names() {
    let items = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    assert_eq!(Allow::parse(&items(&["all"])).expect("all"), Allow::All);
    assert_eq!(Allow::parse(&items(&["none"])).expect("none"), Allow::None);
    assert_eq!(Allow::parse(&[]).expect("empty is none"), Allow::None);
    assert!(Allow::All.allows("anything"));
    assert!(!Allow::None.allows("fake"));

    let names = Allow::parse(&items(&["fake", "fs"])).expect("names");
    assert!(names.allows("fake") && names.allows("fs"));
    assert!(!names.allows("other"));
    assert!(matches!(Allow::parse(&items(&["fake"])), Ok(Allow::Servers(_))));
}

#[test]
fn allow_parse_rejects_mixing_and_bad_names() {
    let items = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    assert!(Allow::parse(&items(&["all", "fake"])).is_err(), "all with a name");
    assert!(Allow::parse(&items(&["none", "fake"])).is_err(), "none with a name");
    assert!(Allow::parse(&items(&["all", "all"])).is_err(), "all twice");
    assert!(
        Allow::parse(&items(&["../escape"])).is_err(),
        "a path is not a server name"
    );
    assert!(Allow::parse(&items(&[""])).is_err(), "empty name");
}

mod socket {
    #[cfg(unix)]
    use std::fs::symlink_metadata;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use spidair_mcp::Allow;
    use spidair_mcp::broker::{BrokerHandle, bind, endpoint_in};
    use spidair_mcp::broker_client::broker_tools;
    use spidair_mcp::bundle::{McpBundle, bundles};
    use spidair_mcp::config::McpConfig;
    use spidair_types::{ContentBlock, Error, Tool, ToolContext, ToolOutcome, ToolOutput};
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};

    use super::fake;

    /// Over the 16 MiB line limit.
    const OVERSIZE: usize = 17 * 1024 * 1024;

    #[expect(clippy::expect_used, reason = "test helper: a bad fixture should fail the test")]
    fn config(servers: &Value) -> McpConfig {
        McpConfig::parse(&json!({ "mcpServers": servers }).to_string()).expect("config parses")
    }

    /// Where the wrapper script of `name` lives: a shell script on unix, a batch file on Windows.
    fn wrapper_path(dir: &Path, name: &str) -> PathBuf {
        dir.join(if cfg!(unix) {
            format!("{name}.sh")
        } else {
            format!("{name}.cmd")
        })
    }

    /// A wrapper script that records each start in `marker`, then runs the fake server.
    #[expect(clippy::expect_used, reason = "test helper: a failed fixture should fail the test")]
    fn wrapper(dir: &Path, name: &str, marker: &Path) -> PathBuf {
        let path = wrapper_path(dir, name);
        #[cfg(unix)]
        let body = format!(
            "#!/bin/sh\necho start >> '{}'\nexec '{}' \"$@\"\n",
            marker.display(),
            fake()
        );
        #[cfg(windows)]
        let body = format!(
            "@echo off\r\necho start>>\"{}\"\r\n\"{}\" %*\r\n",
            marker.display(),
            fake()
        );
        std::fs::write(&path, body).expect("write wrapper");
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    /// How many times a wrapper has started its server.
    fn starts(marker: &Path) -> usize {
        std::fs::read_to_string(marker).map_or(0, |text| text.lines().count())
    }

    /// The bundles of `cfg` with their caches under `cache`.
    fn bundles_at(cfg: &McpConfig, cache: &Path) -> Vec<McpBundle> {
        bundles(cfg, cache, &cache.with_file_name("mcp-auth"))
    }

    /// Lists every server of `cfg` (this starts each one once and writes the caches), then drops the bundles, which
    /// ends the servers. The start markers are cleared afterwards, so the test counts only its own starts.
    #[expect(clippy::expect_used, reason = "test helper: a failed listing should fail the test")]
    async fn populate(cfg: &McpConfig, cache: &Path, markers: &[&Path]) {
        for bundle in bundles_at(cfg, cache) {
            bundle.load(true).await.expect("listed");
        }
        for marker in markers {
            let _ = std::fs::remove_file(marker);
        }
    }

    fn find<'a>(tools: &'a [Arc<dyn Tool>], name: &str) -> &'a Arc<dyn Tool> {
        tools
            .iter()
            .find(|t| t.definition().name == name)
            .unwrap_or_else(|| panic!("no tool {name}"))
    }

    fn text_of(outcome: ToolOutcome) -> String {
        match outcome {
            ToolOutcome::Done(ToolOutput { content, .. }) => content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text(t) => Some(t.text.as_str()),
                    _ => None,
                })
                .collect(),
            ToolOutcome::Pending(job) => panic!("expected Done, got Pending {}", job.receipt),
        }
    }

    /// A raw line-protocol client, for requests a well-behaved child would not send.
    struct Raw {
        lines: Lines<BufReader<Box<dyn AsyncRead + Send + Unpin>>>,
        write: Box<dyn AsyncWrite + Send + Unpin>,
    }

    type Halves = (Box<dyn AsyncRead + Send + Unpin>, Box<dyn AsyncWrite + Send + Unpin>);

    /// Opens the named pipe, retrying while every instance is busy (`ERROR_PIPE_BUSY`, 231) for up to 5 s.
    #[cfg(windows)]
    async fn open_pipe(socket: &Path) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
        use tokio::net::windows::named_pipe::ClientOptions;
        let mut attempts = 0;
        loop {
            let result = ClientOptions::new().open(socket);
            let busy = matches!(&result, Err(e) if e.raw_os_error() == Some(231));
            if !busy || attempts >= 250 {
                return result;
            }
            attempts += 1;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Waits (2 s at most) until the pipe refuses connections: its last instance is gone.
    #[cfg(windows)]
    async fn wait_until_gone(socket: &Path) {
        let open = || tokio::net::windows::named_pipe::ClientOptions::new().open(socket);
        let mut tries = 0;
        while open().is_ok() && tries < 100 {
            tries += 1;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(open().is_err(), "the pipe stops accepting on drop");
    }

    /// Connects to the endpoint: a unix socket, or a named pipe.
    async fn open(socket: &Path) -> std::io::Result<Halves> {
        #[cfg(unix)]
        let stream = tokio::net::UnixStream::connect(socket).await?;
        #[cfg(windows)]
        let stream = open_pipe(socket).await?;
        let (read, write) = tokio::io::split(stream);
        Ok((Box::new(read), Box::new(write)))
    }

    #[expect(clippy::expect_used, reason = "test helper: a missing endpoint should fail the test")]
    async fn raw(socket: &Path) -> Raw {
        let (read, write) = open(socket).await.expect("connect");
        Raw {
            lines: BufReader::new(read).lines(),
            write,
        }
    }

    impl Raw {
        #[expect(clippy::expect_used, reason = "test helper: a closed socket should fail the test")]
        async fn send(&mut self, line: &str) {
            self.write.write_all(line.as_bytes()).await.expect("write");
            self.write.write_all(b"\n").await.expect("newline");
        }

        #[expect(clippy::expect_used, reason = "test helper: a missing reply should fail the test")]
        async fn recv(&mut self) -> Value {
            let line = self.lines.next_line().await.expect("read").expect("a reply line");
            serde_json::from_str(&line).expect("reply is JSON")
        }
    }

    /// Polls until no remote call is in flight (2 s at most).
    async fn wait_idle(broker: &BrokerHandle) {
        for _ in 0..100 {
            if broker.active_calls() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{} remote calls still in flight", broker.active_calls());
    }

    /// Waits until a remote call is in flight.
    async fn wait_active(broker: &BrokerHandle) {
        while broker.active_calls() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[expect(clippy::expect_used, reason = "test helper: a failed bind should fail the test")]
    async fn bind_at(socket: &Path, cfg: &McpConfig, cache: &Path, allow: Allow) -> BrokerHandle {
        bind(socket, bundles_at(cfg, cache), allow).await.expect("bound")
    }

    /// The fake server, started through a counting wrapper, with its cache and markers under `dir`.
    struct Fixture {
        dir: tempfile::TempDir,
        cache: PathBuf,
        marker: PathBuf,
        cfg: McpConfig,
    }

    #[expect(clippy::expect_used, reason = "test helper: a failed tempdir should fail the test")]
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("starts");
        let wrap = wrapper(dir.path(), "fake", &marker);
        let cfg = config(&json!({"fake": {"command": wrap.display().to_string()}}));
        let cache = dir.path().join("mcp-cache");
        Fixture {
            dir,
            cache,
            marker,
            cfg,
        }
    }

    #[tokio::test]
    async fn two_children_share_one_server_process() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let _broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;

        let first = broker_tools(&socket).await.expect("child one");
        let second = broker_tools(&socket).await.expect("child two");
        let a = find(&first, "mcp__fake__echo").execute("c1".into(), json!({"text": "one"}), ToolContext::default());
        let b = find(&second, "mcp__fake__echo").execute("c2".into(), json!({"text": "two"}), ToolContext::default());
        let (a, b) = (a.await.expect("call one"), b.await.expect("call two"));
        assert_eq!(text_of(a), "one");
        assert_eq!(text_of(b), "two");
        assert_eq!(starts(&f.marker), 1, "both children used the one server process");
    }

    #[tokio::test]
    async fn disallowed_server_is_absent_and_not_started() {
        let f = fixture();
        let other_marker = f.dir.path().join("other-starts");
        let other = wrapper(f.dir.path(), "other", &other_marker);
        let cfg = config(&json!({
            "fake": {"command": wrapper_path(f.dir.path(), "fake").display().to_string()},
            "other": {"command": other.display().to_string()},
        }));
        populate(&cfg, &f.cache, &[&f.marker, &other_marker]).await;
        let socket = endpoint_in(f.dir.path());
        let broker = bind_at(&socket, &cfg, &f.cache, Allow::Servers(["fake".to_owned()].into())).await;

        let tools = broker_tools(&socket).await.expect("child");
        let names: Vec<String> = tools.iter().map(|t| t.definition().name).collect();
        assert!(names.iter().all(|n| n.starts_with("mcp__fake__")), "{names:?}");
        assert!(names.contains(&"mcp__fake__echo".to_owned()));

        let mut c = raw(&socket).await;
        c.send(r#"{"id": 3, "op": "call", "server": "other", "tool": "echo", "args": {"text": "x"}}"#)
            .await;
        let reply = c.recv().await;
        assert_eq!(reply["id"], 3);
        assert_eq!(reply["ok"], false, "{reply}");
        assert!(!other_marker.exists(), "the disallowed server was never started");
        assert_eq!(broker.active_calls(), 0);
    }

    #[tokio::test]
    async fn a_disabled_server_is_not_listed_to_its_children() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        // The same server, disabled in mcp.json: its cache is still fresh, so only the flag keeps it out.
        let mut disabled = f.cfg.clone();
        disabled.disabled.insert("fake".to_owned());
        let socket = endpoint_in(f.dir.path());
        let _broker = bind_at(&socket, &disabled, &f.cache, Allow::All).await;

        let tools = broker_tools(&socket).await.expect("child");
        assert!(
            tools.is_empty(),
            "{:?}",
            tools.iter().map(|t| t.definition().name).collect::<Vec<_>>()
        );
        assert_eq!(starts(&f.marker), 0, "the disabled server was not started");
    }

    #[tokio::test]
    async fn cancel_from_a_child_aborts_the_remote_call() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let tools = broker_tools(&socket).await.expect("child");
        let slow = find(&tools, "mcp__fake__slow");

        let ctx = ToolContext::default();
        let cancel = ctx.cancel.clone();
        let started = Instant::now();
        let stop_soon = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        };
        let (outcome, ()) = tokio::join!(slow.execute("c1".into(), json!({"ms": 5000}), ctx), stop_soon);
        assert!(matches!(outcome, Err(Error::Aborted)), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(2), "returned promptly");
        wait_idle(&broker).await;

        let echo = find(&tools, "mcp__fake__echo");
        let after = echo
            .execute("c2".into(), json!({"text": "after"}), ToolContext::default())
            .await
            .expect("engine ok");
        assert_eq!(text_of(after), "after", "the same connection still works");
    }

    #[tokio::test]
    async fn slow_call_moves_to_the_background_and_cancel_aborts_it() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let tools = broker_tools(&socket).await.expect("child");
        let slow = find(&tools, "mcp__fake__slow");

        let done = slow
            .execute("c1".into(), json!({"ms": 3000}), ToolContext::default())
            .await
            .expect("engine ok");
        let ToolOutcome::Pending(job) = done else {
            panic!("a 3 s call must go to the background");
        };
        let output = tokio::time::timeout(Duration::from_secs(10), job.result)
            .await
            .expect("job finishes")
            .expect("job delivers");
        assert!(!output.is_error);
        assert!(
            matches!(output.content.first(), Some(ContentBlock::Text(t)) if t.text == "slept 3000"),
            "{:?}",
            output.content
        );

        let cancelled = slow
            .execute("c2".into(), json!({"ms": 5000}), ToolContext::default())
            .await
            .expect("engine ok");
        let ToolOutcome::Pending(job) = cancelled else {
            panic!("a 5 s call must go to the background");
        };
        assert_eq!(broker.active_calls(), 1);
        job.cancel.cancel();
        let output = tokio::time::timeout(Duration::from_secs(2), job.result)
            .await
            .expect("cancel answers promptly")
            .expect("job delivers");
        assert!(output.is_error);
        wait_idle(&broker).await;
    }

    #[tokio::test]
    async fn socket_hygiene() {
        #[cfg(unix)]
        use std::os::unix::net::UnixListener as StdListener;
        let f = fixture();
        let private = f.dir.path().join("private");
        let socket = endpoint_in(&private);
        let broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;

        #[cfg(unix)]
        {
            let dir_mode = symlink_metadata(socket.parent().expect("dir"))
                .expect("dir")
                .permissions()
                .mode();
            let sock_mode = symlink_metadata(&socket).expect("socket").permissions().mode();
            assert_eq!(dir_mode & 0o777, 0o700);
            assert_eq!(sock_mode & 0o777, 0o600);
        }

        // A live broker is never replaced. Unix: the socket path is claimed by a connect probe. Windows: the pipe is
        // created with first_pipe_instance, which Wine does not enforce, so that refusal is checked on real Windows
        // only (see endpoint_in); the random pipe name makes a collision unlikely there too.
        #[cfg(unix)]
        {
            let second = bind(&socket, bundles_at(&f.cfg, &f.cache), Allow::All).await;
            assert!(second.is_err(), "binding over a live socket is refused");
        }

        // Dropping the handle stops it and removes the socket file.
        assert_eq!(broker.socket_path(), socket.as_path());
        drop(broker);
        #[cfg(unix)]
        assert!(!socket.exists(), "the socket file is removed on drop");
        #[cfg(windows)]
        {
            // The pipe goes with its last instance; once the broker task has ended, nothing accepts a connection.
            wait_until_gone(&socket).await;
        }

        #[cfg(unix)]
        {
            // A stale socket file (no listener) is replaced.
            drop(StdListener::bind(&socket).expect("make a stale socket"));
            assert!(socket.exists(), "a stale file is left behind");
            let fresh = bind(&socket, bundles_at(&f.cfg, &f.cache), Allow::All).await;
            assert!(fresh.is_ok(), "a stale socket is replaced");
        }
    }

    /// Two brokers that start at once over a stale socket: exactly one gets it. Both used to see it stale, and the
    /// second removed the socket the first had just bound, which then listened where nobody could connect. Each runs
    /// on a thread and a runtime of its own, as two processes would.
    #[cfg(unix)]
    #[test]
    fn of_two_brokers_over_a_stale_socket_only_one_binds() {
        use std::os::unix::net::UnixListener as StdListener;
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
        };
        let f = fixture();
        runtime().block_on(populate(&f.cfg, &f.cache, &[&f.marker]));
        let socket = endpoint_in(f.dir.path());
        std::fs::create_dir_all(socket.parent().expect("dir")).expect("dir");
        for round in 0..2000 {
            let _ = std::fs::remove_file(&socket);
            drop(StdListener::bind(&socket).expect("a stale socket"));
            let start = std::sync::Barrier::new(2);
            let done = std::sync::Barrier::new(2);
            let one_try = || {
                let runtime = runtime();
                let bundles = bundles_at(&f.cfg, &f.cache);
                start.wait();
                let broker = runtime.block_on(bind(&socket, bundles, Allow::All));
                // Held until both have tried: a broker that ends frees the socket for the other.
                done.wait();
                u8::from(broker.is_ok())
            };
            let bound = std::thread::scope(|scope| {
                let other = scope.spawn(one_try);
                one_try() + other.join().expect("broker")
            });
            assert_eq!(bound, 1, "round {round}: two brokers bound one socket");
        }
    }

    #[tokio::test]
    async fn malformed_and_oversize_lines_are_refused_and_the_connection_survives() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let _broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;

        let mut c = raw(&socket).await;
        c.send("this is not json").await;
        assert_eq!(c.recv().await["ok"], false);

        c.send(r#"{"id": 9, "op": "list"}"#).await;
        let listed = c.recv().await;
        assert_eq!(listed["id"], 9);
        assert_eq!(listed["ok"], true);
        assert_eq!(listed["tools"].as_array().map(Vec::len), Some(5), "{listed}");

        let mut big = vec![b'x'; OVERSIZE];
        big.push(b'\n');
        c.write.write_all(&big).await.expect("oversize write");
        let refused = c.recv().await;
        assert_eq!(refused["ok"], false, "{refused}");
        assert!(refused.get("id").is_none(), "no id can be read from the refused line");

        c.send(r#"{"id": 10, "op": "list"}"#).await;
        assert_eq!(c.recv().await["id"], 10, "the next valid request still works");
    }

    #[tokio::test]
    async fn unknown_op_gets_an_error_and_cancel_of_nothing_is_silent() {
        let f = fixture();
        let socket = endpoint_in(f.dir.path());
        let _broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;

        let mut c = raw(&socket).await;
        c.send(r#"{"id": 5, "op": "frob"}"#).await;
        let reply = c.recv().await;
        assert_eq!(reply["id"], 5);
        assert_eq!(reply["ok"], false);
        assert!(
            reply["error"].as_str().is_some_and(|e| e.contains("unknown op frob")),
            "{reply}"
        );

        // A cancel gets no reply, so the next reply is the list.
        c.send(r#"{"op": "cancel", "target": 999}"#).await;
        c.send(r#"{"id": 6, "op": "list"}"#).await;
        assert_eq!(c.recv().await["id"], 6);
    }

    #[tokio::test]
    async fn a_blank_line_is_not_a_request() {
        let f = fixture();
        let socket = endpoint_in(f.dir.path());
        let _broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let mut c = raw(&socket).await;
        c.send("").await;
        c.send("  ").await;
        c.send(r#"{"id": 1, "op": "list"}"#).await;
        let first = c.recv().await;
        assert_eq!((&first["id"], &first["ok"]), (&json!(1), &json!(true)), "{first}");
    }

    /// Two calls with one id could not be told apart, by their replies or by a cancel.
    #[tokio::test]
    async fn the_id_of_a_running_call_cannot_be_used_again() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let mut c = raw(&socket).await;
        c.send(r#"{"id": 7, "op": "call", "server": "fake", "tool": "slow", "args": {"ms": 60000}}"#)
            .await;
        c.send(r#"{"id": 7, "op": "call", "server": "fake", "tool": "echo", "args": {"text": "x"}}"#)
            .await;
        let refused = c.recv().await;
        assert_eq!(refused["id"], 7);
        assert_eq!(refused["error"], "call id is already in use", "{refused}");
        assert_eq!(broker.active_calls(), 1, "the first call goes on");
        c.send(r#"{"op": "cancel", "target": 7}"#).await;
        wait_idle(&broker).await;
    }

    /// Something else listens on the path: it is neither a broker nor left behind by one, so it is not removed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_socket_of_another_kind_is_not_replaced() {
        let f = fixture();
        let socket = endpoint_in(&f.dir.path().join("private"));
        std::fs::create_dir(socket.parent().expect("dir")).expect("mkdir");
        let _other = std::os::unix::net::UnixDatagram::bind(&socket).expect("a datagram socket");
        let taken = bind(&socket, bundles_at(&f.cfg, &f.cache), Allow::All).await;
        assert!(taken.is_err());
        assert!(socket.exists(), "the other socket is still there");
    }

    #[tokio::test]
    async fn a_child_sees_the_description_and_the_arguments_of_a_tool() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let _broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let tools = broker_tools(&socket).await.expect("child");
        let echo = find(&tools, "mcp__fake__echo").definition();
        assert_eq!(echo.description, "Echo the text back");
        assert_eq!(echo.parameters["required"], json!(["text"]));
    }

    #[tokio::test]
    async fn calls_at_the_same_time_each_get_their_own_answer() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let _broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let tools = broker_tools(&socket).await.expect("child");
        let slow = find(&tools, "mcp__fake__slow").execute("c1".into(), json!({"ms": 200}), ToolContext::default());
        let echo = find(&tools, "mcp__fake__echo").execute("c2".into(), json!({"text": "hi"}), ToolContext::default());
        let (slow, echo) = tokio::join!(slow, echo);
        assert_eq!(text_of(slow.expect("slow")), "slept 200");
        assert_eq!(text_of(echo.expect("echo")), "hi");
    }

    /// A child session that ends takes its connection with it, and the broker then aborts what it still ran for it.
    #[tokio::test]
    async fn a_client_that_goes_away_ends_its_calls() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let tools = broker_tools(&socket).await.expect("child");
        // The server is up after this, so the next call starts at once.
        let echo = find(&tools, "mcp__fake__echo").execute("c1".into(), json!({"text": "up"}), ToolContext::default());
        echo.await.expect("engine ok");
        let call = find(&tools, "mcp__fake__slow").execute("c2".into(), json!({"ms": 60000}), ToolContext::default());
        tokio::select! {
            ended = call => panic!("the call ended: {ended:?}"),
            () = wait_active(&broker) => {}
        }
        drop(tools);
        wait_idle(&broker).await;
    }

    /// The broker going away while a child waits for an answer: the waiting call is told the broker closed.
    #[tokio::test]
    async fn a_broker_that_goes_away_fails_the_call_its_child_waits_for() {
        let f = fixture();
        populate(&f.cfg, &f.cache, &[&f.marker]).await;
        let socket = endpoint_in(f.dir.path());
        let broker = bind_at(&socket, &f.cfg, &f.cache, Allow::All).await;
        let tools = broker_tools(&socket).await.expect("child");
        let mut call = Box::pin(find(&tools, "mcp__fake__slow").execute(
            "c1".into(),
            json!({"ms": 60000}),
            ToolContext::default(),
        ));
        tokio::select! {
            ended = &mut call => panic!("the call ended early: {ended:?}"),
            () = wait_active(&broker) => {}
        }
        drop(broker);
        let outcome = tokio::time::timeout(Duration::from_secs(5), &mut call)
            .await
            .expect("the waiting call is answered when the broker goes")
            .expect("engine ok");
        let said = text_of(outcome);
        assert!(said.contains("connection to the MCP broker closed"), "{said}");
    }
}
