//! CPU, memory and GPU use of a process tree: the parsers of `/proc` and the tree walk, which are plain text work and
//! build on every platform. The Linux reader that takes the readings is [`sampler::Sampler`](crate::usage::sampler::Sampler).
//!
//! CPU is the utime and stime deltas of each process over the wall time since the last reading, as a percentage of one
//! core (100% is one core, so 340% is 3.4 cores). Memory is the resident set summed over the tree. GPU is the busiest DRM
//! engine of the tree: each open DRM file (`/dev/dri/*`) reports its engines' busy time in `drm-engine-<name>: <ns> ns`
//! lines of its `fdinfo`; the same client shows up in several fds (and processes), so a client counts once per engine,
//! and the engine's busy time over the wall time is its share. A tree's usage is only given once a reading before it
//! exists.

#[cfg(target_os = "linux")]
pub mod sampler;

use std::collections::{HashMap, HashSet};

/// One process's fields from `/proc/<pid>/stat` that the sampler reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcStat {
    /// The parent's pid.
    pub ppid: u32,
    /// utime plus stime, in clock ticks.
    pub cpu_ticks: u64,
    /// The start time in clock ticks since boot: with the pid it tells a reused pid apart.
    pub start_ticks: u64,
    /// The resident set in pages.
    pub rss_pages: u64,
}

/// Parses `/proc/<pid>/stat`. The command name sits in parentheses and may hold spaces, so the fields are counted from
/// the last `)`: after it, the state is field 3 of `proc(5)`, and each field's index is its number minus 3.
#[must_use]
pub fn parse_stat(text: &str) -> Option<ProcStat> {
    let after = text.get(text.rfind(')')? + 1..)?;
    let fields: Vec<&str> = after.split_whitespace().collect();
    let field = |number: usize| fields.get(number - 3).copied();
    let cpu_ticks = field(14)?.parse::<u64>().ok()?.saturating_add(field(15)?.parse().ok()?);
    Some(ProcStat {
        ppid: field(4)?.parse().ok()?,
        cpu_ticks,
        start_ticks: field(22)?.parse().ok()?,
        rss_pages: field(24)?.parse().ok()?,
    })
}

/// What one `/proc/<pid>/fdinfo/<fd>` of a DRM file says: its client id and its engines' busy time in nanoseconds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrmFdInfo {
    /// `drm-client-id`: one per open DRM client, the same in every fd of it. `None` when the driver gives none.
    pub client_id: Option<u64>,
    /// Each `drm-engine-<name>: <ns> ns` line, as (name, busy nanoseconds).
    pub engines: Vec<(String, u64)>,
}

/// Parses a DRM `fdinfo` file (`drm-engine-*` lines in `ns` only; other units and other keys are ignored).
#[must_use]
pub fn parse_fdinfo(text: &str) -> DrmFdInfo {
    let mut info = DrmFdInfo::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if key == "drm-client-id" {
            info.client_id = value.parse().ok();
        } else if let Some(engine) = key.strip_prefix("drm-engine-")
            && let Some(ns) = value.strip_suffix("ns").and_then(|n| n.trim_end().parse().ok())
        {
            info.engines.push((engine.to_owned(), ns));
        }
    }
    info
}

/// The pids of the tree rooted at `root` (the root first), from the parent links of `table`. A process whose parent
/// chain loops back is counted once.
#[must_use]
pub fn tree_pids<S: std::hash::BuildHasher>(root: u32, table: &HashMap<u32, ProcStat, S>) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, stat) in table {
        children.entry(stat.ppid).or_default().push(*pid);
    }
    let mut seen = HashSet::from([root]);
    let mut order = vec![root];
    let mut next = 0;
    while let Some(&pid) = order.get(next) {
        next += 1;
        for &child in children.get(&pid).into_iter().flatten() {
            if seen.insert(child) {
                order.push(child);
            }
        }
    }
    order.retain(|pid| table.contains_key(pid));
    order
}

/// One reading of a process tree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    /// CPU since the last reading, in percent of one core.
    pub cpu_percent: f64,
    /// Resident memory of the tree, in bytes.
    pub rss_bytes: u64,
    /// The busiest DRM engine's share of the wall time since the last reading, in percent (0 when none reports).
    pub gpu_percent: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/proc/<pid>/stat` of a Firefox content process, captured on the test machine.
    const RDD_STAT: &str = include_str!("../fixtures/stat-rdd-process.txt");
    /// `/proc/<pid>/stat` of ollama, captured on the test machine (its command name is one word).
    const OLLAMA_STAT: &str = include_str!("../fixtures/stat-ollama-serve.txt");
    /// Three DRM fds of a Firefox content process on amdgpu, captured on the test machine: one engine-reporting client.
    const RDD_FDINFO: &str = include_str!("../fixtures/fdinfo-rdd-process.txt");
    /// Three fds of one Plasma keyboard client on amdgpu, captured on the test machine.
    const KEYBOARD_FDINFO: &str = include_str!("../fixtures/fdinfo-plasma-keyboard.txt");
    /// An Xwayland fd on the card device (`card1`), captured on the test machine.
    const XWAYLAND_FDINFO: &str = include_str!("../fixtures/fdinfo-xwayland-card1.txt");

    fn stat(ppid: u32, cpu_ticks: u64, start: u64, rss: u64) -> ProcStat {
        ProcStat {
            ppid,
            cpu_ticks,
            start_ticks: start,
            rss_pages: rss,
        }
    }

    #[test]
    fn parse_stat_reads_the_fields_of_a_captured_process_past_a_spaced_name() {
        let stat = parse_stat(RDD_STAT).expect("a stat line");
        assert_eq!(stat.ppid, 1_756_625);
        assert_eq!(stat.cpu_ticks, 43_251 + 16_854, "utime plus stime");
        assert_eq!(stat.start_ticks, 6_056_252);
        assert_eq!(stat.rss_pages, 10_953);
    }

    #[test]
    fn parse_stat_reads_a_one_word_name() {
        let stat = parse_stat(OLLAMA_STAT).expect("a stat line");
        assert_eq!(stat.ppid, 1);
        assert_eq!(stat.cpu_ticks, 226 + 83, "utime plus stime");
        assert_eq!(stat.start_ticks, 1685);
    }

    #[test]
    fn parse_stat_refuses_a_short_or_garbled_line() {
        assert_eq!(parse_stat("42 (x) S 1 2"), None);
        assert_eq!(parse_stat("no parens here"), None);
    }

    /// The fd blocks of a `fdinfo` capture, one per fd, in the order the capture lists them.
    fn fd_blocks(capture: &str) -> Vec<DrmFdInfo> {
        capture.split("--- fd ").skip(1).map(parse_fdinfo).collect()
    }

    #[test]
    fn parse_fdinfo_gives_each_fd_its_own_client_and_only_the_engines_it_reports() {
        let blocks = fd_blocks(RDD_FDINFO);
        let clients: Vec<Option<u64>> = blocks.iter().map(|b| b.client_id).collect();
        assert_eq!(clients, [Some(72_479), Some(49_488), Some(50_380)]);
        assert!(blocks[0].engines.is_empty() && blocks[2].engines.is_empty());
        assert_eq!(
            blocks[1].engines,
            [
                ("gfx".to_owned(), 31_542_045),
                ("compute".to_owned(), 6_434_181),
                ("enc".to_owned(), 2_112_825_634_014),
            ]
        );
    }

    #[test]
    fn parse_fdinfo_of_a_card_fd_with_no_engine_lines_has_its_client_and_no_engines() {
        let info = parse_fdinfo(XWAYLAND_FDINFO);
        assert_eq!(info.client_id, Some(126));
        assert_eq!(info.engines, []);
    }

    #[test]
    fn three_fds_of_one_client_report_the_same_client_and_engines() {
        let blocks = fd_blocks(KEYBOARD_FDINFO);
        assert_eq!(blocks.len(), 3, "three fds of the client");
        assert!(blocks.iter().all(|b| b.client_id == Some(125)));
        assert_eq!(
            blocks[0].engines,
            [("gfx".to_owned(), 234_925_696), ("compute".to_owned(), 1_048_907)]
        );
        assert!(blocks.iter().all(|b| b.engines == blocks[0].engines));
    }

    #[test]
    fn parse_fdinfo_ignores_non_ns_units_and_missing_ids() {
        let info = parse_fdinfo("drm-driver:\ti915\ndrm-engine-render:\t5 ms\ndrm-engine-copy:\t9 ns\n");
        assert_eq!(info.client_id, None);
        assert_eq!(info.engines, [("copy".to_owned(), 9)]);
    }

    #[test]
    fn tree_pids_sums_the_root_and_every_descendant_and_no_other_process() {
        let table = HashMap::from([
            (10, stat(1, 0, 0, 0)),
            (11, stat(10, 0, 0, 0)),
            (12, stat(10, 0, 0, 0)),
            (13, stat(12, 0, 0, 0)),
            (20, stat(1, 0, 0, 0)),
        ]);
        let mut pids = tree_pids(10, &table);
        pids.sort_unstable();
        assert_eq!(pids, [10, 11, 12, 13]);
        assert_eq!(tree_pids(99, &table), Vec::<u32>::new(), "a gone root has no tree");
    }

    #[test]
    fn tree_pids_counts_a_parent_loop_once() {
        let table = HashMap::from([(5, stat(6, 0, 0, 0)), (6, stat(5, 0, 0, 0))]);
        let mut pids = tree_pids(5, &table);
        pids.sort_unstable();
        assert_eq!(pids, [5, 6]);
    }
}
