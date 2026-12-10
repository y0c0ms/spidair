//! The Linux reader of [`Usage`](super::Usage): takes a reading of each process tree from `/proc` and keeps the counters
//! the next reading needs. See [`super`] for what the numbers mean.

use std::collections::HashMap;
use std::fs;
use std::time::Instant;

use super::{ProcStat, Usage, parse_fdinfo, parse_stat, tree_pids};

/// The per-process and per-client counters the last reading kept, so the next one can take deltas.
#[derive(Debug, Default)]
pub struct Sampler {
    /// Each process's (start ticks, cpu ticks) at the last reading.
    cpu: HashMap<u32, (u64, u64)>,
    /// Each tree's busy nanoseconds at the last reading.
    gpu: HashMap<String, EngineCounters>,
    /// When the last reading was taken.
    at: Option<Instant>,
}

impl Sampler {
    /// A sampler that has taken no reading yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads every tree of `roots` (a key and the root pid each) at `now`, and returns the usage of the trees that a
    /// reading before this one covers. Trees that have no live process are left out.
    pub fn sample(&mut self, roots: &[(String, u32)], now: Instant) -> Vec<(String, Usage)> {
        let table = scan_stat();
        let wall = self.at.map(|at| now.saturating_duration_since(at).as_secs_f64());
        self.at = Some(now);
        let next_cpu = table
            .iter()
            .map(|(pid, stat)| (*pid, (stat.start_ticks, stat.cpu_ticks)))
            .collect();
        let mut gpu_next = HashMap::new();
        let mut out = Vec::new();
        for (key, root) in roots {
            let pids = tree_pids(*root, &table);
            if pids.is_empty() {
                continue;
            }
            let cpu_ticks = self.tree_cpu_ticks(&pids, &table);
            let rss_pages: u64 = pids.iter().filter_map(|pid| table.get(pid)).map(|s| s.rss_pages).sum();
            let (gpu_busy, counters) = gpu_deltas(&gpu_engines(&pids), self.gpu.get(key));
            gpu_next.insert(key.clone(), counters);
            let Some(wall) = wall.filter(|w| *w > 0.0) else {
                continue;
            };
            out.push((
                key.clone(),
                Usage {
                    cpu_percent: ticks_to_percent(cpu_ticks, wall),
                    rss_bytes: rss_pages.saturating_mul(page_size()),
                    gpu_percent: nanos_to_percent(gpu_busy, wall),
                },
            ));
        }
        self.cpu = next_cpu;
        self.gpu = gpu_next;
        out
    }

    /// The cpu ticks the tree `pids` used since the last reading: the sum over its members.
    fn tree_cpu_ticks(&self, pids: &[u32], table: &HashMap<u32, ProcStat>) -> u64 {
        pids.iter().map(|pid| self.cpu_delta(*pid, table)).sum()
    }

    /// The cpu ticks `pid` used since the last reading. Zero for a process the last reading did not see (or saw under
    /// another start time, a reused pid).
    fn cpu_delta(&self, pid: u32, table: &HashMap<u32, ProcStat>) -> u64 {
        let (Some(stat), Some((started, ticks_before))) = (table.get(&pid), self.cpu.get(&pid)) else {
            return 0;
        };
        if *started == stat.start_ticks {
            stat.cpu_ticks.saturating_sub(*ticks_before)
        } else {
            0
        }
    }
}

/// The processes that have a `stat` file now, by pid. A process that vanishes while it is read is left out.
fn scan_stat() -> HashMap<u32, ProcStat> {
    let mut table = HashMap::new();
    let Ok(dir) = fs::read_dir("/proc") else {
        return table;
    };
    for entry in dir.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if let Some(stat) = fs::read_to_string(entry.path().join("stat"))
            .ok()
            .and_then(|text| parse_stat(&text))
        {
            table.insert(pid, stat);
        }
    }
    table
}

/// The busy nanoseconds of the busiest engine since the last reading (`before`), and the counters the next reading
/// takes its deltas from. A client's engine is counted once, however many fds it has.
fn gpu_deltas(engines: &ClientEngines, before: Option<&EngineCounters>) -> (u64, EngineCounters) {
    let mut busy: HashMap<&str, u64> = HashMap::new();
    let mut counters = HashMap::new();
    for (client, per_engine) in engines {
        for (engine, ns) in per_engine {
            let key = (client.clone(), engine.clone());
            if let Some(prev) = before.and_then(|b| b.get(&key)) {
                *busy.entry(engine.as_str()).or_default() += ns.saturating_sub(*prev);
            }
            counters.insert(key, *ns);
        }
    }
    (busy.values().copied().max().unwrap_or(0), counters)
}

/// Each DRM client's busy nanoseconds per engine.
type ClientEngines = HashMap<String, HashMap<String, u64>>;
/// The busy nanoseconds at a reading, by (client, engine).
type EngineCounters = HashMap<(String, String), u64>;

/// The DRM engines of `pids`' open DRM files: per client, the busiest reading of each engine's busy time (the same
/// client in several fds gives the same counters, so the maximum is that client's counter).
fn gpu_engines(pids: &[u32]) -> ClientEngines {
    let mut clients: HashMap<String, HashMap<String, u64>> = HashMap::new();
    for pid in pids {
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            let is_drm = fs::read_link(fd.path()).is_ok_and(|target| target.starts_with("/dev/dri"));
            if !is_drm {
                continue;
            }
            let name = fd.file_name();
            let Some(text) = fs::read_to_string(format!("/proc/{pid}/fdinfo/{}", name.to_string_lossy())).ok() else {
                continue;
            };
            let info = parse_fdinfo(&text);
            let client = match info.client_id {
                Some(id) => format!("client-{id}"),
                None => format!("fd-{pid}-{}", name.to_string_lossy()),
            };
            let per_engine = clients.entry(client).or_default();
            for (engine, ns) in info.engines {
                let counter = per_engine.entry(engine).or_default();
                *counter = (*counter).max(ns);
            }
        }
    }
    clients
}

#[expect(
    clippy::cast_precision_loss,
    reason = "clock ticks and nanoseconds are counters far below 2^53 for any interval the sampler sees"
)]
fn ticks_to_percent(ticks: u64, wall_secs: f64) -> f64 {
    ticks as f64 / clock_ticks_per_second() / wall_secs * 100.0
}

#[expect(
    clippy::cast_precision_loss,
    reason = "busy nanoseconds are counters far below 2^53 for any interval the sampler sees"
)]
fn nanos_to_percent(ns: u64, wall_secs: f64) -> f64 {
    ns as f64 / (wall_secs * 1e9) * 100.0
}

/// `USER_HZ`, the unit of the stat times in `/proc` (the kernel's HZ is not what `/proc` reports in).
fn clock_ticks_per_second() -> f64 {
    let hz = nix::unistd::sysconf(nix::unistd::SysconfVar::CLK_TCK)
        .ok()
        .flatten()
        .filter(|hz| *hz > 0)
        .unwrap_or(100);
    #[expect(clippy::cast_precision_loss, reason = "a clock tick rate is a small integer")]
    {
        hz as f64
    }
}

fn page_size() -> u64 {
    nix::unistd::sysconf(nix::unistd::SysconfVar::PAGE_SIZE)
        .ok()
        .flatten()
        .and_then(|size| u64::try_from(size).ok())
        .filter(|size| *size > 0)
        .unwrap_or(4096)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(ppid: u32, cpu_ticks: u64, start: u64, rss: u64) -> ProcStat {
        ProcStat {
            ppid,
            cpu_ticks,
            start_ticks: start,
            rss_pages: rss,
        }
    }

    #[test]
    fn the_tree_sum_adds_each_members_cpu_and_leaves_out_the_rest() {
        let mut sampler = Sampler::new();
        sampler.cpu = HashMap::from([(10, (1, 100)), (11, (1, 50)), (12, (1, 0)), (99, (1, 0))]);
        let table = HashMap::from([
            (10, stat(1, 130, 1, 0)),
            (11, stat(10, 60, 1, 0)),
            (12, stat(10, 5, 1, 0)),
            (99, stat(1, 1000, 1, 0)),
        ]);
        let pids = tree_pids(10, &table);
        assert_eq!(
            sampler.tree_cpu_ticks(&pids, &table),
            30 + 10 + 5,
            "pid 99 is not in the tree"
        );
    }

    #[test]
    fn a_reused_pid_with_another_start_time_contributes_no_cpu() {
        let mut sampler = Sampler::new();
        sampler.cpu.insert(7, (100, 500));
        let table = HashMap::from([(7, stat(1, 900, 200, 0))]);
        assert_eq!(sampler.cpu_delta(7, &table), 0);
        let table = HashMap::from([(7, stat(1, 900, 100, 0))]);
        assert_eq!(sampler.cpu_delta(7, &table), 400);
    }

    #[test]
    fn a_tree_needs_a_baseline_reading_before_it_gives_usage() {
        let mut sampler = Sampler::new();
        let root = std::process::id();
        let key = "self".to_owned();
        let t0 = Instant::now();
        assert!(sampler.sample(&[(key.clone(), root)], t0).is_empty(), "a baseline only");
        let got = sampler.sample(&[(key.clone(), root)], t0 + std::time::Duration::from_secs(2));
        assert_eq!(got.len(), 1);
        let (name, usage) = &got[0];
        assert_eq!(name, &key);
        assert!(usage.rss_bytes > 0, "the test process has resident memory");
        assert!(usage.cpu_percent >= 0.0);
        assert!(usage.gpu_percent >= 0.0);
    }

    #[test]
    fn a_tree_with_no_live_process_is_left_out() {
        let mut sampler = Sampler::new();
        let t0 = Instant::now();
        sampler.sample(&[("gone".to_owned(), u32::MAX - 1)], t0);
        let got = sampler.sample(
            &[("gone".to_owned(), u32::MAX - 1)],
            t0 + std::time::Duration::from_secs(2),
        );
        assert_eq!(got, []);
    }

    #[test]
    fn percentages_are_per_core_and_per_engine_wall_time() {
        assert!(
            (ticks_to_percent(400, 2.0) - 200.0).abs() < 1e-9,
            "400 ticks = 4 s in 2 s = 200%"
        );
        assert!(
            (nanos_to_percent(1_000_000_000, 2.0) - 50.0).abs() < 1e-9,
            "1 s busy in 2 s = 50%"
        );
    }
}
