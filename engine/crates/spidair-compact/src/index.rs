//! Search index over a session JSONL for recall (VCC-COMPACTION.md, proposal 3).
//!
//! `#N` is the entry's place among the session's message entries (see [`counted_entry`]): the numbering Node's
//! pi-vcc extension writes into its compaction summaries, so a summary cites the same entry in both engines. The
//! index (term -> postings, document lengths, line offsets) is kept next to the session as `<session file
//! name>.recall` and catches up by reading only the bytes appended since it was built. Terms are lowercase words of
//! the entry text plus field terms (`path:`, `cmd:`, `tool:`, `role:`); search ranks with BM25.
//!
//! On-disk format: `SPRECAL3`, then varints (covered bytes, header fingerprint, line offset deltas, ref line deltas,
//! document line deltas, document lengths, and per term its key, df, last document and posting bytes), then an
//! FNV-1a checksum of everything after the magic. Postings are varint pairs (document delta, term frequency).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::Value;

const MAGIC: &[u8; 8] = b"SPRECAL3";
/// Text indexed per entry.
const TEXT_CAP: usize = 8 * 1024;
/// Longest rendered entry.
const ENTRY_CAP: usize = 50 * 1024;
const SNIPPET_CHARS: usize = 200;
/// `refresh` saves once this many bytes were indexed since the last save.
const SAVE_EVERY: u64 = 1 << 20;
/// The recall tool's own calls and results are not indexed: a repeated query would find itself. Node's names for it
/// count too (`isRecallTool`): a session compacted there tells the model to call `vcc_recall` (pi-tuck's rename:
/// `tuck_recall`), which the engine serves as `recall`.
const RECALL_TOOLS: [&str; 3] = ["recall", "vcc_recall", "tuck_recall"];
const HEADER_SCAN: usize = 64 * 1024;
const SESSION_TAG: &[u8] = b"\"type\":\"session\"";
/// How far after a tool call its results are looked for.
const PAIRED_SCAN: usize = 64;
const K1: f32 = 1.2;
const B: f32 = 0.75;
const STOPWORDS: &str = "about above after again all also am an and any are as at be been before being below \
    between both but by can could did do does during each few for from further had has have he her here his how if \
    in into is it its just may me might more most my no nor not of off on once only or other our out over own same \
    shall she should so some such than that the then there these they this those through to too under very was we \
    were what when where which who whom why will with would you your";
static STOPWORD_SET: LazyLock<HashSet<&str>> = LazyLock::new(|| STOPWORDS.split_whitespace().collect());

/// A search hit in the session.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// 0-based `#N` ref of the entry; `None` for an entry outside the ref space (a compaction summary, a custom
    /// message), which search finds but `expand` cannot open.
    pub n: Option<u64>,
    /// Relevance score, higher is better.
    pub score: f32,
    /// Short excerpt around the match.
    pub snippet: String,
}

#[derive(Debug, Default)]
struct Postings {
    df: u32,
    /// Last document + 1 (0: none), the base of the next delta.
    last: u32,
    bytes: Vec<u8>,
}

/// Searchable view of one session JSONL.
#[derive(Debug, Default)]
pub struct RecallIndex {
    session: PathBuf,
    /// Bytes of complete lines indexed.
    covered: u64,
    /// Fingerprint of the session header line.
    header: u64,
    /// `covered` at the last save.
    saved: u64,
    /// Start offset of each complete line.
    lines: Vec<u64>,
    /// Line of each `#N` ref, in file order (increasing).
    refs: Vec<u64>,
    /// Line number of each document.
    docs: Vec<u64>,
    /// Word count of each document.
    lens: Vec<u64>,
    total_len: u64,
    terms: HashMap<Box<str>, Postings>,
}

/// Whether a session JSONL entry carries a `#N` ref: a persisted message entry.
///
/// Node's pi-vcc counts exactly these (`isCountedMessageEntry` of `buildGlobalIndexById`), in session-file order,
/// across compaction windows and abandoned branches; custom messages, compaction summaries and the session's own
/// records take no number. Summaries already on disk cite those numbers, so both engines must count the same
/// entries for `#N` to mean one entry.
pub fn counted_entry(entry: &Value) -> bool {
    entry["type"] == "message" && !entry["message"].is_null()
}

/// An entry as text: for the index (capped, tool arguments as their strings, field terms) or for the model
/// (`full`: tool calls as `name(args)`).
#[derive(Default)]
struct Doc {
    full: bool,
    label: String,
    text: String,
    fields: Vec<String>,
}

impl RecallIndex {
    /// Opens the index of the session file at `session` (`<name>.recall` next to it), catches it up with the lines
    /// appended since and saves it; builds it from scratch when it does not match the session.
    pub fn open(session: &Path) -> io::Result<Self> {
        let saved = fs::read(index_path(session)).ok().and_then(|b| Self::decode(&b));
        let mut index = saved.unwrap_or_default();
        session.clone_into(&mut index.session);
        index.saved = index.covered;
        index.sync(1)?;
        Ok(index)
    }

    /// Indexes the lines appended since the last call (rebuilds when the session was replaced or shrank).
    pub fn refresh(&mut self) -> io::Result<()> {
        self.sync(SAVE_EVERY)
    }

    /// Catches up and saves when at least `every` bytes changed since the last save.
    fn sync(&mut self, every: u64) -> io::Result<()> {
        self.catch_up()?;
        if self.covered.abs_diff(self.saved) >= every {
            // A read-only directory only costs the next open a rebuild.
            let _ = self.save();
        }
        Ok(())
    }

    /// Number of `#N` refs in the session (the `#N` space is `#0..#ref_count - 1`).
    pub fn ref_count(&self) -> u64 {
        self.refs.len() as u64
    }

    /// Line of `#n`, `None` when the session has no such ref.
    fn line_of(&self, n: u64) -> Option<u64> {
        usize::try_from(n).ok().and_then(|i| self.refs.get(i)).copied()
    }

    /// `#N` ref of `line`, `None` for a line outside the ref space.
    fn ref_of(&self, line: u64) -> Option<u64> {
        let at = self.refs.partition_point(|&l| l < line);
        (self.refs.get(at) == Some(&line)).then_some(at as u64)
    }

    fn catch_up(&mut self) -> io::Result<()> {
        let mut file = File::open(&self.session)?;
        let header = fingerprint(&mut file)?;
        if file.metadata()?.len() < self.covered || header != self.header {
            let session = std::mem::take(&mut self.session);
            *self = Self::default();
            (self.session, self.header) = (session, header);
        }
        file.seek(SeekFrom::Start(self.covered))?;
        let mut reader = BufReader::with_capacity(1 << 20, file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = reader.read_until(b'\n', &mut line)?;
            if read == 0 || line.last() != Some(&b'\n') {
                return Ok(());
            }
            self.lines.push(self.covered);
            self.covered += read as u64;
            self.add(self.lines.len() as u64 - 1, &line);
        }
    }

    /// Whether a line that does not parse as a whole `Value` is a message entry, read as the session index's light head
    /// reads it: its type is `message` and it has a non-null `message` field.
    fn light_counts(bytes: &[u8]) -> bool {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return false;
        };
        let text = text.trim_start();
        text.starts_with("{\"type\":\"message\",")
            && text.contains(",\"message\":")
            && !text.contains("\"message\":null")
    }

    /// Adds line `line` (its number) to the ref space and, when it has content, to the index.
    fn add(&mut self, line: u64, bytes: &[u8]) {
        let mended = spidair_types::mend_surrogates(bytes);
        let Some(v) = serde_json::from_slice(&mended).ok() else {
            // The session index counts an entry by its light head (see `spidair_session::index`): a line that still
            // does not parse as JSON must keep the same `#N` space.
            if Self::light_counts(&mended) {
                self.refs.push(line);
            }
            return;
        };
        if counted_entry(&v) {
            self.refs.push(line);
        }
        let Some(doc) = Doc::of(&v, false) else { return };
        let mut terms = Vec::new();
        words(&doc.text, |_, w| terms.push(w.to_owned()));
        let len = terms.len() as u64;
        terms.extend(doc.fields);
        terms.sort_unstable();
        let d = u32::try_from(self.docs.len() + 1).unwrap_or(u32::MAX);
        for run in terms.chunk_by(|a, b| a == b) {
            let p = match self.terms.get_mut(run[0].as_str()) {
                Some(p) => p,
                None => self.terms.entry(run[0].as_str().into()).or_default(),
            };
            put_varint(&mut p.bytes, u64::from(d - p.last));
            put_varint(&mut p.bytes, run.len() as u64);
            (p.df, p.last) = (p.df + 1, d);
        }
        self.docs.push(line);
        self.lens.push(len);
        self.total_len += len;
    }

    /// Best `limit` hits for `query`, best first (newer first on equal score).
    ///
    /// Words are OR-matched and BM25-ranked; `path:`, `cmd:`, `tool:` and `role:` terms filter (every filter must
    /// match, words then only rank the filtered entries).
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let (fields, words) = parse_query(query);
        let mask = (!fields.is_empty()).then(|| self.filter(&fields));
        let allowed = |d: usize| mask.as_ref().is_none_or(|m| m.get(d) == Some(&true));
        let scores = self.bm25(&words, &allowed).into_iter().enumerate();
        let wanted = |&(d, s): &(usize, f32)| s > 0.0 || (mask.is_some() && allowed(d));
        let mut hits: Vec<_> = scores.filter(wanted).collect();
        hits.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
        hits.truncate(limit);
        // The words rank; a field filter is what the entry was found by, so the snippet has to show the path, command,
        // tool or role that matched, not the start of the entry.
        let mut needles = words;
        needles.extend(
            fields
                .iter()
                .filter_map(|f| f.split_once(':').map(|(_, value)| value.to_owned()))
                .filter(|value| !value.is_empty()),
        );
        let hit = |(d, score): (usize, f32)| {
            let line = self.docs[d];
            let doc = self.parsed_line(line).ok().flatten().and_then(|v| Doc::of(&v, false));
            Hit {
                n: self.ref_of(line),
                score,
                snippet: doc.map(|doc| doc.snippet(&needles)).unwrap_or_default(),
            }
        };
        hits.into_iter().map(hit).collect()
    }

    /// BM25 score of each document for `words` (0: no word matches or not `allowed`).
    #[expect(clippy::cast_precision_loss, reason = "scores need no exact counts")]
    fn bm25(&self, words: &[String], allowed: &dyn Fn(usize) -> bool) -> Vec<f32> {
        let mut scores = vec![0f32; self.docs.len()];
        let n = self.docs.len() as f32;
        let avg = (self.total_len as f32 / n.max(1.0)).max(1.0);
        let matches = words.iter().filter_map(|w| self.terms.get(w.as_str())).flat_map(|p| {
            let idf = ((n - p.df as f32 + 0.5) / (p.df as f32 + 0.5) + 1.0).ln();
            postings(&p.bytes).map(move |(d, tf)| (d, idf, tf as f32))
        });
        for (d, idf, tf) in matches.filter(|&(d, ..)| d < self.lens.len() && allowed(d)) {
            scores[d] += idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * self.lens[d] as f32 / avg));
        }
        scores
    }

    /// Documents that have every field term.
    fn filter(&self, fields: &[String]) -> Vec<bool> {
        let mut mask = vec![true; self.docs.len()];
        for f in fields {
            let mut has = vec![false; self.docs.len()];
            let docs = self.terms.get(f.as_str()).into_iter().flat_map(|p| postings(&p.bytes));
            docs.for_each(|(d, _)| has.get_mut(d).into_iter().for_each(|h| *h = true));
            mask.iter_mut().zip(has).for_each(|(m, h)| *m &= h);
        }
        mask
    }

    /// Entry `#n` rendered for the model (role, text, tool calls as `name(args)`, tool results; a compaction as
    /// its summary), capped at 50 KB. `None` when there is no such ref or it has no content (model changes,
    /// extension state).
    pub fn entry(&self, n: u64) -> io::Result<Option<String>> {
        Ok(self.parsed(n)?.and_then(|v| render(&v, ENTRY_CAP)))
    }

    /// Results of the tool calls of entry `#n` that follow it, as (`#N`, rendered text clipped to `cap`).
    pub(crate) fn tool_results(&self, n: u64, cap: usize) -> io::Result<Vec<(u64, String)>> {
        let Some(first) = self.line_of(n) else {
            return Ok(Vec::new());
        };
        let v = self.parsed(n)?.unwrap_or_default();
        let calls = blocks_of(&v["message"]["content"]).filter(|b| b["type"] == "toolCall");
        let mut ids: Vec<&str> = calls.filter_map(|b| b["id"].as_str()).collect();
        let mut out = Vec::new();
        for line in (first + 1..).take(PAIRED_SCAN) {
            let Some(r) = self.parsed_line(line)? else { continue };
            if ids.is_empty() || r["message"]["role"] == "assistant" {
                break;
            }
            // A result outside the ref space (no `#N`) cannot be cited, so it is not shown.
            let pos = ids.iter().position(|id| r["message"]["toolCallId"] == *id);
            let (Some(pos), Some(m)) = (pos, self.ref_of(line)) else {
                continue;
            };
            ids.swap_remove(pos);
            out.extend(render(&r, cap).map(|s| (m, s)));
        }
        Ok(out)
    }

    /// Entry `#n` as JSON; `None` when there is no such ref or it is not JSON.
    fn parsed(&self, n: u64) -> io::Result<Option<Value>> {
        match self.line_of(n) {
            Some(line) => self.parsed_line(line),
            None => Ok(None),
        }
    }

    /// Line `line` (its 0-based number in the file) as JSON; `None` when it is not JSON.
    fn parsed_line(&self, line: u64) -> io::Result<Option<Value>> {
        let at = |line: u64| usize::try_from(line).ok().and_then(|i| self.lines.get(i)).copied();
        let Some(start) = at(line) else { return Ok(None) };
        let mut file = File::open(&self.session)?;
        file.seek(SeekFrom::Start(start))?;
        let (mut buf, len) = (Vec::new(), at(line + 1).unwrap_or(self.covered) - start);
        file.take(len).read_to_end(&mut buf)?;
        Ok(serde_json::from_slice(&spidair_types::mend_surrogates(&buf)).ok())
    }

    fn save(&mut self) -> io::Result<()> {
        let path = index_path(&self.session);
        // A name no other writer uses: two spidairs on one session save the same index.
        let tmp = spidair_types::temp_beside(&path);
        // It holds the words of the conversation: who may not read the session may not read them here.
        io::Write::write_all(&mut spidair_types::create_like(&tmp, &self.session)?, &self.encode())?;
        fs::rename(&tmp, &path)?;
        self.saved = self.covered;
        Ok(())
    }

    fn encode(&self) -> Vec<u8> {
        let mut b = Vec::new();
        put_varint(&mut b, self.covered);
        put_varint(&mut b, self.header);
        for seq in [
            deltas(&self.lines),
            deltas(&self.refs),
            deltas(&self.docs),
            self.lens.clone(),
        ] {
            put_varint(&mut b, seq.len() as u64);
            for x in seq {
                put_varint(&mut b, x);
            }
        }
        put_varint(&mut b, self.terms.len() as u64);
        for (key, p) in &self.terms {
            for bytes in [key.as_bytes(), &p.bytes] {
                put_varint(&mut b, bytes.len() as u64);
                b.extend_from_slice(bytes);
            }
            put_varint(&mut b, u64::from(p.df));
            put_varint(&mut b, u64::from(p.last));
        }
        let sum = fnv(&b);
        [MAGIC.as_slice(), &b, &sum.to_le_bytes()].concat()
    }

    fn decode(file: &[u8]) -> Option<Self> {
        let body = file.strip_prefix(MAGIC)?;
        let (body, sum) = body.split_at_checked(body.len().checked_sub(8)?)?;
        if fnv(body).to_le_bytes() != sum {
            return None;
        }
        let (mut r, mut x) = (Reader(body), Self::default());
        (x.covered, x.header) = (r.varint()?, r.varint()?);
        (x.lines, x.refs, x.docs, x.lens) = (r.sums()?, r.sums()?, r.sums()?, r.seq()?);
        x.total_len = x.lens.iter().sum();
        for _ in 0..r.varint()? {
            let (key, bytes) = (std::str::from_utf8(r.bytes()?).ok()?, r.bytes()?.to_vec());
            let (df, last) = (u32::try_from(r.varint()?).ok()?, u32::try_from(r.varint()?).ok()?);
            x.terms.insert(key.into(), Postings { df, last, bytes });
        }
        (x.docs.len() == x.lens.len()).then_some(x)
    }
}

/// The index file of a session file: `abc.jsonl` -> `abc.jsonl.recall` in the same directory.
pub fn index_path(session: &Path) -> PathBuf {
    let mut p = session.as_os_str().to_owned();
    p.push(".recall");
    p.into()
}

/// Hash of the session header line (the first line with `"type":"session"` in the first 64 KB, else line 0) and
/// its offset; 0 while that line is incomplete.
fn fingerprint(file: &mut File) -> io::Result<u64> {
    let mut buf = Vec::new();
    file.by_ref().take(HEADER_SCAN as u64).read_to_end(&mut buf)?;
    let tag = buf.windows(SESSION_TAG.len()).position(|w| w == SESSION_TAG);
    let start = tag
        .and_then(|i| buf[..i].iter().rposition(|&b| b == b'\n'))
        .map_or(0, |i| i + 1);
    let end = buf[start..].iter().position(|&b| b == b'\n').map(|e| start + e + 1);
    let line = match end {
        Some(end) => &buf[start..end],
        None if buf.len() == HEADER_SCAN => &buf,
        None => return Ok(0),
    };
    Ok(fnv(&[&start.to_le_bytes(), line].concat()))
}

fn fnv(bytes: &[u8]) -> u64 {
    let step = |h: u64, &b: &u8| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, step)
}

fn deltas(values: &[u64]) -> Vec<u64> {
    let prev = std::iter::once(&0).chain(values);
    values.iter().zip(prev).map(|(v, p)| v - p).collect()
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v.to_le_bytes()[0] | 0x80);
        v >>= 7;
    }
    out.push(v.to_le_bytes()[0]);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn varint(&mut self) -> Option<u64> {
        let end = self.0.iter().position(|&b| b < 0x80).filter(|&i| i < 10)?;
        let (head, rest) = self.0.split_at(end + 1);
        self.0 = rest;
        Some(head.iter().rev().fold(0, |v, &b| (v << 7) | u64::from(b & 0x7f)))
    }

    /// A length-prefixed sequence of varints.
    fn seq(&mut self) -> Option<Vec<u64>> {
        (0..self.varint()?).map(|_| self.varint()).collect()
    }

    /// A sequence of deltas, summed up.
    fn sums(&mut self) -> Option<Vec<u64>> {
        let add = |sum: &mut u64, d| Some(sum.checked_add(d).inspect(|s| *sum = *s));
        self.seq()?.into_iter().scan(0, add).collect()
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.varint()?).ok()?;
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
}

/// (document, term frequency) pairs of a posting list; stops at a malformed byte.
fn postings(bytes: &[u8]) -> impl Iterator<Item = (usize, u32)> + '_ {
    let mut r = Reader(bytes);
    let mut d = 0u64;
    std::iter::from_fn(move || {
        d += r.varint()?;
        let tf = u32::try_from(r.varint()?).ok()?;
        Some((usize::try_from(d.checked_sub(1)?).ok()?, tf))
    })
}

/// Splits a query into field terms (filters) and words.
fn parse_query(query: &str) -> (Vec<String>, Vec<String>) {
    let (mut fields, mut terms) = (Vec::new(), Vec::new());
    for token in query.split_whitespace() {
        let lower = token.to_lowercase();
        match lower.split_once(':') {
            Some(("path", p)) => fields.push(format!("path:{}", norm_path(p))),
            Some(("cmd" | "tool" | "role", _)) => fields.push(lower),
            _ => words(token, |_, w| terms.push(w.to_owned())),
        }
    }
    terms.sort_unstable();
    terms.dedup();
    (fields, terms)
}

/// Calls `f(byte offset, word)` for each lowercase word (letters, digits, `_`; also the parts of a `snake_case`
/// word) that is not a stopword, a single letter, longer than 32 bytes or a number longer than 6 digits.
fn words(text: &str, mut f: impl FnMut(usize, &str)) {
    let keep = |w: &str| {
        let number = w.len() > 6 && w.bytes().all(|b| b.is_ascii_digit());
        (2..=32).contains(&w.len()) && !number && !STOPWORD_SET.contains(w)
    };
    let (mut word, mut start) = (String::new(), 0);
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        if c.is_alphanumeric() || c == '_' {
            start = if word.is_empty() { i } else { start };
            word.extend(c.to_lowercase());
        } else if !word.is_empty() {
            let parts = word.contains('_').then(|| word.split('_')).into_iter().flatten();
            for w in std::iter::once(word.as_str()).chain(parts).filter(|w| keep(w)) {
                f(start, w);
            }
            word.clear();
        }
    }
}

fn norm_path(p: &str) -> String {
    let p = p.replace('\\', "/").to_lowercase();
    let p = p.trim_end_matches('/');
    p.strip_prefix("./").unwrap_or(p).to_owned()
}

impl Doc {
    /// The entry `v` as a document; `None` for entries without content (and recall's own in the index).
    fn of(v: &Value, full: bool) -> Option<Self> {
        let mut d = Self {
            full,
            ..Self::default()
        };
        match v["type"].as_str()? {
            "message" => d.message(&v["message"])?,
            kind @ ("compaction" | "branch_summary") => {
                d.label = kind.into();
                d.field("role", "compaction");
                d.push(v["summary"].as_str()?);
            }
            "custom_message" => {
                d.label = format!("custom {}", v["customType"].as_str().unwrap_or_default());
                d.field("role", "custom");
                d.push(&content_text(&v["content"]));
            }
            _ => return None,
        }
        Some(d)
    }

    fn message(&mut self, m: &Value) -> Option<()> {
        let role = m["role"].as_str()?;
        let name = m["toolName"].as_str().unwrap_or_default();
        self.label = role.into();
        match role {
            "user" | "assistant" | "custom" => {}
            "branchSummary" | "compactionSummary" => self.push(m["summary"].as_str()?),
            "toolResult" if self.full || !is_recall_tool(name) => {
                self.label = format!("toolResult {name}{}", if m["isError"] == true { " error" } else { "" });
                self.field("tool", name);
            }
            "bashExecution" => {
                let cmd = m["command"].as_str().unwrap_or_default();
                self.label = "bash".into();
                self.commands(cmd);
                self.push(&format!("$ {cmd}"));
                self.push(m["output"].as_str().unwrap_or_default());
            }
            _ => return None,
        }
        self.field("role", if role == "bashExecution" { "bash" } else { role });
        self.push(&content_text(&m["content"]));
        for call in blocks_of(&m["content"]).filter(|b| b["type"] == "toolCall") {
            let (name, args) = (call["name"].as_str().unwrap_or_default(), &call["arguments"]);
            if self.full {
                self.push(&format!("{name}({args})"));
            } else if !is_recall_tool(name) {
                self.tool_call(name, args);
            }
        }
        Some(())
    }

    fn push(&mut self, s: &str) {
        let room = TEXT_CAP.saturating_sub(self.text.len());
        let room = if self.full { usize::MAX } else { room };
        if room > 0 && !s.is_empty() {
            self.text.push_str(clip(s, room));
            self.text.push('\n');
        }
    }

    fn field(&mut self, name: &str, value: &str) {
        if !value.is_empty() {
            self.fields.push(format!("{name}:{}", value.to_lowercase()));
        }
    }

    /// `path:` terms for the path and each of its trailing component suffixes (`src/x.rs`, `x.rs`).
    fn path(&mut self, path: &str) {
        let p = norm_path(path);
        self.fields.push(format!("path:{p}"));
        for (i, _) in p.rmatch_indices('/').take(8) {
            self.fields.push(format!("path:{}", &p[i + 1..]));
        }
    }

    /// `cmd:` terms: the program of each `&&`, `||`, `;` or `|` segment of a shell command.
    fn commands(&mut self, command: &str) {
        for seg in command.split(['&', '|', ';', '\n', '(']) {
            let prog = seg.split_whitespace().find(|w| !w.contains('=')).unwrap_or_default();
            let prog = prog.rsplit('/').next().unwrap_or_default();
            if prog.chars().next().is_some_and(char::is_alphanumeric) {
                self.field("cmd", prog);
            }
        }
    }

    /// A tool call: its name, string arguments, paths and commands.
    fn tool_call(&mut self, name: &str, args: &Value) {
        self.field("tool", name);
        self.push(name);
        for key in ["path", "file_path", "filePath", "file", "paths", "filename"] {
            let list = args[key]
                .as_array()
                .map_or(std::slice::from_ref(&args[key]), Vec::as_slice);
            list.iter().filter_map(Value::as_str).for_each(|p| self.path(p));
        }
        self.commands(args["command"].as_str().unwrap_or_default());
        self.strings(args);
    }

    fn strings(&mut self, v: &Value) {
        match v {
            Value::String(s) => self.push(s),
            Value::Array(a) => a.iter().for_each(|x| self.strings(x)),
            Value::Object(o) => o.values().for_each(|x| self.strings(x)),
            _ => {}
        }
    }

    /// `[label] ...text...` around the first of `needles` (the start when none matches).
    fn snippet(&self, needles: &[String]) -> String {
        let at = first_at(&self.text, needles);
        let mut before = self.text[..at.unwrap_or(0)].char_indices().rev();
        let start = before.nth(SNIPPET_CHARS / 3).map_or(0, |(i, _)| i);
        let text: String = self.text[start..].chars().take(SNIPPET_CHARS).collect();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        format!("[{}] {}{text}", self.label, if start > 0 { "…" } else { "" })
    }
}

/// True when `name` is the recall tool's: the engine's own, or Node's name for it (see [`RECALL_TOOLS`]).
fn is_recall_tool(name: &str) -> bool {
    RECALL_TOOLS.contains(&name)
}

/// Text of a string content or of its text blocks.
fn content_text(content: &Value) -> String {
    let blocks = blocks_of(content).filter(|b| b["type"] == "text");
    let texts: Vec<_> = blocks.filter_map(|b| b["text"].as_str()).collect();
    content.as_str().map_or_else(|| texts.join("\n"), str::to_owned)
}

/// Content blocks (a string content has none).
fn blocks_of(content: &Value) -> impl Iterator<Item = &Value> {
    content.as_array().into_iter().flatten()
}

/// An entry as the model reads it, clipped to `cap` bytes; `None` for entries without content.
fn render(v: &Value, cap: usize) -> Option<String> {
    let d = Doc::of(v, true)?;
    Some(clip_marked(format!("[{}] {}", d.label, d.text.trim()), cap))
}

/// The byte offset in `text` of the first occurrence of any of `needles`, compared lowercased: a query word, or the
/// value of a `path:`, `cmd:`, `tool:` or `role:` filter.
fn first_at(text: &str, needles: &[String]) -> Option<usize> {
    let lower = text.to_lowercase();
    let found = needles.iter().filter_map(|needle| lower.find(needle.as_str())).min()?;
    // A lowercase form can be longer than the original character, so walk the original chars, summing the lengths of
    // their lowercase forms, to the one that holds the hit.
    let mut folded = 0;
    for (at, c) in text.char_indices() {
        if folded >= found {
            return Some(at);
        }
        folded += c.to_lowercase().map(char::len_utf8).sum::<usize>();
    }
    Some(text.len())
}

/// The longest prefix of `s` of at most `max` bytes that ends on a char boundary.
fn clip(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `s` clipped to `max` bytes with a note saying so.
pub(crate) fn clip_marked(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    format!("{}\n...[clipped at {max} of {} bytes]", clip(&s, max), s.len())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write;

    use serde_json::json;

    use super::*;

    /// A fresh directory for one test.
    pub(crate) fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("spidair-recall-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Lines joined as JSONL (each ends with a newline).
    pub(crate) fn jsonl(lines: &[String]) -> String {
        lines.iter().flat_map(|l| [l.as_str(), "\n"]).collect()
    }

    pub(crate) fn header(id: &str) -> String {
        json!({"type": "session", "version": 3, "id": id, "cwd": "/repo"}).to_string()
    }

    pub(crate) fn msg(message: &Value) -> String {
        json!({"type": "message", "id": "x", "parentId": null, "message": message}).to_string()
    }

    pub(crate) fn user(text: &str) -> String {
        msg(&json!({"role": "user", "content": text, "timestamp": 1}))
    }

    pub(crate) fn call(id: &str, name: &str, args: &Value) -> String {
        let content = json!([{"type": "text", "text": "checking"}, {"type": "toolCall", "id": id, "name": name, "arguments": args}]);
        msg(&json!({"role": "assistant", "content": content, "timestamp": 1}))
    }

    pub(crate) fn result(id: &str, name: &str, text: &str) -> String {
        let content = json!([{"type": "text", "text": text}]);
        msg(&json!({"role": "toolResult", "toolCallId": id, "toolName": name, "content": content, "isError": false}))
    }

    /// A session: line 0 is the header, line 1 a user message (`#0`), line 2 a read call (`#1`), line 3 its result
    /// (`#2`), line 4 a bash call (`#3`), line 5 its result (`#4`), line 6 a compaction, line 7 a model change,
    /// line 8 a custom message, line 9 a bash execution (`#5`): only the message entries take a `#N` ref.
    pub(crate) fn sample(dir: &Path) -> PathBuf {
        let lines = [
            header("s1"),
            user("We decided to use haiku for the subagents, always"),
            call("c1", "read", &json!({"path": "/repo/src/x.rs"})),
            result("c1", "read", "fn main() { println!(\"walrus\"); }"),
            call(
                "c2",
                "bash",
                &json!({"command": "cd /repo && cargo test -p foo | tail"}),
            ),
            result("c2", "bash", "test result: ok. 12 passed"),
            json!({"type": "compaction", "summary": "Earlier: tuned the flamingo cache", "id": "k"}).to_string(),
            json!({"type": "model_change", "id": "m", "model": "x"}).to_string(),
            json!({"type": "custom_message", "customType": "note", "content": "remember the pelican"}).to_string(),
            msg(&json!({"role": "bashExecution", "command": "git status", "output": "clean tree", "timestamp": 1})),
        ];
        let path = dir.join("s.jsonl");
        fs::write(&path, jsonl(&lines)).unwrap();
        path
    }

    fn append(path: &Path, text: &str) {
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    /// The `#N` refs of the hits, best first (`None` for an entry outside the ref space).
    fn ns(index: &RecallIndex, q: &str) -> Vec<Option<u64>> {
        index.search(q, 10).iter().map(|h| h.n).collect()
    }

    /// The index holds the words of the conversation: a private session has a private index, also when an open one was there.
    #[cfg(unix)]
    #[test]
    fn the_index_is_open_to_those_who_may_read_the_session() {
        use std::os::unix::fs::PermissionsExt as _;
        let path = sample(&temp_dir("mode"));
        let index = index_path(&path);
        for bits in [0o644, 0o600, 0o640] {
            fs::set_permissions(&path, fs::Permissions::from_mode(bits)).unwrap();
            append(&path, &format!("{}\n", user(&format!("one more {bits}"))));
            drop(RecallIndex::open(&path).unwrap());
            assert_eq!(fs::metadata(&index).unwrap().permissions().mode() & 0o777, bits);
        }
    }

    #[test]
    fn builds_searches_and_saves() {
        let dir = temp_dir("build");
        let path = sample(&dir);
        let index = RecallIndex::open(&path).unwrap();
        assert!(dir.join("s.jsonl.recall").exists());
        // Ten lines, six of them message entries: the `#N` space is Node pi-vcc's, not the line number.
        assert_eq!(index.ref_count(), 6);
        let hits = index.search("Haiku subagents", 5);
        assert_eq!(hits[0].n, Some(0));
        assert!(
            hits[0].snippet.starts_with("[user] ") && hits[0].snippet.contains("haiku"),
            "{hits:?}"
        );
        assert_eq!(ns(&index, "walrus"), [Some(2)]);
        assert_eq!(ns(&index, "passed"), [Some(4)]);
        assert_eq!(ns(&index, "flamingo"), [None], "a compaction summary has no ref");
        assert_eq!(ns(&index, "pelican"), [None], "a custom message has no ref");
        assert_eq!(ns(&index, "clean"), [Some(5)]);
        assert_eq!(ns(&index, "the and of"), Vec::<Option<u64>>::new(), "stopwords only");
        assert_eq!(ns(&index, "zebra"), Vec::<Option<u64>>::new());
        assert_eq!(index.search("walrus", 0), []);
    }

    #[test]
    fn field_filters_narrow_and_words_rank() {
        let dir = temp_dir("fields");
        let path = sample(&dir);
        let index = RecallIndex::open(&path).unwrap();
        for q in ["path:src/x.rs", "path:x.rs", "path:/repo/src/x.rs", "PATH:./src/x.rs"] {
            assert_eq!(ns(&index, q), [Some(1)], "{q}");
        }
        assert_eq!(ns(&index, "tool:read"), [Some(2), Some(1)]);
        assert_eq!(ns(&index, "tool:read role:assistant"), [Some(1)]);
        assert_eq!(ns(&index, "cmd:cargo"), [Some(3)]);
        assert_eq!(ns(&index, "cmd:cd"), [Some(3)]);
        assert_eq!(ns(&index, "cmd:git"), [Some(5)]);
        assert_eq!(ns(&index, "role:bash"), [Some(5)]);
        assert_eq!(ns(&index, "role:compaction"), [None]);
        assert_eq!(ns(&index, "role:user"), [Some(0)]);
        assert_eq!(ns(&index, "path:nope.rs"), Vec::<Option<u64>>::new());
        // Words rank inside the filter; filtered entries without the word still follow.
        assert_eq!(ns(&index, "tool:bash passed"), [Some(4), Some(3)]);
        assert_eq!(ns(&index, "role:toolresult walrus"), [Some(2), Some(4)]);
    }

    #[test]
    fn a_field_match_snippets_the_matching_part_not_the_start() {
        let dir = temp_dir("snippet-field");
        let path = dir.join("s.jsonl");
        // A long assistant message, then the calls the filters find: the matching text sits far past the entry's start.
        let preamble = format!(
            "FIRSTMARK {}",
            "we talked at length about unrelated things. ".repeat(14)
        );
        let lines = [
            header("f"),
            msg(&json!({
                "role": "assistant",
                "content": [
                    {"type": "text", "text": preamble},
                    {"type": "toolCall", "id": "c1", "name": "read", "arguments": {"path": "/repo/src/deep/needle.rs"}},
                ],
                "timestamp": 1
            })),
            msg(&json!({
                "role": "assistant",
                "content": [
                    {"type": "text", "text": preamble},
                    {"type": "toolCall", "id": "c2", "name": "bash", "arguments": {"command": "cd /repo && cargo test -p foo"}},
                ],
                "timestamp": 1
            })),
        ];
        fs::write(&path, jsonl(&lines)).unwrap();
        let index = RecallIndex::open(&path).unwrap();
        let snippet = |q: &str| {
            index
                .search(q, 1)
                .first()
                .map(|h| h.snippet.clone())
                .unwrap_or_default()
        };
        // A path filter is what found the entry: the window shows the path, not the beginning of the message.
        let path_hit = snippet("path:deep/needle.rs");
        assert!(
            path_hit.starts_with("[assistant] …") && path_hit.contains("deep/needle.rs"),
            "{path_hit}"
        );
        assert!(
            !path_hit.contains("FIRSTMARK"),
            "the window left the start of the entry: {path_hit}"
        );
        // So does a command filter.
        let cmd_hit = snippet("cmd:cargo");
        assert!(
            cmd_hit.starts_with("[assistant] …") && cmd_hit.contains("cargo test -p foo"),
            "{cmd_hit}"
        );
        // A word query keeps centring on the word.
        assert!(snippet("unrelated").contains("unrelated"));
    }

    #[test]
    fn newer_wins_ties() {
        let dir = temp_dir("ties");
        let path = dir.join("s.jsonl");
        fs::write(
            &path,
            jsonl(&[header("t"), user("same words here"), user("same words here")]),
        )
        .unwrap();
        let index = RecallIndex::open(&path).unwrap();
        assert_eq!(ns(&index, "words"), [Some(1), Some(0)]);
    }

    #[test]
    fn catch_up_parses_only_the_tail() {
        let dir = temp_dir("tail");
        let path = sample(&dir);
        drop(RecallIndex::open(&path).unwrap());
        // Same-length edit of an indexed line: an index that re-parsed it would lose "walrus".
        let text = fs::read_to_string(&path).unwrap().replace("walrus", "badger");
        fs::write(&path, text).unwrap();
        append(&path, &format!("{}\n", user("a new ocelot appears")));
        let mut index = RecallIndex::open(&path).unwrap();
        assert_eq!(ns(&index, "walrus"), [Some(2)]);
        assert_eq!(ns(&index, "badger"), Vec::<Option<u64>>::new());
        assert_eq!(ns(&index, "ocelot"), [Some(6)]);
        append(&path, &format!("{}\n", user("then a lynx")));
        index.refresh().unwrap();
        assert_eq!(ns(&index, "lynx"), [Some(7)]);
        // The saved index covers what open saw; refresh saves only after 1 MiB.
        let saved = RecallIndex::decode(&fs::read(dir.join("s.jsonl.recall")).unwrap()).unwrap();
        assert_eq!(saved.ref_count(), 7);
        append(&path, &format!("{}\n", user(&"capybara ".repeat(150_000))));
        index.refresh().unwrap();
        let saved = RecallIndex::decode(&fs::read(dir.join("s.jsonl.recall")).unwrap()).unwrap();
        assert_eq!(saved.ref_count(), 9);
        assert_eq!(saved.search("capybara", 1)[0].n, Some(8));
    }

    #[test]
    fn rebuilds_when_replaced_or_shrunk() {
        let dir = temp_dir("rebuild");
        let path = sample(&dir);
        let mut index = RecallIndex::open(&path).unwrap();
        let other = [
            header("s2"),
            user("a different heron session"),
            user("more"),
            user("more"),
            user("more"),
        ];
        fs::write(&path, format!("{}{}\n", jsonl(&other), "x".repeat(2000))).unwrap();
        index.refresh().unwrap();
        assert_eq!(ns(&index, "walrus"), Vec::<Option<u64>>::new());
        assert_eq!(ns(&index, "heron"), [Some(0)]);
        fs::write(&path, jsonl(&[header("s2"), user("only an egret")])).unwrap();
        let index = RecallIndex::open(&path).unwrap();
        assert_eq!((ns(&index, "heron"), ns(&index, "egret")), (vec![], vec![Some(0)]));
        assert_eq!(index.entry(3).unwrap(), None);
    }

    #[test]
    fn partial_last_line_waits_for_its_newline() {
        let dir = temp_dir("partial");
        let path = sample(&dir);
        let line = user("half written marmot");
        append(&path, &line[..20]);
        let mut index = RecallIndex::open(&path).unwrap();
        assert_eq!(index.ref_count(), 6);
        assert_eq!(index.entry(6).unwrap(), None);
        append(&path, &format!("{}\n", &line[20..]));
        index.refresh().unwrap();
        assert_eq!(ns(&index, "marmot"), [Some(6)]);
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let dir = temp_dir("malformed");
        let path = dir.join("s.jsonl");
        let mut bytes = format!("{}\n{{not json\n[1,2]\n", header("m")).into_bytes();
        bytes.extend_from_slice(
            b"{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"bad \xff byte\"}}\n",
        );
        let odd = [
            msg(&json!({"content": "no role"})),
            msg(&json!({"role": "user", "content": [{"type": "image"}, 7]})),
            call("c", "bash", &json!({"command": 42})),
            call(
                "c",
                "bash",
                &json!({"command": {"nested": ["quokka"]}, "path": 3, "paths": ["a/b.rs", 1]}),
            ),
            call("c", "bash", &json!("just a string")),
            json!({"type": "compaction"}).to_string(),
            user("still found: wombat"),
        ];
        bytes.extend_from_slice(jsonl(&odd).as_bytes());
        fs::write(&path, bytes).unwrap();
        let index = RecallIndex::open(&path).unwrap();
        // The malformed lines and the compaction take no ref; the messages keep their place in pi-vcc's numbering.
        assert_eq!(index.ref_count(), 6);
        assert_eq!(ns(&index, "wombat"), [Some(5)]);
        assert_eq!(ns(&index, "quokka"), [Some(3)]);
        assert_eq!(ns(&index, "path:b.rs"), [Some(3)]);
        // A message entry that renders nothing still occupies its ref; past the last ref there is no entry at all.
        assert_eq!(index.entry(0).unwrap(), None);
        assert_eq!(index.entry(6).unwrap(), None);
        assert!(index.entry(2).unwrap().unwrap().contains("bash({\"command\":42})"));
    }

    #[test]
    fn corrupt_index_is_rebuilt() {
        let dir = temp_dir("corrupt");
        let path = sample(&dir);
        let idx = dir.join("s.jsonl.recall");
        drop(RecallIndex::open(&path).unwrap());
        let good = fs::read(&idx).unwrap();
        assert!(RecallIndex::decode(&good).is_some());
        assert!(RecallIndex::decode(&good[..good.len() - 1]).is_none());
        let mut flipped = good.clone();
        flipped[12] ^= 1;
        assert!(RecallIndex::decode(&flipped).is_none());
        assert!(RecallIndex::decode(b"SPRECAL1").is_none());
        fs::write(&idx, b"garbage").unwrap();
        assert_eq!(ns(&RecallIndex::open(&path).unwrap(), "walrus"), [Some(2)]);
        assert_eq!(fs::read(&idx).unwrap().len(), good.len());
    }

    #[test]
    fn entries_render_for_the_model() {
        let dir = temp_dir("render");
        let path = sample(&dir);
        let index = RecallIndex::open(&path).unwrap();
        let e = |n| index.entry(n).unwrap();
        assert_eq!(
            e(0).unwrap(),
            "[user] We decided to use haiku for the subagents, always"
        );
        assert_eq!(
            e(1).unwrap(),
            "[assistant] checking\nread({\"path\":\"/repo/src/x.rs\"})"
        );
        assert_eq!(e(4).unwrap(), "[toolResult bash] test result: ok. 12 passed");
        assert_eq!(e(5).unwrap(), "[bash] $ git status\nclean tree");
        // The compaction and the custom message take no ref: nothing past #5 can name them.
        assert_eq!((e(6), e(7), e(99)), (None, None, None));
        assert_eq!(index.tool_results(3, 100).unwrap(), [(4, e(4).unwrap())]);
        assert_eq!(index.tool_results(0, 100).unwrap(), []);
    }

    #[test]
    fn long_entries_are_capped() {
        let dir = temp_dir("cap");
        let path = dir.join("s.jsonl");
        let err =
            msg(&json!({"role": "toolResult", "toolName": "bash", "isError": true, "content": "é".repeat(40_000)}));
        let summary = msg(&json!({"role": "compactionSummary", "summary": "seal summary"}));
        fs::write(&path, jsonl(&[header("c"), err, summary])).unwrap();
        let index = RecallIndex::open(&path).unwrap();
        let text = index.entry(0).unwrap().unwrap();
        assert!(text.starts_with("[toolResult bash error] éé"));
        assert!(
            text.len() < ENTRY_CAP + 100 && text.ends_with("[clipped at 51200 of 80024 bytes]"),
            "{}",
            text.len()
        );
        assert_eq!(index.entry(1).unwrap().unwrap(), "[compactionSummary] seal summary");
        assert_eq!(ns(&index, "seal"), [Some(1)]);
        assert_eq!(clip("aé", 2), "a");
    }

    #[test]
    fn header_fingerprint_skips_an_omp_title_line() {
        let dir = temp_dir("omp");
        let path = dir.join("s.jsonl");
        let title = |t: &str| json!({"type": "title", "title": t, "pad": "    "}).to_string();
        fs::write(&path, jsonl(&[title("aaaa"), header("o"), user("first gecko")])).unwrap();
        let mut index = RecallIndex::open(&path).unwrap();
        let before = fingerprint(&mut File::open(&path).unwrap()).unwrap();
        let text = fs::read_to_string(&path).unwrap().replace("aaaa", "bbbb");
        fs::write(&path, format!("{text}{}\n", user("then a newt"))).unwrap();
        index.refresh().unwrap();
        assert_eq!(
            (ns(&index, "gecko"), ns(&index, "newt")),
            (vec![Some(0)], vec![Some(1)])
        );
        let mut f = File::open(&path).unwrap();
        assert_eq!(fingerprint(&mut f).unwrap(), before, "a new title is not a new session");
        assert_ne!(before, 0);
        fs::write(&path, "x".repeat(HEADER_SCAN + 10)).unwrap();
        assert_ne!(fingerprint(&mut File::open(&path).unwrap()).unwrap(), 0);
        fs::write(&path, "no newline").unwrap();
        assert_eq!(fingerprint(&mut File::open(&path).unwrap()).unwrap(), 0);
    }

    #[test]
    fn tokenizer_keeps_identifiers_and_drops_noise() {
        let mut got = Vec::new();
        words("Spidair_types x the 1234567 123456 Ünïcode a_b", |_, w| {
            got.push(w.to_owned());
        });
        assert_eq!(got, ["spidair_types", "spidair", "types", "123456", "ünïcode", "a_b"]);
        let (fields, terms) = parse_query("path:.\\Src\\X.rs cmd:Cargo words words");
        assert_eq!(fields, ["path:src/x.rs", "cmd:cargo"]);
        assert_eq!(terms, ["words"]);
        assert!(RecallIndex::open(Path::new("/nonexistent/s.jsonl")).is_err());
    }

    #[test]
    fn varints_round_trip_across_the_continuation_bit() {
        for v in [0, 127, 128, 300, 16_384, u64::from(u32::MAX)] {
            let mut out = Vec::new();
            put_varint(&mut out, v);
            assert_eq!(Reader(&out).varint(), Some(v), "{v}");
        }
        let mut out = Vec::new();
        put_varint(&mut out, 128);
        assert_eq!(out, [0x80, 0x01]);
        let mut max = Vec::new();
        put_varint(&mut max, u64::MAX);
        assert_eq!(Reader(&max).varint(), Some(u64::MAX), "ten bytes is the longest u64");
        let too_long = [vec![0x80; 10], vec![0x01]].concat();
        assert_eq!(Reader(&too_long).varint(), None, "an eleven-byte varint is refused");
    }

    #[test]
    fn recall_calls_and_results_stay_out_of_the_index() {
        assert!(["recall", "vcc_recall", "tuck_recall"].into_iter().all(is_recall_tool));
        assert!(!is_recall_tool("read"));
        let call = msg(
            &json!({"role": "assistant", "content": [{"type": "toolCall", "id": "r", "name": "vcc_recall", "arguments": {"query": "walrus"}}], "timestamp": 1}),
        );
        let call: Value = serde_json::from_str(&call).unwrap();
        let indexed = Doc::of(&call, false).unwrap();
        assert!(
            !indexed.fields.iter().any(|f| f.starts_with("tool:")),
            "{:?}",
            indexed.fields
        );
        assert!(
            !indexed.text.contains("vcc_recall") && !indexed.text.contains("walrus"),
            "a recall call's text is not indexed"
        );
        let result: Value = serde_json::from_str(&result("r", "recall", "walrus")).unwrap();
        assert!(Doc::of(&result, false).is_none(), "a recall result is not indexed");
        assert!(
            render(&result, 1000).unwrap().contains("walrus"),
            "the model still reads it in full"
        );
    }

    #[test]
    #[expect(clippy::cast_precision_loss, reason = "the lengths are small counts")]
    fn bm25_scores_follow_the_okapi_formula_over_the_index_counts() {
        let mut idx = RecallIndex::default();
        idx.add(0, user("alpha beta").as_bytes());
        idx.add(1, user("alpha alpha alpha gamma").as_bytes());
        let (len1, len2) = (idx.lens[0] as f32, idx.lens[1] as f32);
        let avg = f32::midpoint(len1, len2);
        let score = |tf: f32, len: f32, df: f32| {
            let idf = ((2.0 - df + 0.5) / (df + 0.5) + 1.0).ln();
            idf * tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * len / avg))
        };
        let both = idx.bm25(&["alpha".to_owned()], &|_| true);
        assert!((both[0] - score(1.0, len1, 2.0)).abs() < 1e-5, "{both:?}");
        assert!((both[1] - score(3.0, len2, 2.0)).abs() < 1e-5, "{both:?}");
        let beta = idx.bm25(&["beta".to_owned()], &|_| true);
        assert!((beta[0] - score(1.0, len1, 1.0)).abs() < 1e-5, "{beta:?}");
        assert_eq!(beta[1], 0.0, "a document without the word scores nothing");
        let not_allowed = idx.bm25(&["alpha".to_owned()], &|d| d != 1);
        assert_eq!(not_allowed[1], 0.0, "a document the filter refuses scores nothing");
    }

    #[test]
    fn the_index_covers_the_first_eight_kib_of_an_entry() {
        let dir = temp_dir("text-cap");
        let path = dir.join("s.jsonl");
        let inside = format!("{} middle", "x".repeat(5000));
        let past = format!("{} tail", "x".repeat(9000));
        fs::write(&path, jsonl(&[header("s"), user(&inside), user(&past)])).unwrap();
        let idx = RecallIndex::open(&path).unwrap();
        assert_eq!(idx.search("middle", 5).len(), 1, "5000 bytes in is inside the cap");
        assert_eq!(idx.search("tail", 5).len(), 0, "9000 bytes in is past the cap");
    }

    #[test]
    fn only_a_message_entry_with_a_message_takes_a_ref() {
        assert!(counted_entry(&json!({"type": "message", "message": {"role": "user"}})));
        assert!(!counted_entry(&json!({"type": "message", "message": null})));
        assert!(!counted_entry(&json!({"type": "custom", "message": "saved"})));
    }

    #[test]
    fn a_session_replaced_behind_a_long_title_line_is_read_anew() {
        let dir = temp_dir("long-title");
        let path = dir.join("s.jsonl");
        let title = json!({"type": "title", "title": "t".repeat(2000)}).to_string();
        fs::write(&path, jsonl(&[title.clone(), header("one"), user("first gecko")])).unwrap();
        let mut index = RecallIndex::open(&path).unwrap();
        let other = [
            title,
            header("two"),
            user("a grey heron stands here"),
            user("and waits"),
        ];
        fs::write(&path, jsonl(&other)).unwrap();
        index.refresh().unwrap();
        assert_eq!((ns(&index, "gecko"), ns(&index, "heron")), (vec![], vec![Some(0)]));
    }

    #[test]
    fn refresh_reads_an_unchanged_session_no_further_and_a_shortened_one_anew() {
        let dir = temp_dir("refresh-length");
        let path = sample(&dir);
        let mut index = RecallIndex::open(&path).unwrap();
        // Same length: nothing was appended, so the indexed lines are not parsed again.
        let text = fs::read_to_string(&path).unwrap().replace("walrus", "badger");
        fs::write(&path, &text).unwrap();
        index.refresh().unwrap();
        assert_eq!(ns(&index, "walrus"), [Some(2)]);
        // Shorter, under the same header: what was cut off is gone.
        let first_two: Vec<String> = text.lines().take(2).map(str::to_owned).collect();
        fs::write(&path, jsonl(&first_two)).unwrap();
        index.refresh().unwrap();
        assert_eq!((index.ref_count(), ns(&index, "walrus")), (1, vec![]));
    }

    #[test]
    fn a_session_that_starts_with_a_blank_line_is_still_indexed() {
        let dir = temp_dir("blank-first");
        let path = dir.join("s.jsonl");
        fs::write(&path, format!("\n{}\n", user("a lone ibis"))).unwrap();
        assert_eq!(ns(&RecallIndex::open(&path).unwrap(), "ibis"), [Some(0)]);
    }

    #[test]
    fn a_saved_index_that_names_an_entry_it_does_not_have_is_searched_without_a_crash() {
        let dir = temp_dir("stray-posting");
        let path = sample(&dir);
        let mut index = RecallIndex::open(&path).unwrap();
        // A posting for the document one past the last, saved with a valid checksum.
        let stray = index.terms.entry("ghost".into()).or_default();
        put_varint(&mut stray.bytes, index.docs.len() as u64 + 1);
        put_varint(&mut stray.bytes, 1);
        stray.df = 1;
        index.save().unwrap();
        let index = RecallIndex::open(&path).unwrap();
        assert_eq!(ns(&index, "ghost"), Vec::<Option<u64>>::new());
    }

    #[test]
    fn a_later_result_that_reuses_a_call_id_is_not_shown_with_an_unanswered_call() {
        let dir = temp_dir("reused-id");
        let path = dir.join("s.jsonl");
        let lines = [
            header("r"),
            call("call_0", "bash", &json!({"command": "sleep 100"})),
            user("never mind"),
            call("call_0", "bash", &json!({"command": "ls"})),
            result("call_0", "bash", "listing"),
        ];
        fs::write(&path, jsonl(&lines)).unwrap();
        let index = RecallIndex::open(&path).unwrap();
        assert_eq!(index.tool_results(0, 1000).unwrap(), []);
        assert_eq!(index.tool_results(2, 1000).unwrap()[0].0, 3);
    }

    #[test]
    fn empty_arguments_take_no_room_in_the_eight_kib_that_are_indexed() {
        let dir = temp_dir("empty-args");
        let path = dir.join("s.jsonl");
        let mut edits = vec![json!({"newText": ""}); 500];
        edits.push(json!({"newText": format!("{} marmalade", "x".repeat(8000))}));
        let line = call("c", "edit", &json!({"edits": edits}));
        fs::write(&path, jsonl(&[header("e"), line])).unwrap();
        assert_eq!(ns(&RecallIndex::open(&path).unwrap(), "marmalade"), [Some(0)]);
    }

    #[test]
    fn the_excerpt_of_a_word_in_the_middle_of_a_long_entry_shows_the_word() {
        let dir = temp_dir("snippet-middle");
        let path = dir.join("s.jsonl");
        let text = format!("{}quetzal{}", "before ".repeat(100), " after".repeat(100));
        fs::write(&path, jsonl(&[header("q"), user(&text)])).unwrap();
        let hits = RecallIndex::open(&path).unwrap().search("quetzal", 1);
        assert!(hits[0].snippet.contains("quetzal"), "{}", hits[0].snippet);
    }

    /// How many of 300 saves of the index of `session` failed.
    fn failed_saves(session: &Path, start: &std::sync::Barrier) -> usize {
        let mut index = RecallIndex::open(session).unwrap();
        start.wait();
        (0..300).filter(|_| index.save().is_err()).count()
    }

    /// Two writers of one index (two spidairs on one session) each replace it whole: with one temp name for both, one
    /// rename found its file gone.
    #[test]
    fn two_saves_of_one_index_at_once_both_succeed() {
        let dir = temp_dir("two-saves");
        let session = dir.join("s.jsonl");
        fs::write(&session, jsonl(&[json!({"type": "session", "id": "s"}).to_string()])).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let one = scope.spawn(|| failed_saves(&session, &start));
            let two = scope.spawn(|| failed_saves(&session, &start));
            assert_eq!(one.join().unwrap(), 0, "a save failed");
            assert_eq!(two.join().unwrap(), 0, "a save failed");
        });
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_line_with_half_an_emoji_keeps_the_ref_numbers_of_the_entries_after_it() {
        let dir = temp_dir("half-emoji");
        let path = dir.join("s.jsonl");
        let half = r#"{"type":"message","id":"b","parentId":"a","message":{"role":"user","content":[{"type":"text","text":"half \ud83d emoji"}],"timestamp":1}}"#;
        fs::write(
            &path,
            jsonl(&[header("s"), user("first"), half.to_owned(), user("third")]),
        )
        .unwrap();
        let index = RecallIndex::open(&path).unwrap();
        assert_eq!(index.ref_count(), 3, "the half-emoji entry still counts");
        assert_eq!(ns(&index, "third"), [Some(2)], "the third message keeps #2");
        assert_eq!(
            ns(&index, "half"),
            [Some(1)],
            "the half-emoji entry itself is searchable"
        );
        assert!(index.entry(2).unwrap().unwrap_or_default().contains("third"));
    }

    #[test]
    fn the_light_head_counts_only_a_message_with_a_message_field() {
        let light = RecallIndex::light_counts;
        assert!(light(br#"{"type":"message","id":"a","message":{"role":"user"}}"#));
        assert!(!light(br#"{"type":"session","id":"s"}"#));
        assert!(!light(br#"{"type":"message","id":"a","message":null}"#));
        assert!(!light(b"not json"));
    }
}
