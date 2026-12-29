//! The engine's own phrases ("Checking.") on disk, so they are ready when voice turns on: rendered then, they waited behind
//! the first reply on a busy speech service (operator, 2026-12-27). Only the fixed phrases of `prepare` are written here,
//! never a word of a reply.

use crate::speak_queue::{Audio, Request};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// The most files kept: every phrase in a few voices and speeds. With more, the folder begins anew.
const FILES: usize = 200;

/// Where the phrase of `request` is kept in `folder`. The speech service is part of the name: another one has other voices.
fn file(folder: &Path, service: &str, request: &Request) -> PathBuf {
    // Always the same for the same phrase: a hasher with fixed keys.
    let mut hasher = std::hash::DefaultHasher::new();
    (service, &request.text, &request.voice, request.speed.to_bits()).hash(&mut hasher);
    folder.join(format!("{:016x}.pcm", hasher.finish()))
}

/// The kept audio of `request`, if there is one.
pub(crate) fn load(folder: &Path, service: &str, request: &Request) -> Option<Audio> {
    let bytes = std::fs::read(file(folder, service, request)).ok()?;
    let (samples, rest) = bytes.as_chunks::<2>();
    let pcm: Vec<i16> = samples.iter().map(|b| i16::from_le_bytes(*b)).collect();
    (rest.is_empty() && !pcm.is_empty()).then_some(Audio {
        pcm,
        word_ends_ms: None,
    })
}

/// Keeps `audio` for the next start. A folder that cannot be written costs only the rendering then.
pub(crate) fn save(folder: &Path, service: &str, request: &Request, audio: &Audio) {
    let _ = try_save(folder, &file(folder, service, request), audio);
}

fn try_save(folder: &Path, file: &Path, audio: &Audio) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let old: Vec<PathBuf> = std::fs::read_dir(folder)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.extension().is_some_and(|e| e == "pcm"))
        .collect();
    if old.len() >= FILES {
        for path in old {
            std::fs::remove_file(path)?;
        }
    }
    let bytes: Vec<u8> = audio.pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    // A helper that ends in the middle leaves no half phrase under the name.
    let part = file.with_extension(format!("{}.part", std::process::id()));
    std::fs::write(&part, bytes)?;
    std::fs::rename(part, file)
}

#[cfg(test)]
mod tests {
    use super::{FILES, load, save};
    use crate::speak_queue::{Audio, Request};

    #[test]
    fn a_phrase_is_kept_for_its_voice_speed_and_service() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("phrases");
        let phrase = |voice: &str, speed| Request {
            generation: None,
            text: "Checking.".into(),
            voice: voice.into(),
            speed,
            ahead: false,
        };
        let audio = Audio {
            pcm: vec![1, -2, 300],
            word_ends_ms: None,
        };
        let first = phrase("a", 1.0);
        assert_eq!(load(&folder, "s", &first), None);
        save(&folder, "s", &first, &audio);
        assert_eq!(load(&folder, "s", &first), Some(audio.clone()));
        assert_eq!(load(&folder, "t", &first), None);
        assert_eq!(load(&folder, "s", &phrase("b", 1.0)), None);
        assert_eq!(load(&folder, "s", &phrase("a", 1.25)), None);
        save(&folder, "t", &first, &audio);
        assert!(
            load(&folder, "s", &first).is_some(),
            "one more does not cost the others"
        );
        for n in 0..=FILES {
            save(&folder, &n.to_string(), &first, &audio);
        }
        assert!(
            std::fs::read_dir(&folder).unwrap().count() <= FILES,
            "it does not grow for good"
        );
        // What is no audio is not played.
        let empty = Audio {
            pcm: Vec::new(),
            word_ends_ms: None,
        };
        save(&folder, "e", &first, &empty);
        assert_eq!(load(&folder, "e", &first), None);
    }
}
