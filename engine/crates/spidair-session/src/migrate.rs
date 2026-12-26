//! Upgrades version 1 and 2 session files to version 3 in place, like Pi's `migrateToCurrentVersion` followed
//! by `_rewriteFile`.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde_json::Value;
use spidair_types::ids::new_entry_id_unique;
use spidair_types::{Result, replace_file};

use crate::entry::CURRENT_VERSION;

/// v1 -> v2: entries get ids and form a chain; compactions point at the first kept entry by id.
fn v1_to_v2(entries: &mut [Value]) {
    let mut ids = HashSet::new();
    let mut prev: Option<String> = None;
    for i in 0..entries.len() {
        if entries[i]["type"] == "session" {
            entries[i]["version"] = 2.into();
            continue;
        }
        let id = new_entry_id_unique(|id| ids.contains(id));
        ids.insert(id.clone());
        let kept = entries[i]
            .get("firstKeptEntryIndex")
            .and_then(Value::as_u64)
            .and_then(|k| usize::try_from(k).ok())
            .filter(|_| entries[i]["type"] == "compaction")
            .and_then(|k| entries.get(k))
            .filter(|t| t["type"] != "session")
            .and_then(|t| t.get("id").cloned());
        let entry = &mut entries[i];
        entry["id"] = id.clone().into();
        entry["parentId"] = prev.map_or(Value::Null, Value::String);
        if entry["type"] == "compaction" && entry.get("firstKeptEntryIndex").is_some_and(Value::is_u64) {
            if let Some(kept) = kept {
                entry["firstKeptEntryId"] = kept;
            }
            if let Some(obj) = entry.as_object_mut() {
                obj.remove("firstKeptEntryIndex");
            }
        }
        prev = Some(id);
    }
}

/// v2 -> v3: the `hookMessage` role became `custom`.
fn v2_to_v3(entries: &mut [Value]) {
    for entry in entries {
        if entry["type"] == "session" {
            entry["version"] = CURRENT_VERSION.into();
        } else if entry["type"] == "message" && entry["message"]["role"] == "hookMessage" {
            entry["message"]["role"] = "custom".into();
        }
    }
}

/// Migrates the file at `path` written with format `version` and rewrites it. Lines that are not JSON objects
/// (garbage, skipped by the reader) are kept verbatim; blank lines are dropped.
pub(crate) fn migrate_file(path: &Path, version: u64) -> Result<()> {
    let bytes = fs::read(path)?;
    // Per line: `None` for an entry (migrated below), `Some(bytes)` for a line kept as it is.
    let mut raw: Vec<Option<&[u8]>> = Vec::new();
    let mut entries: Vec<Value> = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Value>(line) {
            Ok(v) if v.is_object() => {
                entries.push(v);
                raw.push(None);
            }
            _ => raw.push(Some(line)),
        }
    }
    if version < 2 {
        v1_to_v2(&mut entries);
    }
    v2_to_v3(&mut entries);
    let mut migrated = entries.iter();
    let mut out = Vec::with_capacity(bytes.len() + raw.len());
    for line in raw {
        match line {
            Some(kept) => out.extend_from_slice(kept),
            None => {
                if let Some(entry) = migrated.next() {
                    serde_json::to_writer(&mut out, entry)?;
                }
            }
        }
        out.push(b'\n');
    }
    replace_whole(path, &out)
}

/// Replaces the file at `path` with `out` through a temp file that is synced first: a write that fails or is cut short
/// leaves the file as it was, never a partial one.
fn replace_whole(path: &Path, out: &[u8]) -> Result<()> {
    let temp = spidair_types::temp_beside(path);
    let written = spidair_types::create_like(&temp, path).and_then(|mut file| {
        file.write_all(out)?;
        file.sync_all()
    });
    let replaced = written.and_then(|()| replace_file(&temp, path));
    if replaced.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(replaced?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_migrated_session_keeps_its_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        fs::write(&path, "{}\n").unwrap();
        set_mode(&path, 0o600);
        replace_whole(&path, b"{\"a\":1}\n").unwrap();
        assert_eq!(
            (fs::read(&path).unwrap(), mode(&path)),
            (b"{\"a\":1}\n".to_vec(), 0o600)
        );
    }

    #[test]
    fn v1_gets_ids_chain_and_kept_ids() {
        let mut e = vec![
            json!({"type": "session", "id": "s"}),
            json!({"type": "message", "message": {"role": "user", "content": "a", "timestamp": 1}}),
            json!({"type": "message", "message": {"role": "hookMessage", "content": "b", "timestamp": 2}}),
            json!({"type": "compaction", "summary": "x", "firstKeptEntryIndex": 2, "tokensBefore": 5}),
        ];
        v1_to_v2(&mut e);
        v2_to_v3(&mut e);
        assert_eq!(e[0]["version"], 3);
        assert_eq!(e[1]["parentId"], Value::Null);
        assert_eq!(e[2]["parentId"], e[1]["id"]);
        assert_eq!(e[3]["parentId"], e[2]["id"]);
        assert_eq!(e[3]["firstKeptEntryId"], e[2]["id"]);
        assert!(e[3].get("firstKeptEntryIndex").is_none());
        assert_eq!(e[2]["message"]["role"], "custom");
    }

    #[test]
    fn only_a_compaction_has_its_index_rewritten() {
        let mut e = vec![
            json!({"type": "session", "id": "s"}),
            json!({"type": "message", "firstKeptEntryIndex": 1, "message": {"role": "user", "content": "a", "timestamp": 1}}),
        ];
        v1_to_v2(&mut e);
        assert_eq!(e[1]["firstKeptEntryIndex"], 1, "a message keeps the field");
    }

    #[test]
    fn a_v2_file_keeps_its_entry_ids() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let header = json!({"type": "session", "id": "s", "version": 2});
        let message = json!({"type": "message", "id": "m1", "parentId": null,
            "message": {"role": "user", "content": "a", "timestamp": 1}});
        fs::write(&path, format!("{header}\n{message}\n")).unwrap();
        migrate_file(&path, 2).unwrap();
        let migrated: Vec<Value> = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(migrated[0]["version"], 3);
        assert_eq!(migrated[1]["id"], "m1", "ids of a v2 file are not reassigned");
    }

    #[test]
    #[cfg(unix)]
    fn a_migration_writes_a_whole_file_or_none() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let header = json!({"type": "session", "id": "s", "version": 2});
        let message = json!({"type": "message", "id": "m1", "parentId": null,
            "message": {"role": "user", "content": "a", "timestamp": 1}});
        let original = format!("{header}\n{message}\n");
        fs::write(&path, &original).unwrap();
        // The temp file is written beside the session: in a directory that cannot take a new file, the write fails before
        // the original is touched.
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
        assert!(migrate_file(&path, 2).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original, "the original is intact");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        migrate_file(&path, 2).unwrap();
        let temps = fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains(".tmp"))
            .count();
        assert_eq!(temps, 0, "no temp file is left behind");
        let migrated = fs::read_to_string(&path).unwrap();
        assert!(
            migrated.lines().all(|l| serde_json::from_str::<Value>(l).is_ok()),
            "{migrated}"
        );
        let first: Value = serde_json::from_str(migrated.lines().next().unwrap()).unwrap();
        assert_eq!(first["version"], 3, "{migrated}");
    }

    #[test]
    fn only_message_entries_with_the_hook_role_are_renamed_to_custom() {
        let mut entries = vec![
            json!({"type": "session", "version": 2}),
            json!({"type": "label", "message": {"role": "hookMessage"}}),
            json!({"type": "message", "message": {"role": "hookMessage"}}),
        ];
        v2_to_v3(&mut entries);
        assert_eq!(entries[0]["version"], json!(CURRENT_VERSION));
        assert_eq!(entries[1]["message"]["role"], "hookMessage", "a label is not a message");
        assert_eq!(entries[2]["message"]["role"], "custom");
    }

    #[test]
    fn concurrent_replacements_of_one_session_file_all_land() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let write = |t: usize, i: usize| {
            replace_whole(&path, format!("{t}-{i}\n").as_bytes()).expect("a concurrent replace");
        };
        std::thread::scope(|s| {
            let write = &write;
            for t in 0..8 {
                s.spawn(move || (0..50).for_each(|i| write(t, i)));
            }
        });
        // The file holds what one thread wrote last, whole.
        let text = fs::read_to_string(&path).unwrap();
        assert!((0..8).any(|t| text == format!("{t}-49\n")), "{text:?}");
    }
}
