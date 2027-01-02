//! The state of each extension after discovery, validation, config and the compiled-in set.

use semver::Version;
use serde_json::Map;

use crate::config::ExtConfig;
use crate::discover::Scanned;
use crate::manifest::{Manifest, check_api};
use crate::requires::apply_requires;
use crate::schema::validate_settings;

/// Where an extension came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Embedded in the engine (`ext-builtin`).
    Builtin,
    /// Found in the user's extensions directory.
    User,
}

/// The state of an extension. Who sets each state:
///
/// - **Discovery** sets `Discovered`: the manifest or schema could not be read or parsed. The message says where.
/// - **Validation** sets `Validated` (manifest, API and settings are fine, the extension is enabled, but no compiled-in
///   implementation exists for it) and `Incompatible` (refused: API mismatch, duplicate id, directory name not equal
///   to the id, or settings that fail the schema).
/// - **Config** sets `Disabled`: the id is named in `disabled`, or it is a built-in whose manifest is not `default_on`.
///   A user extension is on unless it is named in `disabled` (installing it is the opt-in).
/// - **Startup resolution** ([`resolve`]) sets `Active` (compiled in and enabled). `Validated` is the non-compiled
///   counterpart.
/// - **The runtime** sets `Errored` (an enabled extension whose handler failed) and `Quarantined` (the host cut the
///   extension off after repeated failures): it reads `spidair_ext::registry::Registry::is_quarantined` for each extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtState {
    /// Found, but its manifest or schema could not be read or parsed.
    Discovered,
    /// Valid and enabled, with no compiled-in implementation.
    Validated,
    /// Compiled in and enabled: events are dispatched to it.
    Active,
    /// Valid, but switched off by the config.
    Disabled,
    /// Refused by validation. It does not load.
    Incompatible,
    /// Enabled, but a handler failed. Set by the runtime.
    Errored,
    /// Cut off by the host after repeated failures. Set by the runtime.
    Quarantined,
}

impl ExtState {
    /// The lowercase name of the state, as shown in listings.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discovered => "discovered",
            Self::Validated => "validated",
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::Incompatible => "incompatible",
            Self::Errored => "errored",
            Self::Quarantined => "quarantined",
        }
    }
}

/// One extension and its state. `message` says why it is not usable (`Discovered`, `Incompatible`, and a `Disabled`
/// one held off by its `requires`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The extension id (the directory name when the manifest did not parse).
    pub id: String,
    /// Where it came from.
    pub origin: Origin,
    /// Its state.
    pub state: ExtState,
    /// The reason, for `Discovered`, `Incompatible` and a `Disabled` one held off by its `requires`.
    pub message: Option<String>,
}

/// Gives every extension its state. Pure: the caller passes what was found (`builtin` in default order, `user` in
/// directory order), the config, the host's API version, and the ids compiled into the binary.
///
/// Entries come back in load order: the ids named in `config.order` first (those that exist), then the built-ins in
/// the given order, then the user extensions in the given order. A built-in wins a duplicate id; the user copy is
/// `Incompatible`.
pub fn resolve(
    builtin: &[Scanned],
    user: &[Scanned],
    config: &ExtConfig,
    host: &Version,
    compiled_in: &[&str],
) -> Vec<Entry> {
    let all: Vec<(Origin, &Scanned)> = builtin
        .iter()
        .map(|s| (Origin::Builtin, s))
        .chain(user.iter().map(|s| (Origin::User, s)))
        .collect();
    let mut seq: Vec<usize> = Vec::new();
    for id in &config.order {
        if let Some(i) = all.iter().position(|(_, s)| s.id() == id) {
            push_unique(&mut seq, i);
        }
    }
    for i in 0..builtin.len() {
        push_unique(&mut seq, i);
    }
    let mut users: Vec<usize> = (builtin.len()..all.len()).collect();
    users.sort_by(|a, b| all[*a].1.dir.cmp(&all[*b].1.dir));
    for i in users {
        push_unique(&mut seq, i);
    }
    let ctx = Ctx {
        all: &all,
        config,
        host,
        compiled_in,
    };
    let mut entries: Vec<Entry> = seq.iter().map(|i| ctx.classify(*i)).collect();
    let manifests: Vec<Option<&Manifest>> = seq
        .iter()
        .map(|i| all[*i].1.loaded.as_ref().ok().map(|l| &l.manifest))
        .collect();
    apply_requires(&mut entries, &manifests);
    entries
}

fn push_unique(seq: &mut Vec<usize>, i: usize) {
    if !seq.contains(&i) {
        seq.push(i);
    }
}

struct Ctx<'a> {
    all: &'a [(Origin, &'a Scanned)],
    config: &'a ExtConfig,
    host: &'a Version,
    compiled_in: &'a [&'a str],
}

impl Ctx<'_> {
    fn classify(&self, i: usize) -> Entry {
        let (origin, scanned) = self.all[i];
        let id = scanned.id().to_string();
        let entry = |state, message| Entry {
            id: id.clone(),
            origin,
            state,
            message,
        };
        let loaded = match &scanned.loaded {
            Err(message) => return entry(ExtState::Discovered, Some(message.clone())),
            Ok(loaded) => loaded,
        };
        if let Some(message) = self.refusal(origin, scanned, &loaded.manifest) {
            return entry(ExtState::Incompatible, Some(message));
        }
        if !self.enabled(origin, &loaded.manifest) {
            return entry(ExtState::Disabled, None);
        }
        if self.compiled_in.contains(&id.as_str()) {
            entry(ExtState::Active, None)
        } else {
            entry(ExtState::Validated, None)
        }
    }

    /// Why this extension must not load, or `None`.
    fn refusal(&self, origin: Origin, scanned: &Scanned, manifest: &Manifest) -> Option<String> {
        let id = &manifest.id;
        if origin == Origin::User && self.all.iter().any(|(o, s)| *o == Origin::Builtin && s.id() == id) {
            return Some(format!(
                "extension {id} duplicates a built-in extension of the same id: the built-in wins, this copy is skipped"
            ));
        }
        if origin == Origin::User && scanned.dir != *id {
            return Some(format!(
                "extension directory {} must match its id {id}: skipped",
                scanned.dir
            ));
        }
        if let Err(message) = check_api(manifest, self.host) {
            return Some(message);
        }
        let empty = Map::new();
        let settings = self.config.settings.get(id).unwrap_or(&empty);
        let schema = match &scanned.loaded {
            Ok(loaded) => loaded.schema.as_ref(),
            Err(_) => None,
        };
        validate_settings(schema, settings)
            .err()
            .map(|errors| format!("settings invalid: {}", errors.join("; ")))
    }

    /// The enable rule. Not named in `disabled`, and, for a built-in, `default_on`. A user extension needs no
    /// `default_on`: installing it is the opt-in. `order` only sets the load position.
    fn enabled(&self, origin: Origin, manifest: &Manifest) -> bool {
        let id = &manifest.id;
        if self.config.disabled.contains(id) {
            return false;
        }
        match origin {
            Origin::Builtin => manifest.default_on,
            Origin::User => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discover::{Loaded, builtin_manifests};
    use serde_json::{Value, json};

    fn scanned(dir: &str, id: &str, api: &str, default_on: bool, schema: Option<Value>) -> Scanned {
        let manifest = Manifest::parse(
            &format!(
                "id = \"{id}\"\nname = \"n\"\nversion = \"1.0.0\"\napi = \"{api}\"\ndefault_on = {default_on}\ndescription = \"d\"\n"
            ),
            "t",
        )
        .expect("manifest");
        Scanned {
            dir: dir.into(),
            file: format!("{dir}/extension.toml"),
            loaded: Ok(Loaded { manifest, schema }),
        }
    }

    fn host() -> Version {
        Version::new(1, 0, 0)
    }

    fn state_of(entries: &[Entry], id: &str) -> ExtState {
        entries.iter().find(|e| e.id == id).expect("entry").state
    }

    #[test]
    fn as_str_names_every_state() {
        let names: Vec<&str> = [
            ExtState::Discovered,
            ExtState::Validated,
            ExtState::Active,
            ExtState::Disabled,
            ExtState::Incompatible,
            ExtState::Errored,
            ExtState::Quarantined,
        ]
        .iter()
        .map(|s| s.as_str())
        .collect();
        assert_eq!(
            names,
            [
                "discovered",
                "validated",
                "active",
                "disabled",
                "incompatible",
                "errored",
                "quarantined"
            ]
        );
    }

    #[test]
    fn compiled_in_and_enabled_is_active_else_validated() {
        let builtin = builtin_manifests();
        let entries = resolve(&builtin, &[], &ExtConfig::default(), &host(), &["away", "herdr"]);
        assert_eq!(state_of(&entries, "away"), ExtState::Active);
        assert_eq!(state_of(&entries, "herdr"), ExtState::Active);
        assert_eq!(state_of(&entries, "loop-guard"), ExtState::Validated);
        assert!(
            entries
                .iter()
                .all(|e| e.origin == Origin::Builtin && e.message.is_none())
        );
    }

    #[test]
    fn the_default_load_order_is_the_builtin_order() {
        let builtin = builtin_manifests();
        let entries = resolve(&builtin, &[], &ExtConfig::default(), &host(), &[]);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ext_builtin::DEFAULT_ON);
    }

    #[test]
    fn disabled_turns_a_default_on_extension_off() {
        let builtin = builtin_manifests();
        let config = ExtConfig {
            disabled: vec!["loop-guard".into()],
            ..ExtConfig::default()
        };
        let entries = resolve(&builtin, &[], &config, &host(), &["loop-guard"]);
        assert_eq!(state_of(&entries, "loop-guard"), ExtState::Disabled);
    }

    #[test]
    fn a_user_extension_is_on_unless_disabled_whatever_its_default_on() {
        let builtin = builtin_manifests();
        let user = vec![
            scanned("aaa", "aaa", "^1", false, None),
            scanned("off", "off", "^1", false, None),
        ];
        let config = ExtConfig {
            disabled: vec!["off".into()],
            ..ExtConfig::default()
        };
        let entries = resolve(&builtin, &user, &config, &host(), &["aaa", "off"]);
        assert_eq!(state_of(&entries, "aaa"), ExtState::Active);
        assert_eq!(state_of(&entries, "off"), ExtState::Disabled);
    }

    #[test]
    fn a_builtin_that_is_not_default_on_stays_off_even_when_ordered() {
        let builtin = vec![scanned("bi", "bi", "^1", false, None)];
        let config = ExtConfig {
            order: vec!["bi".into()],
            ..ExtConfig::default()
        };
        let entries = resolve(&builtin, &[], &config, &host(), &["bi"]);
        assert_eq!(state_of(&entries, "bi"), ExtState::Disabled);
    }

    #[test]
    fn order_sets_the_load_order_and_user_extensions_are_on_unless_disabled() {
        let builtin = builtin_manifests();
        let user = vec![
            scanned("aaa", "aaa", "^1", false, None),
            scanned("mine", "mine", "^1", false, None),
            scanned("zed", "zed", "^1", true, None),
        ];
        let config = ExtConfig {
            order: vec!["mine".into(), "missing".into(), "herdr".into()],
            ..ExtConfig::default()
        };
        let entries = resolve(&builtin, &user, &config, &host(), &[]);
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "mine",
                "herdr",
                "away",
                "thinking-guard",
                "loop-guard",
                "feedback",
                "aaa",
                "zed"
            ]
        );
        assert_eq!(state_of(&entries, "mine"), ExtState::Validated);
        assert_eq!(state_of(&entries, "aaa"), ExtState::Validated);
        assert_eq!(state_of(&entries, "zed"), ExtState::Validated);
    }

    #[test]
    fn a_duplicate_user_id_is_incompatible_and_the_builtin_wins() {
        let builtin = builtin_manifests();
        let user = vec![scanned("away", "away", "^1", true, None)];
        let entries = resolve(&builtin, &user, &ExtConfig::default(), &host(), &["away"]);
        let copies: Vec<&Entry> = entries.iter().filter(|e| e.id == "away").collect();
        assert_eq!(copies.len(), 2);
        assert_eq!(copies[0].origin, Origin::Builtin);
        assert_eq!(copies[0].state, ExtState::Active);
        assert_eq!(copies[1].origin, Origin::User);
        assert_eq!(copies[1].state, ExtState::Incompatible);
        assert!(
            copies[1]
                .message
                .as_deref()
                .is_some_and(|m| m.contains("built-in wins"))
        );
    }

    #[test]
    fn an_api_mismatch_is_incompatible_with_the_skip_message() {
        let user = vec![scanned("future", "future", "^2", true, None)];
        let entries = resolve(&[], &user, &ExtConfig::default(), &host(), &[]);
        assert_eq!(entries[0].state, ExtState::Incompatible);
        assert_eq!(
            entries[0].message.as_deref(),
            Some("extension future needs spidair API ^2, this spidair provides 1.0.0: skipped")
        );
    }

    #[test]
    fn a_directory_name_that_differs_from_the_id_is_incompatible() {
        let user = vec![scanned("dir", "other", "^1", true, None)];
        let entries = resolve(&[], &user, &ExtConfig::default(), &host(), &[]);
        assert_eq!(entries[0].id, "other");
        assert_eq!(entries[0].state, ExtState::Incompatible);
        assert!(
            entries[0]
                .message
                .as_deref()
                .is_some_and(|m| m.contains("must match its id other"))
        );
    }

    #[test]
    fn settings_that_fail_the_schema_make_it_incompatible() {
        let schema = json!({ "type": "object", "properties": { "n": { "type": "integer" } } });
        let user = vec![scanned("s", "s", "^1", true, Some(schema))];
        let mut config = ExtConfig::default();
        config
            .settings
            .insert("s".into(), json!({ "n": "x" }).as_object().cloned().unwrap_or_default());
        let entries = resolve(&[], &user, &config, &host(), &[]);
        assert_eq!(entries[0].state, ExtState::Incompatible);
        assert!(
            entries[0]
                .message
                .as_deref()
                .is_some_and(|m| m.starts_with("settings invalid: settings.n"))
        );
    }

    #[test]
    fn settings_for_an_extension_without_a_schema_are_incompatible() {
        let user = vec![scanned("s", "s", "^1", true, None)];
        let mut config = ExtConfig::default();
        config
            .settings
            .insert("s".into(), json!({ "n": 1 }).as_object().cloned().unwrap_or_default());
        let entries = resolve(&[], &user, &config, &host(), &[]);
        assert_eq!(entries[0].state, ExtState::Incompatible);
    }

    #[test]
    fn a_discovered_error_keeps_its_directory_name_and_message() {
        let broken = Scanned {
            dir: "broken".into(),
            file: "broken/extension.toml".into(),
            loaded: Err("broken/extension.toml:2: expected a value".into()),
        };
        let entries = resolve(&[], &[broken], &ExtConfig::default(), &host(), &[]);
        assert_eq!(entries[0].id, "broken");
        assert_eq!(entries[0].state, ExtState::Discovered);
        assert_eq!(
            entries[0].message.as_deref(),
            Some("broken/extension.toml:2: expected a value")
        );
    }
}
