//! What was done on each day: the answers of the models, the sessions and subagent runs begun, and what the answers cost at
//! the prices of the API. Counted from the session files on this computer; nothing is sent anywhere.
//!
//! **The file.** `<agent dir>/activity.bin` keeps the count, so a start reads one line of it and no session. Its first line
//! is JSON: the version, the days, and how many files and answers follow. After it, as little-endian `u64`: for each session
//! file a hash of its path and how far it was read, then a hash of each answer counted.
//!
//! **Each answer counts once.** A session copied into a second file, a run that an earlier version of spidair wrote twice, and
//! a file that is read again after it was rewritten bring the same answers again: an answer is known by its time and its
//! tokens. Days are only ever added to, so a deleted session takes nothing away.
//!
//! **An update** ([`update`]) lists the session folders and reads only what was appended since the last one. Two spidairs do not
//! count at the same time: the second one leaves it to the first.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use spidair_types::{create_like, replace_file, temp_beside, try_lock_for_write};
use time::{Duration, OffsetDateTime, UtcOffset};

/// The file's name in the agent directory.
pub const ACTIVITY_FILE: &str = "activity.bin";
/// The format of the file. Another one is counted anew.
const VERSION: u32 = 1;
/// How often a long count is saved: the first one reads every session, and spidair may end before it does.
const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(5);
/// The longest line that is read: an answer is far smaller, a longer line is a tool's output.
const LINE_MAX: u64 = 64 * 1024 * 1024;
/// Set in how far a file was read once an answer of it was counted: it is a session or a run by then.
const BEGUN: u64 = 1 << 63;

/// One day. `day` counts from 1970-01-01, in local time.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Day {
    /// The day.
    pub day: i32,
    /// Answers of the models.
    pub answers: u64,
    /// Sessions whose first answer was on this day.
    pub sessions: u64,
    /// Subagent runs whose first answer was on this day.
    pub runs: u64,
    /// Millionths of a dollar.
    pub cost: u64,
}

/// The first line of the file.
#[derive(Debug, Serialize, Deserialize)]
struct Head {
    version: u32,
    /// Every session was counted once: the days can be shown.
    whole: bool,
    days: Vec<Day>,
    files: usize,
    answers: usize,
}

/// The count with what an update needs.
#[derive(Debug, Default)]
struct Count {
    whole: bool,
    days: HashMap<i32, Day>,
    /// How far each file was read, by the hash of its path.
    files: HashMap<u64, u64>,
    seen: HashSet<u64>,
}

/// Where sessions are looked for.
#[derive(Debug, Clone)]
pub struct Roots {
    /// The folder of the sessions. A file deeper than [`own_depth`](Self::own_depth) is a subagent's run.
    pub sessions: PathBuf,
    /// How deep the operator's own sessions are in it: 2 with a folder for each project, 1 for a single folder.
    pub own_depth: usize,
    /// The folder of the subagents' runs.
    pub runs: PathBuf,
}

/// The local day of `ms` (Unix milliseconds).
#[must_use]
pub fn local_day(ms: u64) -> Option<i32> {
    let at = OffsetDateTime::UNIX_EPOCH + Duration::milliseconds(i64::try_from(ms).ok()?);
    let local = at.to_offset(UtcOffset::local_offset_at(at).unwrap_or(UtcOffset::UTC));
    Some(local.date().to_julian_day() - OffsetDateTime::UNIX_EPOCH.date().to_julian_day())
}

/// The days as they were last counted, the oldest first; `None` when they never were (or by another version), or when the
/// first count is not through yet.
#[must_use]
pub fn read_days(path: &Path) -> Option<Vec<Day>> {
    let mut line = String::new();
    BufReader::new(File::open(path).ok()?).read_line(&mut line).ok()?;
    let head: Head = serde_json::from_str(&line).ok()?;
    (head.version == VERSION && head.whole).then_some(head.days)
}

/// Whether the count should be written now: something changed and the last save is long enough ago.
fn due_to_save(changed: bool, since_save: std::time::Duration) -> bool {
    changed && since_save >= SAVE_EVERY
}

/// Counts what the session files gained since the last count and returns the days; `None` when another spidair is counting.
///
/// # Errors
/// The count could not be written. A session file that cannot be read is left out.
pub fn update(path: &Path, roots: &Roots) -> io::Result<Option<Vec<Day>>> {
    let Some(_lock) = try_lock_for_write(path)? else {
        return Ok(None);
    };
    let mut count = Count::read(path).unwrap_or_default();
    let mut changed = !count.whole;
    let mut saved = std::time::Instant::now();
    for (root, own_depth) in [(&roots.sessions, Some(roots.own_depth)), (&roots.runs, None)] {
        let mut found = Vec::new();
        list(root, 1, &mut found);
        for (file, depth, size) in found {
            changed |= count.file(&file, size, own_depth == Some(depth)).unwrap_or(false);
            if due_to_save(changed, saved.elapsed()) {
                count.write(path)?;
                saved = std::time::Instant::now();
            }
        }
    }
    count.whole = true;
    if changed || !path.exists() {
        count.write(path)?;
    }
    Ok(Some(count.sorted()))
}

/// The session files under `dir`, with their depth and size. `events.jsonl` of a run is no session.
fn list(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, usize, u64)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            list(&path, depth + 1, out);
        } else if kind.is_file()
            && path.extension().is_some_and(|ext| ext == "jsonl")
            && path.file_name().is_some_and(|name| name != "events.jsonl")
            && let Ok(meta) = entry.metadata()
        {
            out.push((path, depth, meta.len()));
        }
    }
}

/// A line of a session file, as far as the count reads it.
#[derive(Deserialize)]
struct Line {
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    role: Option<String>,
    timestamp: Option<serde_json::Number>,
    usage: Option<Usage>,
    #[serde(rename = "content")]
    _content: Option<IgnoredAny>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Usage {
    output: f64,
    total_tokens: f64,
    cost: Option<Cost>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Cost {
    total: f64,
}

/// An answer: when it came, what it cost, and the hash it is known by.
struct Answer {
    at_ms: u64,
    cost: u64,
    known_by: u64,
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "token counts and prices are positive and small"
)]
fn answer_of(line: &[u8]) -> Option<Answer> {
    // Most lines are no answers: a look at the bytes spares reading them.
    const ROLE: &[u8] = b"\"assistant\"";
    if !line.windows(ROLE.len()).any(|w| w == ROLE) {
        return None;
    }
    let message = serde_json::from_slice::<Line>(line).ok()?.message?;
    if message.role.as_deref() != Some("assistant") {
        return None;
    }
    let usage = message.usage?;
    // A request that failed or was stopped before its first token is no answer.
    if usage.total_tokens <= 0.0 {
        return None;
    }
    let at_ms = message.timestamp?.as_f64().filter(|t| *t > 0.0)? as u64;
    let known_by = [at_ms, usage.total_tokens as u64, usage.output as u64]
        .into_iter()
        .fold(0, |hash, part| mix(hash ^ part));
    let cost = usage.cost.map_or(0.0, |cost| cost.total.max(0.0) * 1e6).round() as u64;
    Some(Answer { at_ms, cost, known_by })
}

/// Spreads the bits of `n` (`splitmix64`): the same on every computer and in every version, which the standard hasher is not.
fn mix(n: u64) -> u64 {
    let n = n.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    n ^ (n >> 31)
}

fn hash_path(path: &Path) -> u64 {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0, |hash, byte| mix(hash ^ u64::from(*byte)))
}

impl Count {
    fn read(path: &Path) -> Option<Self> {
        let mut file = BufReader::new(File::open(path).ok()?);
        let mut line = String::new();
        file.read_line(&mut line).ok()?;
        let head: Head = serde_json::from_str(&line).ok()?;
        if head.version != VERSION {
            return None;
        }
        let mut rest = Vec::new();
        file.read_to_end(&mut rest).ok()?;
        let mut numbers = rest.as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b));
        // A file that ends early is counted anew: with fewer known answers some would count twice.
        if rest.len() != (head.files * 2 + head.answers) * 8 {
            return None;
        }
        let files = (0..head.files)
            .filter_map(|_| Some((numbers.next()?, numbers.next()?)))
            .collect();
        Some(Self {
            whole: head.whole,
            days: head.days.into_iter().map(|day| (day.day, day)).collect(),
            files,
            seen: numbers.collect(),
        })
    }

    fn sorted(&self) -> Vec<Day> {
        let mut days: Vec<Day> = self.days.values().copied().collect();
        days.sort_unstable_by_key(|day| day.day);
        days
    }

    fn write(&self, path: &Path) -> io::Result<()> {
        let head = Head {
            version: VERSION,
            whole: self.whole,
            days: self.sorted(),
            files: self.files.len(),
            answers: self.seen.len(),
        };
        let mut bytes = serde_json::to_vec(&head)?;
        bytes.push(b'\n');
        let files = self.files.iter().flat_map(|(path, read)| [*path, *read]);
        for number in files.chain(self.seen.iter().copied()) {
            bytes.extend_from_slice(&number.to_le_bytes());
        }
        let tmp = temp_beside(path);
        let written = create_like(&tmp, path)
            .and_then(|mut file| file.write_all(&bytes))
            .and_then(|()| replace_file(&tmp, path));
        if written.is_err() {
            fs::remove_file(&tmp).ok();
        }
        written
    }

    /// Counts what `path` gained since it was last read. True when there was something to read. `own`: a session of the
    /// operator, not a subagent's run.
    fn file(&mut self, path: &Path, size: u64, own: bool) -> io::Result<bool> {
        let key = hash_path(path);
        let kept = self.files.get(&key).copied();
        let known = kept.map(|kept| kept & !BEGUN);
        if known == Some(size) {
            return Ok(false);
        }
        // A file that shrank was written anew: from its start, where the known answers do not count again.
        let mut at = read_start(known, size);
        let mut file = BufReader::with_capacity(256 * 1024, File::open(path)?);
        file.seek(SeekFrom::Start(at))?;
        let mut begun = kept.is_some_and(|kept| kept & BEGUN != 0);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = file.by_ref().take(LINE_MAX).read_until(b'\n', &mut line)?;
            // A last line without its end is still being written: the next count reads it.
            let ends_line = line.last() == Some(&b'\n');
            if read == 0 || line_is_half(read as u64, ends_line) {
                break;
            }
            at += read as u64;
            let Some(answer) = answer_of(&line) else { continue };
            let Some(day) = local_day(answer.at_ms) else { continue };
            if !self.seen.insert(answer.known_by) {
                continue;
            }
            let of_day = self.days.entry(day).or_insert_with(|| Day { day, ..Day::default() });
            of_day.answers += 1;
            of_day.cost += answer.cost;
            if !begun {
                begun = true;
                of_day.sessions += u64::from(own);
                of_day.runs += u64::from(!own);
            }
        }
        self.files.insert(key, stored_offset(at, begun));
        Ok(known != Some(at))
    }
}

/// The byte a file is read from: where it was left, or its start when it is new or shorter than what was read.
fn read_start(known: Option<u64>, size: u64) -> u64 {
    known.filter(|&read| read < size).unwrap_or(0)
}

/// Whether the read taken is the start of a line still being written (no line end, under the longest line).
fn line_is_half(read: u64, ends_newline: bool) -> bool {
    !ends_newline && read < LINE_MAX
}

/// The offset kept for a file after a read, with the bit that says its first answer was counted.
fn stored_offset(at: u64, begun: bool) -> u64 {
    at | if begun { BEGUN } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_MS: u64 = 86_400_000;
    /// Noon of a winter day, UTC.
    const NOON: u64 = 1_700_049_600_000;

    struct Store {
        dir: tempfile::TempDir,
    }

    impl Store {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("sessions/--p--/old-run")).unwrap();
            fs::create_dir_all(dir.path().join("runs/r1")).unwrap();
            Self { dir }
        }

        fn file(&self) -> PathBuf {
            self.dir.path().join(ACTIVITY_FILE)
        }

        fn put(&self, name: &str, text: &str) {
            fs::write(self.dir.path().join(name), text).unwrap();
        }

        fn update(&self) -> Vec<Day> {
            let roots = Roots {
                sessions: self.dir.path().join("sessions"),
                own_depth: 2,
                runs: self.dir.path().join("runs"),
            };
            update(&self.file(), &roots).unwrap().unwrap()
        }
    }

    fn answer(at_ms: u64, tokens: u64) -> String {
        format!(
            "{{\"type\":\"message\",\"id\":\"x\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\
             \"text\":\"hi\"}}],\"timestamp\":{at_ms},\"usage\":{{\"output\":3,\"totalTokens\":{tokens},\
             \"cost\":{{\"total\":0.25}}}}}}}}\n"
        )
    }

    const HEADER: &str = "{\"type\":\"session\",\"version\":3,\"id\":\"s\"}\n";

    fn sums(days: &[Day]) -> (u64, u64, u64, u64) {
        days.iter().fold((0, 0, 0, 0), |sum, day| {
            (
                sum.0 + day.answers,
                sum.1 + day.sessions,
                sum.2 + day.runs,
                sum.3 + day.cost,
            )
        })
    }

    #[test]
    fn answers_count_on_their_day_by_session_and_run() {
        let store = Store::new();
        assert_eq!(read_days(&store.file()), None, "never counted");
        let user = "{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"say \\\"assistant\\\"\"}}\n";
        let failed = answer(NOON, 0);
        let two = format!(
            "{HEADER}{user}{failed}{}{}",
            answer(NOON, 10),
            answer(NOON + DAY_MS, 20)
        );
        store.put("sessions/--p--/a.jsonl", &two);
        store.put("sessions/--p--/old-run/b.jsonl", &answer(NOON, 30));
        store.put("runs/r1/session.jsonl", &answer(NOON, 40));
        store.put("runs/r1/events.jsonl", &answer(NOON, 50));
        let days = store.update();
        let first = local_day(NOON).unwrap();
        assert_eq!(
            days,
            [
                Day {
                    day: first,
                    answers: 3,
                    sessions: 1,
                    runs: 2,
                    cost: 750_000
                },
                Day {
                    day: first + 1,
                    answers: 1,
                    sessions: 0,
                    runs: 0,
                    cost: 250_000
                },
            ]
        );
        assert_eq!(read_days(&store.file()).unwrap(), days, "the next start reads it");
    }

    #[test]
    fn only_what_was_appended_is_read_and_a_half_written_line_waits() {
        let store = Store::new();
        let name = "sessions/--p--/a.jsonl";
        let (one, two) = (format!("{HEADER}{}", answer(NOON, 1)), answer(NOON, 2));
        let (half, rest) = two.split_at(40);
        store.put(name, &format!("{one}{half}"));
        assert_eq!(sums(&store.update()).0, 1);
        store.put(name, &format!("{one}{half}{rest}"));
        assert_eq!(sums(&store.update()), (2, 1, 0, 500_000));
        assert_eq!(sums(&store.update()), (2, 1, 0, 500_000), "nothing new");
    }

    /// A session that had no answer at the first count is one once it has.
    #[test]
    fn a_session_begins_with_its_first_answer() {
        let store = Store::new();
        store.put("sessions/--p--/a.jsonl", HEADER);
        assert_eq!(sums(&store.update()), (0, 0, 0, 0));
        store.put("sessions/--p--/a.jsonl", &format!("{HEADER}{}", answer(NOON, 1)));
        assert_eq!(sums(&store.update()).1, 1);
    }

    /// The same answers come in a copied session, in a file that was written anew, and never twice into the count. What is
    /// deleted keeps its days.
    #[test]
    fn an_answer_counts_once_and_a_deleted_session_keeps_its_days() {
        let store = Store::new();
        let text = format!("{HEADER}{}{}", answer(NOON, 1), answer(NOON, 2));
        store.put("sessions/--p--/a.jsonl", &text);
        store.put("sessions/--p--/copy.jsonl", &text);
        let once = (2, 1, 0, 500_000);
        assert_eq!(sums(&store.update()), once);
        store.put("sessions/--p--/a.jsonl", &format!("{HEADER}{}", answer(NOON, 2)));
        assert_eq!(sums(&store.update()), once, "written anew and shorter");
        fs::remove_file(store.dir.path().join("sessions/--p--/a.jsonl")).unwrap();
        fs::remove_file(store.dir.path().join("sessions/--p--/copy.jsonl")).unwrap();
        assert_eq!(sums(&store.update()), once, "deleted");
    }

    /// spidair ended in the middle of the first count: the next start goes on, and shows no half days until it is through.
    #[test]
    fn an_interrupted_first_count_goes_on_and_shows_nothing_half() {
        let store = Store::new();
        store.put("sessions/--p--/a.jsonl", &answer(NOON, 1));
        store.put("sessions/--p--/b.jsonl", &answer(NOON, 2));
        let mut half = Count::default();
        let first = store.dir.path().join("sessions/--p--/a.jsonl");
        half.file(&first, fs::metadata(&first).unwrap().len(), true).unwrap();
        half.write(&store.file()).unwrap();
        assert_eq!(read_days(&store.file()), None);
        assert_eq!(sums(&store.update()), (2, 2, 0, 500_000));
        assert_eq!(sums(&read_days(&store.file()).unwrap()).0, 2);
    }

    #[test]
    fn a_torn_file_is_counted_anew() {
        let store = Store::new();
        store.put("sessions/--p--/a.jsonl", &answer(NOON, 1));
        let whole = store.update();
        let bytes = fs::read(store.file()).unwrap();
        fs::write(store.file(), &bytes[..bytes.len() - 3]).unwrap();
        assert_eq!(store.update(), whole);
        assert_eq!(fs::read(store.file()).unwrap().len(), bytes.len());
    }

    #[test]
    fn a_second_spidair_leaves_the_count_to_the_first() {
        let store = Store::new();
        let held = try_lock_for_write(&store.file()).unwrap();
        assert!(held.is_some());
        let roots = Roots {
            sessions: store.dir.path().join("sessions"),
            own_depth: 2,
            runs: store.dir.path().join("runs"),
        };
        assert_eq!(update(&store.file(), &roots).unwrap(), None);
    }

    #[test]
    fn the_mix_hash_path_and_known_by_are_the_same_everywhere() {
        assert_eq!(mix(0), 16_294_208_416_658_607_535);
        assert_eq!(mix(1), 10_451_216_379_200_822_465);
        assert_eq!(hash_path(Path::new("/a")), 5_628_952_380_635_768_068);
        assert_eq!(hash_path(Path::new("/b")), 3_990_880_633_916_847_190);
        let line = answer(NOON, 10);
        let answer = answer_of(line.as_bytes()).expect("an answer");
        assert_eq!((answer.at_ms, answer.cost), (NOON, 250_000));
        assert_eq!(answer.known_by, 13_963_949_320_973_562_238);
    }

    #[test]
    fn local_day_is_the_local_date_minus_the_first_of_1970_not_their_sum() {
        use time::{Date, Month};
        for ms in [0u64, NOON, NOON + 25 * 60 * 60 * 1000, NOON + 400 * DAY_MS] {
            let at = OffsetDateTime::UNIX_EPOCH + Duration::milliseconds(i64::try_from(ms).unwrap());
            let local = at.to_offset(UtcOffset::local_offset_at(at).unwrap_or(UtcOffset::UTC));
            let epoch = Date::from_calendar_date(1970, Month::January, 1).unwrap();
            let expected = local.date().to_julian_day() - epoch.to_julian_day();
            assert_eq!(local_day(ms), Some(expected), "ms {ms}");
        }
    }

    #[test]
    fn a_timestamp_of_zero_is_no_answer_and_an_escaped_role_is_skipped_by_the_byte_check() {
        let zero = serde_json::json!({
            "type":"message","id":"x","message":{"role":"assistant","content":[],
            "timestamp":0,"usage":{"output":3,"totalTokens":10}}
        })
        .to_string();
        assert!(answer_of(zero.as_bytes()).is_none(), "zero is no time");
        let escaped = answer(NOON, 10).replace("\"role\":\"assistant\"", "\"role\":\"\\u0061ssistant\"");
        assert!(
            answer_of(escaped.as_bytes()).is_none(),
            "the fast byte check leaves out a role written with an escape"
        );
    }

    #[test]
    fn a_line_over_a_megabyte_is_still_read_whole() {
        let store = Store::new();
        let big = format!(
            "{{\"type\":\"message\",\"id\":\"x\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\
             \"text\":\"{}\"}}],\"timestamp\":{NOON},\"usage\":{{\"output\":3,\"totalTokens\":10,\
             \"cost\":{{\"total\":0.25}}}}}}}}\n",
            "x".repeat(1_300_000)
        );
        store.put("sessions/--p--/a.jsonl", &format!("{HEADER}{big}"));
        assert_eq!(
            sums(&store.update()).0,
            1,
            "an answer in a line over LINE_MAX is counted"
        );
    }

    #[test]
    fn a_count_file_needs_the_exact_number_of_stored_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("activity.bin");
        let mut bytes = serde_json::to_vec(&serde_json::json!({
            "version": VERSION,
            "whole": true,
            "days": [],
            "files": 1,
            "answers": 0
        }))
        .unwrap();
        bytes.push(b'\n');
        for n in [111u64, 222u64] {
            bytes.extend_from_slice(&n.to_le_bytes());
        }
        fs::write(&path, &bytes).unwrap();
        let count = Count::read(&path).expect("a whole count with one file");
        assert_eq!(count.files.len(), 1);
        // One number short is not a whole count.
        fs::write(&path, &bytes[..bytes.len() - 8]).unwrap();
        assert!(Count::read(&path).is_none());
    }

    #[test]
    fn a_file_already_read_at_its_size_is_not_read_again() {
        let store = Store::new();
        let name = "sessions/--p--/a.jsonl";
        store.put(name, &answer(NOON, 1));
        let path = store.dir.path().join(name);
        let size = fs::metadata(&path).unwrap().len();
        let mut count = Count::default();
        assert!(count.file(&path, size, true).unwrap(), "the first read takes it");
        assert!(
            !count.file(&path, size, true).unwrap(),
            "the same size since: nothing came"
        );
    }

    #[test]
    fn the_answer_appended_after_a_read_is_written_to_the_file() {
        let store = Store::new();
        let name = "sessions/--p--/a.jsonl";
        let one = answer(NOON, 1);
        store.put(name, &format!("{HEADER}{one}"));
        let first = store.update();
        assert_eq!(sums(&first), (1, 1, 0, 250_000));
        store.put(name, &format!("{HEADER}{one}{}", answer(NOON, 2)));
        let days = store.update();
        assert_eq!(sums(&days), (2, 1, 0, 500_000), "one session, two answers");
        assert_eq!(read_days(&store.file()).unwrap(), days, "and the file keeps them");
    }

    #[cfg(unix)]
    #[test]
    fn an_unchanged_count_file_is_not_written_again() {
        use std::os::unix::fs::MetadataExt as _;
        let store = Store::new();
        store.put("sessions/--p--/a.jsonl", &answer(NOON, 1));
        store.update();
        let before = fs::metadata(store.file()).unwrap().ino();
        store.update();
        let after = fs::metadata(store.file()).unwrap().ino();
        assert_eq!(before, after, "nothing changed, nothing was written");
    }

    #[test]
    fn the_save_schedule_waits_for_a_change_and_five_seconds() {
        assert!(!due_to_save(false, SAVE_EVERY * 2));
        assert!(!due_to_save(true, std::time::Duration::ZERO));
        assert!(!due_to_save(
            true,
            SAVE_EVERY.checked_sub(std::time::Duration::from_millis(1)).unwrap()
        ));
        assert!(due_to_save(true, SAVE_EVERY));
        assert!(due_to_save(true, SAVE_EVERY * 2));
    }

    #[test]
    fn a_read_starts_where_it_was_left_or_at_zero() {
        assert_eq!(read_start(None, 100), 0, "a new file");
        assert_eq!(read_start(Some(40), 100), 40, "grew: from where it was left");
        assert_eq!(read_start(Some(100), 100), 0, "the same size is never asked");
        assert_eq!(read_start(Some(120), 100), 0, "shrank: from its start");
    }

    #[test]
    fn a_half_written_line_stops_the_read_under_the_line_limit() {
        assert!(line_is_half(10, false), "no line end under the limit");
        assert!(!line_is_half(10, true), "a line end ends the line");
        assert!(
            !line_is_half(LINE_MAX, false),
            "a chunk at the line limit is read on, not taken for half a line"
        );
        assert!(line_is_half(LINE_MAX - 1, false));
    }

    #[test]
    fn the_stored_offset_keeps_the_begun_bit_and_nothing_else_changes() {
        assert_eq!(stored_offset(5, false), 5);
        assert_eq!(stored_offset(5, true), 5 | BEGUN);
        assert_eq!(stored_offset(0, true), BEGUN);
        // Even an offset that already has the bit keeps it once (not flipped off).
        assert_eq!(stored_offset(BEGUN | 5, true), BEGUN | 5);
    }
}
