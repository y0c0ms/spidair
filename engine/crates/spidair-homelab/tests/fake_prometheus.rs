//! The snapshot and the feed against a fake Prometheus. The fake answers each query string with the live answer captured in
//! `tests/fixtures` (see `queries.rs`), so these tests replay the cluster as it was on 2026-12-07.

#![expect(clippy::expect_used, reason = "a test fails loudly on a setup error")]

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use spidair_homelab::queries;
use spidair_homelab::{Feed, HomelabSettings, NodeState, PromClient, PromError, Snapshot, Status, fetch, fetch_at};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// The live answers, by query string.
fn live_answers() -> HashMap<&'static str, String> {
    HashMap::from([
        (queries::NODE_READY, include_str!("fixtures/node_ready.json").to_owned()),
        (
            queries::NODE_ADDRESSES,
            include_str!("fixtures/node_addresses.json").to_owned(),
        ),
        (
            queries::POD_NOT_READY,
            include_str!("fixtures/pod_not_ready.json").to_owned(),
        ),
        (
            queries::POD_PENDING,
            include_str!("fixtures/pod_pending.json").to_owned(),
        ),
        (queries::POD_FAILED, include_str!("fixtures/pod_failed.json").to_owned()),
        (
            queries::CONTAINER_WAITING,
            include_str!("fixtures/container_waiting.json").to_owned(),
        ),
        (
            queries::POD_RESTARTS_1H,
            include_str!("fixtures/pod_restarts_1h.json").to_owned(),
        ),
        (
            queries::NODE_PRESSURE,
            include_str!("fixtures/node_pressure.json").to_owned(),
        ),
        (queries::POD_OWNER, include_str!("fixtures/pod_owner.json").to_owned()),
        (queries::JOB_OWNER, include_str!("fixtures/job_owner.json").to_owned()),
        (
            queries::POD_CREATED,
            include_str!("fixtures/pod_created.json").to_owned(),
        ),
        (
            queries::NODE_CPU_PCT,
            include_str!("fixtures/node_cpu_pct.json").to_owned(),
        ),
        (
            queries::NODE_MEMORY_PCT,
            include_str!("fixtures/node_memory_pct.json").to_owned(),
        ),
        (
            queries::NODE_DISK_PCT,
            include_str!("fixtures/node_disk_pct.json").to_owned(),
        ),
        (
            queries::PVC_USED_PCT,
            include_str!("fixtures/pvc_used_pct.json").to_owned(),
        ),
        (queries::GPU_UP, include_str!("fixtures/gpu_up.json").to_owned()),
        (
            queries::GPU_UTILIZATION,
            include_str!("fixtures/gpu_utilization.json").to_owned(),
        ),
        (
            queries::GPU_TEMPERATURE,
            include_str!("fixtures/gpu_temperature.json").to_owned(),
        ),
        (queries::GPU_POWER, include_str!("fixtures/gpu_power.json").to_owned()),
    ])
}

const ALERTS: &str = include_str!("fixtures/alerts.json");

/// Answers `/api/v1/query` from a map by the `query` parameter; any other query is a Prometheus error.
#[derive(Clone)]
struct Canned {
    answers: HashMap<&'static str, String>,
    delay: Duration,
}

impl Respond for Canned {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let query = request
            .url
            .query_pairs()
            .find(|(key, _)| key == "query")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let template = match self.answers.get(query.as_str()) {
            Some(body) => ResponseTemplate::new(200).set_body_raw(body.clone(), "application/json"),
            None => ResponseTemplate::new(400).set_body_raw(
                r#"{"status":"error","errorType":"bad_data","error":"parse error: unknown query"}"#,
                "application/json",
            ),
        };
        template.set_delay(self.delay)
    }
}

async fn fake_prometheus(answers: HashMap<&'static str, String>, delay: Duration) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/query"))
        .respond_with(Canned { answers, delay })
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/alerts"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(ALERTS, "application/json"))
        .mount(&server)
        .await;
    server
}

/// The clock the fixtures were captured at (2026-12-06, 23:00 UTC): a pod created days before is older than a day.
const FIXTURE_NOW: u64 = 1_796_598_000;

fn fixture_time(unix_seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(unix_seconds)
}

async fn fetch_from(server: &MockServer) -> Result<Snapshot, PromError> {
    fetch_with(server, &HomelabSettings::default().gpu_boxes, FIXTURE_NOW).await
}

async fn fetch_with(
    server: &MockServer,
    gpu_boxes: &BTreeMap<String, String>,
    unix_seconds: u64,
) -> Result<Snapshot, PromError> {
    let client = PromClient::new(&server.uri()).expect("client");
    fetch_at(&client, gpu_boxes, fixture_time(unix_seconds)).await
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.05
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_answers_make_the_snapshot_the_tab_will_show() {
    let server = fake_prometheus(live_answers(), Duration::ZERO).await;
    let snapshot = fetch_from(&server).await.expect("the fake answers every query");

    let names: Vec<(&str, NodeState)> = snapshot.nodes.iter().map(|n| (n.name.as_str(), n.state)).collect();
    assert_eq!(
        names,
        [
            ("node00fedora", NodeState::Off),
            ("node00laptop", NodeState::Ready),
            ("node00main", NodeState::Ready),
            ("node00tls", NodeState::Ready),
            ("node00win", NodeState::Ready),
        ],
        "five nodes by name; fedora is off (Ready unknown), not an error"
    );

    let tls = snapshot.nodes.iter().find(|n| n.name == "node00tls").expect("tls");
    let usage = tls.usage.expect("tls has a node-exporter");
    assert!(usage.cpu_pct.is_some_and(|v| close(v, 46.41)));
    assert!(usage.mem_pct.is_some_and(|v| close(v, 48.94)));
    assert!(usage.disk_pct.is_some_and(|v| close(v, 73.42)));
    assert_eq!(tls.address, "192.0.2.178");

    let main = snapshot.nodes.iter().find(|n| n.name == "node00main").expect("main");
    // node00main's root is btrfs: the disk query counts it, so all three values are there.
    let usage = main.usage.expect("main has a node-exporter");
    assert!(usage.cpu_pct.is_some_and(|v| close(v, 90.41)));
    assert!(usage.mem_pct.is_some_and(|v| close(v, 36.22)));
    assert!(usage.disk_pct.is_some_and(|v| close(v, 83.99)), "a btrfs root counts");
    assert_eq!(main.pressure, ["DiskPressure"]);
    let fedora = snapshot
        .nodes
        .iter()
        .find(|n| n.name == "node00fedora")
        .expect("fedora");
    assert_eq!(fedora.usage, None, "an off node shows no usage");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pods_on_an_off_node_are_hidden_and_old_failures_are_not_shown() {
    let server = fake_prometheus(live_answers(), Duration::ZERO).await;
    let snapshot = fetch_from(&server).await.expect("snapshot");

    // 12 series: 2 on node00fedora (off), 7 failed CronJob pods that are all older than a day, 3 pending.
    assert_eq!(snapshot.unhealthy_pods.len(), 3, "the three pending pods");
    assert!(snapshot.unhealthy_pods.iter().all(|p| p.node != "node00fedora"));
    assert!(snapshot.unhealthy_pods.iter().all(|p| p.reason == "Pending"));
    let unscheduled = snapshot
        .unhealthy_pods
        .iter()
        .find(|p| p.name == "acmeshop-db-0")
        .expect("acmeshop-db-0 is pending");
    assert_eq!(unscheduled.node, "", "an unscheduled pod has no node");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_cronjob_pod_shows_only_its_newest_and_only_within_a_day() {
    // An hour-and-a-half after the newest explo-discover pod (created 1_796_108_453): both are fresh, the older one of
    // the CronJob is not listed, the lb-feedback-sync pods (days old) are gone.
    let server = fake_prometheus(live_answers(), Duration::ZERO).await;
    let snapshot = fetch_with(&server, &HomelabSettings::default().gpu_boxes, 1_796_120_000)
        .await
        .expect("snapshot");

    let failed: Vec<&str> = snapshot
        .unhealthy_pods
        .iter()
        .filter(|p| p.reason == "Failed")
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(failed, ["explo-discover-29935140-fb2j2"]);
    let pod = &snapshot
        .unhealthy_pods
        .iter()
        .find(|p| p.reason == "Failed")
        .expect("one failed pod");
    assert_eq!(
        pod.owner.as_deref(),
        Some("explo-discover"),
        "the owner is the CronJob, not the Job"
    );
    assert!(pod.created.is_some());
    assert_eq!(
        snapshot.unhealthy_pods.len(),
        4,
        "the failed one and the three pending ones"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_waiting_reason_and_restarts_are_read_onto_the_pod_they_belong_to() {
    let mut answers = live_answers();
    answers.insert(
        queries::CONTAINER_WAITING,
        r#"{"status":"success","data":{"resultType":"vector","result":[{"metric":{"namespace":"omniroute","pod":"omniroute-6bd5fc5c79-zhnwp","container":"omniroute","reason":"ImagePullBackOff"},"value":[1,"1"]}]}}"#.to_owned(),
    );
    answers.insert(
        queries::POD_RESTARTS_1H,
        r#"{"status":"success","data":{"resultType":"vector","result":[{"metric":{"namespace":"omniroute","pod":"omniroute-6bd5fc5c79-zhnwp"},"value":[1,"3"]}]}}"#.to_owned(),
    );
    let server = fake_prometheus(answers, Duration::ZERO).await;
    let snapshot = fetch_from(&server).await.expect("snapshot");

    let pod = snapshot
        .unhealthy_pods
        .iter()
        .find(|p| p.name == "omniroute-6bd5fc5c79-zhnwp")
        .expect("the pod is listed");
    assert_eq!(
        pod.reason, "ImagePullBackOff",
        "the container's reason is more specific than Pending"
    );
    assert_eq!(pod.restarts_1h, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn firing_alerts_are_grouped_by_name_most_severe_first_without_watchdog() {
    let server = fake_prometheus(live_answers(), Duration::ZERO).await;
    let snapshot = fetch_from(&server).await.expect("snapshot");

    let total: usize = snapshot.alerts.iter().map(|g| g.count).sum();
    assert_eq!(
        total, 27,
        "28 firing alerts, minus the Watchdog heartbeat; pending ones are not firing"
    );
    assert!(snapshot.alerts.iter().all(|g| g.name != "Watchdog"));
    let job_failed = snapshot
        .alerts
        .iter()
        .find(|g| g.name == "KubeJobFailed")
        .expect("KubeJobFailed");
    assert_eq!(job_failed.count, 9);
    assert!(job_failed.since.is_some(), "the earliest activeAt is kept");
    let severities: Vec<&str> = snapshot.alerts.iter().map(|g| g.severity.as_str()).collect();
    assert_eq!(severities.first(), Some(&"warning"));
    assert_eq!(severities.last(), Some(&"info"), "info comes after the warnings");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pvcs_are_the_bound_ones_fullest_first_and_gpus_read_their_values() {
    let server = fake_prometheus(live_answers(), Duration::ZERO).await;
    let snapshot = fetch_from(&server).await.expect("snapshot");

    assert_eq!(
        snapshot.pvcs.len(),
        15,
        "the bound PVCs; the stale `default` duplicates are joined out"
    );
    assert!(snapshot.pvcs.windows(2).all(|w| w[0].used_pct >= w[1].used_pct));
    assert!(snapshot.pvcs.iter().all(|p| p.namespace != "default"));

    let [gpu] = snapshot.gpus.as_slice() else {
        panic!("one GPU exporter, got {:?}", snapshot.gpus)
    };
    assert_eq!(gpu.instance, "198.51.100.6:9879");
    assert_eq!(
        gpu.name, "198.51.100.6:9879",
        "the default map names the 9400 port, not the live 9879 one"
    );
    assert!(gpu.up);
    assert_eq!(gpu.utilization_pct, Some(0.0));
    assert!(close(gpu.power_w.unwrap_or(-1.0), 2.27));
    assert_eq!(gpu.temperature_c, Some(33.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_configured_gpu_box_names_the_exporter() {
    let server = fake_prometheus(live_answers(), Duration::ZERO).await;
    let boxes = BTreeMap::from([("198.51.100.6:9879".to_owned(), "node00laptop".to_owned())]);
    let snapshot = fetch_with(&server, &boxes, FIXTURE_NOW).await.expect("snapshot");
    assert_eq!(snapshot.gpus.first().map(|g| g.name.as_str()), Some("node00laptop"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_connection_is_unreachable_not_a_panic() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("a free port")
        .local_addr()
        .expect("addr")
        .port();
    let client = PromClient::new(&format!("http://127.0.0.1:{port}")).expect("client");
    let error = fetch(&client, &BTreeMap::new())
        .await
        .expect_err("nothing listens there");
    assert!(matches!(error, PromError::Unreachable(_)), "got {error:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_prometheus_is_given_up_after_three_seconds() {
    let server = fake_prometheus(live_answers(), Duration::from_secs(10)).await;
    let started = Instant::now();
    let error = fetch_from(&server).await.expect_err("every answer is late");
    let took = started.elapsed();
    assert!(matches!(error, PromError::Unreachable(_)), "got {error:?}");
    assert!(
        took >= Duration::from_millis(2900) && took < Duration::from_secs(6),
        "took {took:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_the_server_refuses_is_rejected_with_its_message() {
    let server = fake_prometheus(HashMap::new(), Duration::ZERO).await;
    let error = fetch_from(&server).await.expect_err("no query is known to this server");
    match error {
        PromError::Rejected(message) => assert!(message.contains("unknown query"), "{message}"),
        other @ (PromError::Unreachable(_) | PromError::NotConfigured) => panic!("expected Rejected, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_feed_publishes_a_snapshot_and_refreshes_when_asked() {
    let server = fake_prometheus(live_answers(), Duration::ZERO).await;
    let settings = HomelabSettings::from_json(&serde_json::json!({"enabled": true, "url": server.uri()}));
    let feed = Feed::spawn(&settings).expect("the worker starts");

    let first = wait_for_status(&feed).await;
    assert!(matches!(first, Status::Ready(_)), "first refresh answers: {first:?}");

    // The interval is 30 s, so a second status inside the wait can only come from refresh_now.
    feed.refresh_now();
    let second = wait_for_status(&feed).await;
    assert!(matches!(second, Status::Ready(_)), "refresh_now answers: {second:?}");
}

async fn wait_for_status(feed: &Feed) -> Status {
    for _ in 0..200 {
        if let Some(status) = feed.latest() {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no status within 5 s");
}
