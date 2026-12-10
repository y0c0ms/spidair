//! Results kept in memory after `web_search` and `fetch_content`, so `get_search_content` can page or search them by
//! responseId. Bounded: once [`MAX_ENTRIES`] are stored, the oldest one is evicted. One store per `tools()` call.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// How many results the store keeps before it evicts the oldest.
pub(crate) const MAX_ENTRIES: usize = 128;

/// Where a stored text came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The hits of a `web_search`.
    Search,
    /// A page read by `fetch_content`, in full (before any `max_chars` cut).
    Fetch,
}

impl Kind {
    /// The name shown in tool details.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Fetch => "fetch",
        }
    }
}

/// One stored result. `text` is what `get_search_content` pages and searches.
#[derive(Debug)]
pub(crate) struct Stored {
    /// Where the text came from.
    pub kind: Kind,
    /// The query for a search, the page title for a fetch.
    pub title: String,
    /// The page URL (fetches only).
    pub url: Option<String>,
    /// The text, with a `# title` header.
    pub text: String,
}

/// The note that tells the model which responseId to use.
pub(crate) fn note(id: &str) -> String {
    format!("[responseId: {id}; page or search this result with get_search_content]")
}

#[derive(Default)]
struct Entries {
    map: HashMap<String, Arc<Stored>>,
    /// Oldest first.
    order: VecDeque<String>,
    seq: u64,
}

/// Results by responseId, behind a mutex.
#[derive(Default)]
pub(crate) struct Store(Mutex<Entries>);

fn lock(mutex: &Mutex<Entries>) -> MutexGuard<'_, Entries> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Nanoseconds since the Unix epoch (0 if the clock is before it).
fn nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
}

impl Store {
    /// Stores `entry` and returns its responseId, unique within this store.
    pub(crate) fn insert(&self, entry: Stored) -> String {
        let mut entries = lock(&self.0);
        entries.seq += 1;
        let id = format!("{:x}-{:x}", nanos(), entries.seq);
        entries.map.insert(id.clone(), Arc::new(entry));
        entries.order.push_back(id.clone());
        while entries.order.len() > MAX_ENTRIES {
            if let Some(old) = entries.order.pop_front() {
                entries.map.remove(&old);
            }
        }
        id
    }

    /// The result stored under `id`, if it has not been evicted.
    pub(crate) fn get(&self, id: &str) -> Option<Arc<Stored>> {
        lock(&self.0).map.get(id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Stored {
        Stored {
            kind: Kind::Fetch,
            title: "t".into(),
            url: Some("https://example.test/".into()),
            text: text.into(),
        }
    }

    #[test]
    fn round_trip_returns_the_entry_and_unknown_ids_are_none() {
        let store = Store::default();
        let id = store.insert(entry("hello"));
        let got = store.get(&id).unwrap();
        assert_eq!((got.kind, got.text.as_str()), (Kind::Fetch, "hello"));
        assert_eq!(got.url.as_deref(), Some("https://example.test/"));
        assert!(store.get("nope").is_none());
    }

    #[test]
    fn ids_are_unique() {
        let store = Store::default();
        let ids: std::collections::HashSet<String> = (0..200).map(|_| store.insert(entry("x"))).collect();
        assert_eq!(ids.len(), 200);
    }

    #[test]
    fn the_oldest_entry_is_evicted_past_the_bound() {
        let store = Store::default();
        let ids: Vec<String> = (0..=MAX_ENTRIES).map(|i| store.insert(entry(&i.to_string()))).collect();
        assert!(store.get(&ids[0]).is_none(), "first entry should be evicted");
        assert_eq!(store.get(&ids[1]).unwrap().text, "1");
        assert_eq!(store.get(&ids[MAX_ENTRIES]).unwrap().text, MAX_ENTRIES.to_string());
        let kept = ids.iter().filter(|id| store.get(id).is_some()).count();
        assert_eq!(kept, MAX_ENTRIES);
    }

    #[test]
    fn note_names_the_id() {
        assert!(note("abc").contains("responseId: abc"));
        assert_eq!(Kind::Search.name(), "search");
    }
}
