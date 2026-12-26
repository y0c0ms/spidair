//! Secret values learned during a session: values the user marks, and values that show up as secrets (a secret
//! field or a credential shape in some text). They join the known values for the rest of the session.
//!
//! Ported from secret-guard's registry (`registry.ts`): values shorter than [`MIN_VALUE_LENGTH`] are ignored, one
//! value keeps its first name, and [`LearnedSecrets::clear`] drops every value at session end. A value learned later
//! applies to new text only: text that was already sent is not rewritten (secret-guard `index.ts`, cache D1).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::redact::{MIN_VALUE_LENGTH, Redactor, credential_files, env_secrets, file_secrets, secret_spans};

/// The modification time and length of a file when its values were last learned.
type Stamp = (SystemTime, u64);

/// The known secret values of one session, with a [`Redactor`] that is rebuilt only when a new value arrives.
///
/// ```
/// let mut secrets = spidair_guard::learned::LearnedSecrets::new([]);
/// assert!(secrets.learn("DB_PASSWORD", "hunter2-fake"));
/// assert_eq!(secrets.redact("pw hunter2-fake"), "pw [REDACTED:DB_PASSWORD]");
/// ```
pub struct LearnedSecrets {
    /// Value to name, one entry per value. Sorted, so a rebuild is deterministic.
    known: BTreeMap<String, String>,
    redactor: Redactor,
    /// The file's stamp when its values were last learned: a file whose stamp is unchanged is not read again.
    read: BTreeMap<PathBuf, Stamp>,
}

impl LearnedSecrets {
    /// A set that starts with these static known values (for example from the environment and credential files).
    /// Values shorter than [`MIN_VALUE_LENGTH`] are ignored.
    pub fn new(known: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut set = Self {
            known: BTreeMap::new(),
            redactor: Redactor::new([]),
            read: BTreeMap::new(),
        };
        let mut added = false;
        for (name, value) in known {
            added |= set.add(&name, &value);
        }
        if added {
            set.rebuild();
        }
        set
    }

    /// Learns `value` under `name`. Returns `true` when the value is new; a short value, or one already known
    /// (under its first name), changes nothing.
    pub fn learn(&mut self, name: &str, value: &str) -> bool {
        let added = self.add(name, value);
        if added {
            self.rebuild();
        }
        added
    }

    /// Learns every secret that the combined rule finds in `text`, named by its label (a secret field or a
    /// credential shape). Returns how many values were new.
    pub fn learn_from_text(&mut self, text: &str) -> usize {
        let new = secret_spans(text)
            .into_iter()
            .filter(|&(label, value)| self.add(label, value))
            .count();
        if new > 0 {
            self.rebuild();
        }
        new
    }

    /// The secrets of this process's environment and the credential files of `cwd` and `home` (see
    /// [`credential_files`]). The set is then kept current with [`LearnedSecrets::learn_files`].
    pub fn from_env_in(cwd: &Path, home: &Path) -> Self {
        let mut set = Self::new(env_secrets());
        set.learn_files(&credential_files(cwd, home));
        set
    }

    /// Learns the secret values of these credential files (see [`crate::redact::file_secrets`]), so a `.env` written
    /// or changed during the session applies from the next text on. A file whose modification time and length are as
    /// they were at its last read is not read again. Returns how many values were new.
    pub fn learn_files(&mut self, files: &[PathBuf]) -> usize {
        let mut new = 0;
        for file in files {
            let stamp = file_stamp(file);
            if stamp.is_some() && self.read.get(file) == stamp.as_ref() {
                continue;
            }
            new += file_secrets(std::slice::from_ref(file))
                .into_iter()
                .filter(|(name, value)| self.add(name, value))
                .count();
            match stamp {
                Some(stamp) => self.read.insert(file.clone(), stamp),
                None => self.read.remove(file),
            };
        }
        if new > 0 {
            self.rebuild();
        }
        new
    }

    /// The text with every known and credential-shaped secret replaced by a marker. See [`Redactor::redact`].
    pub fn redact<'a>(&self, text: &'a str) -> Cow<'a, str> {
        self.redactor.redact(text)
    }

    /// Drops every value, the static ones too, and the file stamps. Called on session end.
    pub fn clear(&mut self) {
        self.known.clear();
        self.read.clear();
        self.rebuild();
    }

    /// Records the value without rebuilding the redactor. True when it was new and long enough.
    fn add(&mut self, name: &str, value: &str) -> bool {
        if value.len() < MIN_VALUE_LENGTH || self.known.contains_key(value) {
            return false;
        }
        self.known.insert(value.to_owned(), name.to_owned());
        true
    }

    fn rebuild(&mut self) {
        self.redactor = Redactor::new(self.known.iter().map(|(v, n)| (n.clone(), v.clone())));
    }
}

/// The modification time and length of `file`, when it is a regular file whose time can be read.
fn file_stamp(file: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(file).ok().filter(std::fs::Metadata::is_file)?;
    Some((meta.modified().ok()?, meta.len()))
}
