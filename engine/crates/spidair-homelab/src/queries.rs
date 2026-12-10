//! The `PromQL` the Homelab tab runs, one constant per query. Each is an instant query (`/api/v1/query`) except the alerts,
//! which come from `/api/v1/alerts`. The fixtures in `tests/fixtures` are the live answers to these strings.
//!
//! Pods: a Running pod that is not ready, a Pending pod, and a Failed pod that was not evicted; each is joined with
//! `kube_pod_info` for its node. A pod on a node that is off is dropped by the snapshot, not here.

/// Node Ready condition: `status` is `true` (ready), `false` (not ready) or `unknown` (kubelet gone: the node is off).
pub const NODE_READY: &str = r#"kube_node_status_condition{condition="Ready"}"#;

/// Node `InternalIP`, to map a node-exporter instance (`ip:9100`) to its node name.
pub const NODE_ADDRESSES: &str = r#"kube_node_status_addresses{type="InternalIP"}"#;

/// Node pressure conditions that hold (`MemoryPressure`, `DiskPressure`, `PIDPressure`), per node.
pub const NODE_PRESSURE: &str =
    r#"kube_node_status_condition{condition=~"MemoryPressure|DiskPressure|PIDPressure",status="true"} == 1"#;

/// Running pods that are not ready, with their node.
pub const POD_NOT_READY: &str = r#"(kube_pod_status_phase{phase="Running"} == 1 and on(namespace,pod) kube_pod_status_ready{condition="false"} == 1) * on(namespace,pod) group_left(node) max by (namespace,pod,node) (kube_pod_info)"#;

/// Pending pods, with their node (empty while unscheduled).
pub const POD_PENDING: &str = r#"(kube_pod_status_phase{phase="Pending"} == 1) * on(namespace,pod) group_left(node) max by (namespace,pod,node) (kube_pod_info)"#;

/// Failed pods that were not evicted (a finished `CronJob` pod shows here), with their node.
pub const POD_FAILED: &str = r#"(kube_pod_status_phase{phase="Failed"} == 1 unless on(namespace,pod) kube_pod_status_reason{reason="Evicted"} == 1) * on(namespace,pod) group_left(node) max by (namespace,pod,node) (kube_pod_info)"#;

/// The `Job` that owns each pod (`owner_name`), for the `CronJob` that owns the `Job`.
pub const POD_OWNER: &str = r#"kube_pod_owner{owner_kind="Job"}"#;

/// The `CronJob` that owns each `Job` (`job_name` -> `owner_name`).
pub const JOB_OWNER: &str = r#"kube_job_owner{owner_kind="CronJob"}"#;

/// Pod creation time in unix seconds; a failed pod older than a day is not shown.
pub const POD_CREATED: &str = r"kube_pod_created";

/// Containers waiting in a crash or pull error; the reason is the `reason` label.
pub const CONTAINER_WAITING: &str = r#"kube_pod_container_status_waiting_reason{reason=~"CrashLoopBackOff|ImagePullBackOff|ErrImagePull|CreateContainerConfigError"} == 1"#;

/// Container restarts in the last hour, per pod (the value is the count).
pub const POD_RESTARTS_1H: &str =
    r"sum by (namespace,pod) (increase(kube_pod_container_status_restarts_total[1h])) > 0";

/// CPU busy percent per node-exporter instance (`ip:9100`).
pub const NODE_CPU_PCT: &str = r#"100 * (1 - avg by (instance) (rate(node_cpu_seconds_total{mode="idle"}[5m])))"#;

/// Memory used percent per node-exporter instance.
pub const NODE_MEMORY_PCT: &str = r"100 * (1 - node_memory_MemAvailable_bytes / node_memory_MemTotal_bytes)";

/// Root filesystem used percent per node-exporter instance: the `/` mount of a real filesystem (ext4, xfs, btrfs or zfs),
/// one sample per node. Only `/`: a node's other mounts are not its root, and some read full (the WSL node has extra ones).
pub const NODE_DISK_PCT: &str = r#"100 * (1 - node_filesystem_avail_bytes{mountpoint="/",fstype=~"ext4|xfs|btrfs|zfs"} / node_filesystem_size_bytes{mountpoint="/",fstype=~"ext4|xfs|btrfs|zfs"})"#;

/// Bound PVCs and their used percent. The join drops the stale duplicates kubelet keeps for other namespaces.
pub const PVC_USED_PCT: &str = r#"max by (namespace,persistentvolumeclaim) (100 * kubelet_volume_stats_used_bytes / kubelet_volume_stats_capacity_bytes) * on(namespace,persistentvolumeclaim) group_left() (kube_persistentvolumeclaim_status_phase{phase="Bound"} == 1)"#;

/// GPU exporter reachability per instance (1 = up).
pub const GPU_UP: &str = r"nvidia_gpu_up";

/// GPU utilisation, a ratio from 0 to 1, per instance.
pub const GPU_UTILIZATION: &str = r"nvidia_gpu_utilization_ratio";

/// GPU temperature in degrees Celsius, per instance.
pub const GPU_TEMPERATURE: &str = r"nvidia_gpu_temperature_celsius";

/// GPU power draw in watts, per instance.
pub const GPU_POWER: &str = r"nvidia_gpu_power_watts";
