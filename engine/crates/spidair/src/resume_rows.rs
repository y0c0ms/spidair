//! What the `/resume` list shows of each session file, kept between two openings (`<agent dir>/cache/resume-rows.json`). The
//! counts of a row take a pass over the whole file, and a store grows to gigabytes: only a file that changed since is read
//! again. The cache is a copy of what the files say: a missing or broken one costs that pass, never a wrong row.

use std::collections::BTreeMap;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use spidair_types::replace_file;

/// Changed when the facts, or how they are read, change: an older file is not used.
const VERSION: u32 = 2;

/// What a row takes from the session file itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Facts {
    pub(crate) id: String,
    pub(crate) cwd: String,
    pub(crate) title: String,
    pub(crate) messages: u64,
    pub(crate) tokens: u64,
    pub(crate) model: String,
}

/// The facts of a file as it was at a size and a time of change. `None`: the file is no session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    len: u64,
    changed: u128,
    facts: Option<Facts>,
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    version: u32,
    files: BTreeMap<PathBuf, Known>,
}

/// The cache for one reading of the store.
pub(crate) struct RowCache {
    file: PathBuf,
    before: BTreeMap<PathBuf, Known>,
    now: BTreeMap<PathBuf, Known>,
}

impl RowCache {
    pub(crate) fn open(agent_dir: &Path) -> Self {
        let file = agent_dir.join("cache").join("resume-rows.json");
        let stored: Stored = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let before = if stored.version == VERSION {
            stored.files
        } else {
            BTreeMap::new()
        };
        Self {
            file,
            before,
            now: BTreeMap::new(),
        }
    }

    /// The facts of the session file `path`: the kept ones when it has the size and time of change they were read at, else
    /// what `read` reads.
    pub(crate) fn facts(
        &mut self,
        path: &Path,
        meta: &Metadata,
        read: impl FnOnce() -> Option<Facts>,
    ) -> Option<Facts> {
        let (len, changed) = (meta.len(), nanos(meta.modified().unwrap_or(UNIX_EPOCH)));
        let kept = self.before.get(path).filter(|k| (k.len, k.changed) == (len, changed));
        let facts = kept.map_or_else(read, |k| k.facts.clone());
        match &facts {
            Some(_) => {
                self.now.insert(
                    path.to_path_buf(),
                    Known {
                        len,
                        changed,
                        facts: facts.clone(),
                    },
                );
            }
            // A file that gave nothing is not kept as "no session": it may have been a failed read, and the next opening
            // must try again.
            None => {
                self.now.remove(path);
            }
        }
        facts
    }

    /// Writes what this reading found, when it differs from what was kept; files that are gone go with it. A cache that
    /// cannot be written is no error: the next reading reads the files again.
    pub(crate) fn save(self) {
        if self.now == self.before {
            return;
        }
        let stored = Stored {
            version: VERSION,
            files: self.now,
        };
        // A name of this process's own, so two engines that write at once do not mix their bytes.
        let tmp = self.file.with_extension(format!("json.{}.tmp", std::process::id()));
        let written = serde_json::to_vec(&stored).is_ok_and(|bytes| {
            let dir = self.file.parent().unwrap_or(Path::new("."));
            fs::create_dir_all(dir).and_then(|()| fs::write(&tmp, bytes)).is_ok()
        });
        if !written || replace_file(&tmp, &self.file).is_err() {
            fs::remove_file(&tmp).ok();
        }
    }
}

fn nanos(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn facts(title: &str) -> Facts {
        Facts {
            id: "s".into(),
            title: title.into(),
            ..Facts::default()
        }
    }

    #[test]
    fn a_file_is_read_again_only_when_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("a.jsonl");
        fs::write(&session, "one").unwrap();
        let reads = Cell::new(0);
        let row = |title: &str| {
            let mut cache = RowCache::open(dir.path());
            let meta = fs::metadata(&session).unwrap();
            let row = cache.facts(&session, &meta, || {
                reads.set(reads.get() + 1);
                Some(facts(title))
            });
            cache.save();
            row.expect("a session")
        };
        assert_eq!(row("first"), facts("first"));
        assert_eq!(row("not read"), facts("first"));
        assert_eq!(reads.get(), 1);
        fs::write(&session, "one two").unwrap();
        assert_eq!(row("second"), facts("second"));
        assert_eq!(row("not read"), facts("second"));
        assert_eq!(reads.get(), 2);
        // A broken cache is the pass over the file, not an error.
        fs::write(dir.path().join("cache/resume-rows.json"), "{").unwrap();
        assert_eq!(row("third"), facts("third"));
    }

    #[test]
    fn a_file_that_is_gone_leaves_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("a.jsonl");
        fs::write(&session, "one").unwrap();
        let mut cache = RowCache::open(dir.path());
        cache.facts(&session, &fs::metadata(&session).unwrap(), || Some(facts("a")));
        cache.save();
        assert_eq!(RowCache::open(dir.path()).before.len(), 1);
        RowCache::open(dir.path()).save();
        assert_eq!(RowCache::open(dir.path()).before.len(), 0);
    }

    #[test]
    fn a_failed_read_is_not_kept_and_is_tried_again_next_time() {
        let dir = tempfile::tempdir().unwrap();
        let session = dir.path().join("a.jsonl");
        fs::write(&session, "one").unwrap();
        let reads = Cell::new(0);
        let mut cache = RowCache::open(dir.path());
        let meta = fs::metadata(&session).unwrap();
        let failed = cache.facts(&session, &meta, || {
            reads.set(reads.get() + 1);
            None
        });
        assert!(failed.is_none());
        cache.save();
        let mut again = RowCache::open(dir.path());
        let meta = fs::metadata(&session).unwrap();
        let read = again.facts(&session, &meta, || {
            reads.set(reads.get() + 1);
            Some(facts("now readable"))
        });
        assert_eq!(read, Some(facts("now readable")));
        assert_eq!(reads.get(), 2, "the failed read was not cached");
    }
}
