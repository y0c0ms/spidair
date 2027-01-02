//! The manifest's `requires`: an extension loads only while every extension it names loads too.

use semver::Version;

use crate::config::ExtConfig;
use crate::discover::Scanned;
use crate::manifest::Manifest;
use crate::state::{Entry, ExtState, resolve};

/// Applies `requires` to the resolved `entries` (`manifests[i]` belongs to `entries[i]`). Members of a cycle are
/// `Incompatible`. An enabled extension with an unmet requirement becomes `Disabled` with a message, and so, in turn,
/// does whatever needs it.
pub(crate) fn apply_requires(entries: &mut [Entry], manifests: &[Option<&Manifest>]) {
    let find = |id: &str| manifests.iter().position(|m| m.is_some_and(|m| m.id == id));
    let cycles: Vec<Option<Vec<&str>>> = manifests.iter().map(|m| m.and_then(|m| cycle(m, manifests))).collect();
    for (entry, path) in entries.iter_mut().zip(cycles) {
        if let Some(path) = path {
            entry.state = ExtState::Incompatible;
            entry.message = Some(format!("requires cycle: {}", path.join(" -> ")));
        }
    }
    loop {
        let mut changed = false;
        for i in 0..entries.len() {
            let state = entries[i].state;
            let (ExtState::Active | ExtState::Validated, Some(manifest)) = (state, manifests[i]) else {
                continue;
            };
            let unmet = manifest.requires.iter().find_map(|needed| {
                let why = match find(needed).map(|j| entries[j].state) {
                    None => "is not installed",
                    Some(ExtState::Active) => return None,
                    // Not compiled in either: neither runs yet, so the requirement is as met as the extension.
                    Some(ExtState::Validated) if state == ExtState::Validated => return None,
                    Some(ExtState::Validated) => "is not built into this spidair (run `spidair ext build`)",
                    Some(ExtState::Disabled) => "is off",
                    Some(_) => "cannot load",
                };
                Some(format!("needs {needed}, which {why}"))
            });
            if let Some(message) = unmet {
                entries[i].state = ExtState::Disabled;
                entries[i].message = Some(message);
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// The path from `start` through `requires` back to `start`, if there is one.
fn cycle<'a>(start: &'a Manifest, manifests: &[Option<&'a Manifest>]) -> Option<Vec<&'a str>> {
    let mut paths = vec![vec![start.id.as_str()]];
    let mut seen: Vec<&str> = Vec::new();
    while let Some(path) = paths.pop() {
        let last = path.last().copied();
        let Some(manifest) = manifests.iter().flatten().find(|m| Some(m.id.as_str()) == last) else {
            continue;
        };
        for needed in &manifest.requires {
            let mut next = path.clone();
            next.push(needed);
            if *needed == start.id {
                return Some(next);
            }
            if !seen.contains(&needed.as_str()) {
                seen.push(needed);
                paths.push(next);
            }
        }
    }
    None
}

/// The extensions with `requires` that a run must not dispatch when `disabled` names are off, as `(id, why)`. The
/// runtime reads only `disabled`, so settings are not part of this.
pub fn held_off_by_requires(
    builtin: &[Scanned],
    user: &[Scanned],
    disabled: &[String],
    host: &Version,
) -> Vec<(String, String)> {
    let config = ExtConfig {
        disabled: disabled.to_vec(),
        ..ExtConfig::default()
    };
    let needs_something = |id: &str| {
        builtin
            .iter()
            .chain(user)
            .any(|s| s.id() == id && s.loaded.as_ref().is_ok_and(|l| !l.manifest.requires.is_empty()))
    };
    let compiled: Vec<&str> = builtin.iter().chain(user).map(Scanned::id).collect();
    resolve(builtin, user, &config, host, &compiled)
        .into_iter()
        .filter(|e| needs_something(&e.id))
        .filter_map(|e| Some((e.id, e.message?)))
        .collect()
}

#[cfg(test)]
#[path = "requires_tests.rs"]
mod tests;
