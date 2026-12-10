//! The Homelab snapshot: what the tab shows, built from one round of Prometheus queries.
//!
//! [`fetch_at`] runs the queries of [`crate::queries`] in order and stops at the first failure, so an unreachable
//! Prometheus costs one 3 s timeout, not eighteen. [`assemble`] is the pure part: it joins the answers by node IP, by
//! pod and by `Job`, drops the pods on a node that is off, keeps one failed pod per `CronJob` from the last day, and groups
//! the firing alerts by name.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::prom::{Alert, PromClient, PromError, Sample};
use crate::queries;

/// A failed pod older than this is not shown; of the failed pods of one `CronJob` only the newest is.
pub const FAILED_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// The reason a finished pod that failed is listed under (the rule of [`keep_failures`] applies to it alone).
pub const FAILED: &str = "Failed";

/// Whether a node is up. A node whose kubelet is gone (`unknown`) is [`NodeState::Off`], not an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeState {
    /// The kubelet reports Ready.
    Ready,
    /// The kubelet reports `NotReady`: a real problem.
    NotReady,
    /// The node controller lost the kubelet (the box is powered off or asleep).
    Off,
}

/// One node's usage, percent 0 to 100, from its node-exporter. A value the exporter gave no sample for is `None`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    /// Busy CPU over the last 5 minutes.
    pub cpu_pct: Option<f64>,
    /// Memory in use (total minus available).
    pub mem_pct: Option<f64>,
    /// The root filesystem in use.
    pub disk_pct: Option<f64>,
}

/// A cluster node: its state and, when it has a node-exporter that answers, its usage.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// The node name (`node00tls`).
    pub name: String,
    /// The node's `InternalIP`, empty when the answer leaves it out.
    pub address: String,
    /// Ready, not ready or off.
    pub state: NodeState,
    /// The pressure conditions that hold (`DiskPressure`, ...), by name.
    pub pressure: Vec<String>,
    /// `None` for an off node, or a node with no node-exporter answering (the tab says "no exporter"). An exporter with
    /// one of its values missing is a `Some` with that value `None`.
    pub usage: Option<Usage>,
}

/// A pod that is not healthy: not ready, pending, failed, or in a crash or pull error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodIssue {
    /// The pod's namespace.
    pub namespace: String,
    /// The pod's name.
    pub name: String,
    /// The node it runs on, empty while it is unscheduled.
    pub node: String,
    /// `NotReady`, `Pending`, [`FAILED`], or the container's waiting reason (`CrashLoopBackOff`).
    pub reason: String,
    /// The `CronJob` that owns the pod, else its `Job`; `None` for a pod of neither.
    pub owner: Option<String>,
    /// When the pod was created, if the answer says.
    pub created: Option<SystemTime>,
    /// Container restarts in the last hour.
    pub restarts_1h: u64,
}

/// The firing alerts of one name (`KubeJobFailed` x 9 is one group).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertGroup {
    /// The `alertname` label.
    pub name: String,
    /// The `severity` label (`critical`, `warning`, `info`).
    pub severity: String,
    /// When the earliest alert of the group went active, if the answer says.
    pub since: Option<SystemTime>,
    /// How many series of the name are firing.
    pub count: usize,
}

/// A bound PVC and how full it is.
#[derive(Debug, Clone, PartialEq)]
pub struct PvcUsage {
    /// The PVC's namespace.
    pub namespace: String,
    /// The PVC's name.
    pub name: String,
    /// Used percent of its capacity.
    pub used_pct: f64,
}

/// One GPU exporter: the box it is in (or its `instance` when no box is configured for it) and what it reports.
#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    /// The box name from `homelab.gpu_boxes`, else the exporter's `instance`.
    pub name: String,
    /// The exporter's `instance` label (`ip:port`).
    pub instance: String,
    /// Whether the exporter answers (`false` is off, not an error).
    pub up: bool,
    /// Utilisation percent, when the exporter reports it.
    pub utilization_pct: Option<f64>,
    /// Temperature in degrees Celsius.
    pub temperature_c: Option<f64>,
    /// Power draw in watts.
    pub power_w: Option<f64>,
}

/// One refresh of the Homelab tab's data.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// When the queries ran.
    pub taken_at: SystemTime,
    /// Every node, by name.
    pub nodes: Vec<Node>,
    /// The unhealthy pods on nodes that are not off, by namespace and name (failed ones: see [`keep_failures`]).
    pub unhealthy_pods: Vec<PodIssue>,
    /// The firing alerts (Watchdog excluded), most severe first.
    pub alerts: Vec<AlertGroup>,
    /// The bound PVCs, fullest first.
    pub pvcs: Vec<PvcUsage>,
    /// The GPU exporters, by name.
    pub gpus: Vec<Gpu>,
}

/// The raw answers of one refresh, before [`assemble`].
#[derive(Debug, Default)]
struct Raw {
    node_ready: Vec<Sample>,
    node_addresses: Vec<Sample>,
    node_pressure: Vec<Sample>,
    pods_not_ready: Vec<Sample>,
    pods_pending: Vec<Sample>,
    pods_failed: Vec<Sample>,
    container_waiting: Vec<Sample>,
    pod_restarts: Vec<Sample>,
    pod_owners: Vec<Sample>,
    job_owners: Vec<Sample>,
    pod_created: Vec<Sample>,
    cpu: Vec<Sample>,
    memory: Vec<Sample>,
    disk: Vec<Sample>,
    pvc: Vec<Sample>,
    gpu_up: Vec<Sample>,
    gpu_utilization: Vec<Sample>,
    gpu_temperature: Vec<Sample>,
    gpu_power: Vec<Sample>,
    alerts: Vec<Alert>,
}

/// Runs every query of the tab once and assembles the snapshot at the system clock.
pub async fn fetch(client: &PromClient, gpu_boxes: &BTreeMap<String, String>) -> Result<Snapshot, PromError> {
    fetch_at(client, gpu_boxes, SystemTime::now()).await
}

/// [`fetch`] with the clock given: the 24 h window of failed pods is measured from `now`.
pub async fn fetch_at(
    client: &PromClient,
    gpu_boxes: &BTreeMap<String, String>,
    now: SystemTime,
) -> Result<Snapshot, PromError> {
    let mut raw = Raw::default();
    let vectors = [
        (queries::NODE_READY, &mut raw.node_ready),
        (queries::NODE_ADDRESSES, &mut raw.node_addresses),
        (queries::NODE_PRESSURE, &mut raw.node_pressure),
        (queries::POD_NOT_READY, &mut raw.pods_not_ready),
        (queries::POD_PENDING, &mut raw.pods_pending),
        (queries::POD_FAILED, &mut raw.pods_failed),
        (queries::CONTAINER_WAITING, &mut raw.container_waiting),
        (queries::POD_RESTARTS_1H, &mut raw.pod_restarts),
        (queries::POD_OWNER, &mut raw.pod_owners),
        (queries::JOB_OWNER, &mut raw.job_owners),
        (queries::POD_CREATED, &mut raw.pod_created),
        (queries::NODE_CPU_PCT, &mut raw.cpu),
        (queries::NODE_MEMORY_PCT, &mut raw.memory),
        (queries::NODE_DISK_PCT, &mut raw.disk),
        (queries::PVC_USED_PCT, &mut raw.pvc),
        (queries::GPU_UP, &mut raw.gpu_up),
        (queries::GPU_UTILIZATION, &mut raw.gpu_utilization),
        (queries::GPU_TEMPERATURE, &mut raw.gpu_temperature),
        (queries::GPU_POWER, &mut raw.gpu_power),
    ];
    for (expr, slot) in vectors {
        *slot = client.instant(expr).await?;
    }
    raw.alerts = client.alerts().await?;
    Ok(assemble(&raw, gpu_boxes, now))
}

/// Whether a 0/1 series value is 1 (a condition holds, an exporter is up).
fn is_one(value: f64) -> bool {
    value.total_cmp(&1.0).is_eq()
}

fn assemble(raw: &Raw, gpu_boxes: &BTreeMap<String, String>, now: SystemTime) -> Snapshot {
    let nodes = nodes(raw);
    let off: Vec<String> = nodes
        .iter()
        .filter(|node| node.state == NodeState::Off)
        .map(|node| node.name.clone())
        .collect();
    Snapshot {
        taken_at: now,
        unhealthy_pods: pods(raw, &off, now),
        alerts: alerts(&raw.alerts),
        pvcs: pvcs(&raw.pvc),
        gpus: gpus(raw, gpu_boxes),
        nodes,
    }
}

fn nodes(raw: &Raw) -> Vec<Node> {
    let usage = usage_by_node(raw);
    let addresses: HashMap<&str, &str> = raw
        .node_addresses
        .iter()
        .filter(|sample| is_one(sample.value))
        .map(|sample| (sample.label("node"), sample.label("address")))
        .collect();
    let mut nodes: Vec<Node> = raw
        .node_ready
        .iter()
        .filter(|sample| is_one(sample.value))
        .map(|sample| {
            let name = sample.label("node").to_owned();
            let state = match sample.label("status") {
                "true" => NodeState::Ready,
                "unknown" => NodeState::Off,
                _ => NodeState::NotReady,
            };
            let usage = if state == NodeState::Off {
                None
            } else {
                usage.get(&name).copied()
            };
            Node {
                address: addresses.get(name.as_str()).copied().unwrap_or_default().to_owned(),
                pressure: pressure_of(raw, &name),
                name,
                state,
                usage,
            }
        })
        .collect();
    nodes.sort_by(|a, b| a.name.cmp(&b.name));
    nodes
}

/// The pressure conditions that hold on `node`, sorted by name.
fn pressure_of(raw: &Raw, node: &str) -> Vec<String> {
    let mut conditions: Vec<String> = raw
        .node_pressure
        .iter()
        .filter(|sample| sample.label("node") == node)
        .map(|sample| sample.label("condition").to_owned())
        .collect();
    conditions.sort();
    conditions
}

/// The usage of each node with a node-exporter sample, each value as far as there is one. Joined by the node's `InternalIP`.
fn usage_by_node(raw: &Raw) -> HashMap<String, Usage> {
    let node_by_ip: HashMap<&str, &str> = raw
        .node_addresses
        .iter()
        .map(|sample| (sample.label("address"), sample.label("node")))
        .collect();
    let mut parts: HashMap<String, [Option<f64>; 3]> = HashMap::new();
    for (slot, samples) in [&raw.cpu, &raw.memory, &raw.disk].into_iter().enumerate() {
        for sample in samples {
            if let Some(node) = node_by_ip.get(instance_ip(sample.label("instance"))) {
                parts.entry((*node).to_owned()).or_default()[slot] = Some(sample.value);
            }
        }
    }
    parts
        .into_iter()
        .map(|(node, [cpu, mem, disk])| {
            (
                node,
                Usage {
                    cpu_pct: cpu,
                    mem_pct: mem,
                    disk_pct: disk,
                },
            )
        })
        .collect()
}

/// `198.51.100.3` from `198.51.100.3:9100`.
fn instance_ip(instance: &str) -> &str {
    instance.split_once(':').map_or(instance, |(ip, _)| ip)
}

fn pods(raw: &Raw, off: &[String], now: SystemTime) -> Vec<PodIssue> {
    let jobs: HashMap<(&str, &str), &str> = raw
        .job_owners
        .iter()
        .map(|sample| {
            (
                (sample.label("namespace"), sample.label("job_name")),
                sample.label("owner_name"),
            )
        })
        .collect();
    let pod_jobs: HashMap<(&str, &str), &str> = raw
        .pod_owners
        .iter()
        .map(|sample| {
            (
                (sample.label("namespace"), sample.label("pod")),
                sample.label("owner_name"),
            )
        })
        .collect();
    let created: HashMap<(&str, &str), SystemTime> = raw
        .pod_created
        .iter()
        .map(|sample| {
            (
                (sample.label("namespace"), sample.label("pod")),
                unix_time(sample.value),
            )
        })
        .collect();
    let mut issues: BTreeMap<(String, String), PodIssue> = BTreeMap::new();
    let groups = [
        (&raw.pods_not_ready, "NotReady"),
        (&raw.pods_pending, "Pending"),
        (&raw.pods_failed, FAILED),
    ];
    for (samples, reason) in groups {
        for sample in samples {
            let node = sample.label("node");
            if off.iter().any(|off_node| off_node == node) {
                continue;
            }
            let (namespace, name) = (sample.label("namespace"), sample.label("pod"));
            let owner_job = pod_jobs.get(&(namespace, name)).copied();
            let owner = owner_job.map(|job| jobs.get(&(namespace, job)).copied().unwrap_or(job).to_owned());
            issues
                .entry((namespace.to_owned(), name.to_owned()))
                .or_insert_with(|| PodIssue {
                    namespace: namespace.to_owned(),
                    name: name.to_owned(),
                    node: node.to_owned(),
                    reason: reason.to_owned(),
                    owner,
                    created: created.get(&(namespace, name)).copied(),
                    restarts_1h: 0,
                });
        }
    }
    let waiting: HashMap<(&str, &str), &str> = raw
        .container_waiting
        .iter()
        .map(|sample| ((sample.label("namespace"), sample.label("pod")), sample.label("reason")))
        .collect();
    let restarts: HashMap<(&str, &str), u64> = raw
        .pod_restarts
        .iter()
        .map(|sample| ((sample.label("namespace"), sample.label("pod")), count(sample.value)))
        .collect();
    for issue in issues.values_mut() {
        let key = (issue.namespace.as_str(), issue.name.as_str());
        if let Some(reason) = waiting.get(&key) {
            issue.reason = (*reason).to_owned();
        }
        issue.restarts_1h = restarts.get(&key).copied().unwrap_or(0);
    }
    let mut issues: Vec<PodIssue> = issues.into_values().collect();
    issues = keep_failures(issues, now);
    issues.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    issues
}

/// The failed pods to show: those created within [`FAILED_WINDOW`] of `now`, and of each owner (a `CronJob`, else its `Job`,
/// else the pod itself) only the newest. Pods of other reasons pass unchanged.
fn keep_failures(mut issues: Vec<PodIssue>, now: SystemTime) -> Vec<PodIssue> {
    let cutoff = now.checked_sub(FAILED_WINDOW).unwrap_or(UNIX_EPOCH);
    // The newest first (a pod with no creation time sorts last), so the first failure of an owner is the one kept.
    issues.sort_by_key(|issue| std::cmp::Reverse(issue.created));
    let mut owners_seen: HashSet<(String, String)> = HashSet::new();
    issues
        .into_iter()
        .filter(|issue| {
            if issue.reason != FAILED {
                return true;
            }
            if issue.created.is_some_and(|created| created < cutoff) {
                return false;
            }
            let owner = issue.owner.clone().unwrap_or_else(|| issue.name.clone());
            owners_seen.insert((issue.namespace.clone(), owner))
        })
        .collect()
}

/// A unix time in seconds as a `SystemTime`; a negative or NaN value is the epoch.
fn unix_time(seconds: f64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs_f64(seconds.max(0.0))
}

/// A counter's value as a whole count (restart counts; a NaN counts as 0).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a restart count is a non-negative whole number of a few thousand at most"
)]
fn count(value: f64) -> u64 {
    value.round().max(0.0) as u64
}

fn alerts(alerts: &[Alert]) -> Vec<AlertGroup> {
    let mut groups: BTreeMap<String, AlertGroup> = BTreeMap::new();
    for alert in alerts.iter().filter(|alert| alert.state == "firing") {
        let severity = alert.labels.get("severity").map_or("", String::as_str);
        // Watchdog is the always-firing heartbeat; its severity is `none`.
        if severity == "none" {
            continue;
        }
        let name = alert.labels.get("alertname").map_or("", String::as_str);
        groups
            .entry(name.to_owned())
            .and_modify(|group| {
                group.count += 1;
                group.since = [group.since, alert.active_at].into_iter().flatten().min();
            })
            .or_insert_with(|| AlertGroup {
                name: name.to_owned(),
                severity: severity.to_owned(),
                since: alert.active_at,
                count: 1,
            });
    }
    let mut groups: Vec<AlertGroup> = groups.into_values().collect();
    groups.sort_by(|a, b| {
        severity_rank(&a.severity)
            .cmp(&severity_rank(&b.severity))
            .then(a.name.cmp(&b.name))
    });
    groups
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "critical" => 0,
        "warning" => 1,
        "info" => 2,
        _ => 3,
    }
}

fn pvcs(samples: &[Sample]) -> Vec<PvcUsage> {
    let mut pvcs: Vec<PvcUsage> = samples
        .iter()
        .map(|sample| PvcUsage {
            namespace: sample.label("namespace").to_owned(),
            name: sample.label("persistentvolumeclaim").to_owned(),
            used_pct: sample.value,
        })
        .collect();
    pvcs.sort_by(|a, b| b.used_pct.total_cmp(&a.used_pct).then(a.name.cmp(&b.name)));
    pvcs
}

fn gpus(raw: &Raw, gpu_boxes: &BTreeMap<String, String>) -> Vec<Gpu> {
    let mut gpus: Vec<Gpu> = raw
        .gpu_up
        .iter()
        .map(|sample| {
            let instance = sample.label("instance");
            Gpu {
                name: gpu_boxes.get(instance).cloned().unwrap_or_else(|| instance.to_owned()),
                instance: instance.to_owned(),
                up: is_one(sample.value),
                utilization_pct: value_of(&raw.gpu_utilization, instance).map(|ratio| ratio * 100.0),
                temperature_c: value_of(&raw.gpu_temperature, instance),
                power_w: value_of(&raw.gpu_power, instance),
            }
        })
        .collect();
    gpus.sort_by(|a, b| a.name.cmp(&b.name));
    gpus
}

fn value_of(samples: &[Sample], instance: &str) -> Option<f64> {
    samples
        .iter()
        .find(|sample| sample.label("instance") == instance)
        .map(|sample| sample.value)
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
