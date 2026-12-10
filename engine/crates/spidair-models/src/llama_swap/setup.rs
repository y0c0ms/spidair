//! The setup flow behind `/login` → llama-swap: detection, the user's choice, a connection test with up to three
//! attempts, then save and register. UI-agnostic: the TUI implements [`SetupUi`], whose dialogs are async so a host
//! can wait on its own UI (the TUI answers from its event loop).

use std::future::Future;
use std::pin::Pin;

use spidair_types::Result;

use super::normalize_root;
use super::probe::{CONNECTION_TIMEOUT, Found, PROBE_TIMEOUT, connection_test, detect};
use super::saved::SavedLlamaSwap;

/// Fixed ports probed on every setup (Node `DEFAULT_PROBES`).
pub const DEFAULT_PROBES: [&str; 2] = ["http://127.0.0.1:11435", "http://localhost:8080"];
/// Connection test attempts before the flow gives up.
const MAX_ATTEMPTS: u32 = 3;
const TYPE_ANOTHER: &str = "Type another URL";
const CANCEL: &str = "Cancel";
const URL_PLACEHOLDER: &str = "http://127.0.0.1:8080";

/// The severity of a message to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Plain information.
    Info,
    /// Something failed.
    Error,
}

/// A dialog's answer, awaited by the flow (the TUI answers it from its event loop).
pub type Answer<'a, T> = Pin<Box<dyn Future<Output = Option<T>> + Send + 'a>>;

/// The dialogs of the setup flow. `None` from `select` or `input` means the user cancelled or left it empty.
///
/// [`Send`] because a host runs the flow in a task of its own (the TUI's dialogs wait on its event loop).
pub trait SetupUi: Send {
    /// Shows `options` under `title`; returns the index of the chosen one.
    fn select<'a>(&'a mut self, title: &'a str, options: &'a [String]) -> Answer<'a, usize>;
    /// Asks for one line of text; `placeholder` is a hint.
    fn input<'a>(&'a mut self, title: &'a str, placeholder: &'a str) -> Answer<'a, String>;
    /// Shows a message.
    fn notify(&mut self, message: &str, level: Level);
}

/// What the setup flow needs besides the UI.
pub struct SetupDeps<'a> {
    /// Roots to probe first: the saved one, the profile one and the local scan.
    pub candidates: &'a [String],
    /// Fixed ports probed as well (normally [`DEFAULT_PROBES`]; tests pass `&[]`).
    pub probes: &'a [&'a str],
    /// Writes the saved entry (the config file). Its error ends the flow.
    pub save: &'a mut (dyn FnMut(&SavedLlamaSwap) -> Result<()> + Send),
    /// Registers the provider for this session.
    pub register: &'a mut (dyn FnMut(&SavedLlamaSwap) + Send),
}

/// Asks for a root until it parses. `None` when the user leaves it empty or it is not a URL.
async fn ask_root(ui: &mut dyn SetupUi, intro: &str) -> Option<String> {
    let title = format!("{intro} Enter the llama-swap URL");
    let typed = ui.input(&title, URL_PLACEHOLDER).await?;
    if typed.trim().is_empty() {
        return None;
    }
    let root = normalize_root(&typed);
    if root.is_none() {
        ui.notify(&format!("Not a valid URL: {}", typed.trim()), Level::Error);
    }
    root
}

/// The root the user picks from the found servers (or types), `None` on cancel.
async fn choose_found(ui: &mut dyn SetupUi, found: &[Found]) -> Option<String> {
    let details: Vec<String> = found
        .iter()
        .map(|f| {
            let models = if f.models.is_empty() {
                "none listed".to_owned()
            } else {
                f.models.join(", ")
            };
            format!("{}  models: {models}", f.root)
        })
        .collect();
    let mut options: Vec<String> = found.iter().map(|f| format!("Use {}", f.root)).collect();
    options.push(TYPE_ANOTHER.to_owned());
    options.push(CANCEL.to_owned());
    let title = format!(
        "Found llama-swap on this machine:\n{}\nUse one of these?",
        details.join("\n")
    );
    let choice = ui.select(&title, &options).await?;
    if choice + 1 == options.len() {
        return None;
    }
    if choice + 2 == options.len() {
        return ask_root(ui, "This is not the one.").await;
    }
    found.get(choice).map(|f| f.root.clone())
}

/// Runs the setup: detection, the user's choice, the connection test (up to three attempts), then save and register.
/// `Ok(None)` when the user cancels or no attempt passes; `Err` only when the save fails.
pub async fn run_setup(ui: &mut dyn SetupUi, deps: SetupDeps<'_>) -> Result<Option<SavedLlamaSwap>> {
    let mut roots: Vec<String> = deps.candidates.to_vec();
    roots.extend(deps.probes.iter().map(|p| (*p).to_owned()));
    let found = detect(&roots, PROBE_TIMEOUT).await;
    let mut root = if found.is_empty() {
        ask_root(ui, "No llama-swap found on this machine.").await
    } else {
        choose_found(ui, &found).await
    };
    for attempt in 1..=MAX_ATTEMPTS {
        let Some(url) = root.take() else {
            return Ok(None);
        };
        match connection_test(&url, CONNECTION_TIMEOUT).await {
            Ok(models) => {
                let saved = SavedLlamaSwap {
                    base_url: url.clone(),
                    models,
                };
                (deps.save)(&saved)?;
                (deps.register)(&saved);
                ui.notify(
                    &format!(
                        "llama-swap at {url}: connected, {} models. Saved to the spidair config.",
                        saved.models.len()
                    ),
                    Level::Info,
                );
                return Ok(Some(saved));
            }
            Err(error) => {
                ui.notify(&format!("Connection test failed for {url}: {error}"), Level::Error);
                if attempt == MAX_ATTEMPTS {
                    break;
                }
                let options = [TYPE_ANOTHER.to_owned(), CANCEL.to_owned()];
                if ui.select("The connection test failed. What now?", &options).await != Some(0) {
                    return Ok(None);
                }
                root = ask_root(ui, "Try a different URL.").await;
            }
        }
    }
    Ok(None)
}
