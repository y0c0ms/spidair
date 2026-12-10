//! The failed-pod rule of [`super::keep_failures`] and the usage join of [`super::usage_by_node`], with the samples made by hand.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{FAILED, FAILED_WINDOW, PodIssue, Raw, Usage, keep_failures, usage_by_node};
use crate::prom::Sample;

const NOW: u64 = 2_000_000;

fn pod(name: &str, reason: &str, owner: Option<&str>, created: Option<u64>) -> PodIssue {
    PodIssue {
        namespace: "music".to_owned(),
        name: name.to_owned(),
        node: "node00tls".to_owned(),
        reason: reason.to_owned(),
        owner: owner.map(str::to_owned),
        created: created.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
        restarts_1h: 0,
    }
}

fn names(issues: &[PodIssue]) -> Vec<&str> {
    let mut names: Vec<&str> = issues.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW)
}

#[test]
fn of_each_cronjob_only_the_newest_failed_pod_is_kept() {
    let issues = vec![
        pod("sync-1", FAILED, Some("sync"), Some(NOW - 3_000)),
        pod("sync-2", FAILED, Some("sync"), Some(NOW - 1_000)),
        pod("sync-3", FAILED, Some("sync"), Some(NOW - 2_000)),
    ];
    assert_eq!(names(&keep_failures(issues, now())), ["sync-2"]);
}

#[test]
fn a_failure_older_than_the_window_is_hidden_and_an_owner_less_one_is_kept_alone() {
    let old = NOW - FAILED_WINDOW.as_secs() - 1;
    let issues = vec![
        pod("old-sync", FAILED, Some("sync"), Some(old)),
        pod("loose-a", FAILED, None, Some(NOW - 10)),
        pod("loose-b", FAILED, None, Some(NOW - 20)),
    ];
    assert_eq!(names(&keep_failures(issues, now())), ["loose-a", "loose-b"]);
}

#[test]
fn a_failure_exactly_at_the_window_edge_is_kept() {
    let edge = NOW - FAILED_WINDOW.as_secs();
    let issues = vec![pod("edge", FAILED, Some("sync"), Some(edge))];
    assert_eq!(names(&keep_failures(issues, now())), ["edge"]);
}

#[test]
fn other_reasons_pass_untouched_however_old_or_many() {
    let old = NOW - 10 * FAILED_WINDOW.as_secs();
    let issues = vec![
        pod("pending-a", "Pending", Some("sync"), Some(old)),
        pod("pending-b", "Pending", Some("sync"), Some(old)),
        pod("crash", "CrashLoopBackOff", None, None),
        pod("failed-new", FAILED, Some("sync"), Some(NOW - 5)),
    ];
    assert_eq!(
        names(&keep_failures(issues, now())),
        ["crash", "failed-new", "pending-a", "pending-b"]
    );
}

#[test]
fn a_failed_pod_without_a_creation_time_is_kept_behind_a_dated_one_of_its_cronjob() {
    let issues = vec![
        pod("undated", FAILED, Some("sync"), None),
        pod("dated", FAILED, Some("sync"), Some(NOW - 5)),
    ];
    assert_eq!(names(&keep_failures(issues, now())), ["dated"]);
}

fn sample(labels: &[(&str, &str)], value: f64) -> Sample {
    Sample {
        labels: labels
            .iter()
            .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
            .collect(),
        value,
    }
}

#[test]
fn a_node_with_cpu_and_memory_but_no_disk_sample_keeps_them_and_has_no_disk() {
    let raw = Raw {
        node_addresses: vec![sample(&[("node", "node00main"), ("address", "198.51.100.3")], 1.0)],
        cpu: vec![sample(&[("instance", "198.51.100.3:9100")], 90.4)],
        memory: vec![sample(&[("instance", "198.51.100.3:9100")], 36.2)],
        ..Raw::default()
    };
    let usage = usage_by_node(&raw);
    assert_eq!(
        usage.get("node00main"),
        Some(&Usage {
            cpu_pct: Some(90.4),
            mem_pct: Some(36.2),
            disk_pct: None,
        })
    );
}
