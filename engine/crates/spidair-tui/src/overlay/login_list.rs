//! The `/login` base list: the Rust copy of `config/login-providers.json` (Node's `login-list.ts`), in the file's order.
//! One entry per sign-in method. A test reads the JSON file and checks that this table matches it, so an edit to one
//! without the other fails.
//!
//! The signed-in marker follows Node's `isSignedIn`: an env var of the entry is set, or a credential is stored in
//! `auth.json` for the entry's login id, or (llama-swap) the saved URL exists. The host gathers those facts (see
//! `cmd_login::signed_in`); this module only reads them. No value is ever read or shown here.

use super::pane::{Group, Row};

/// The sign-in method of an entry (`method` in the JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Browser sign-in (Anthropic subscription).
    OAuth,
    /// An API key, typed in the host's masked input (`env` also works).
    ApiKey,
    /// gcloud Application Default Credentials: no sign-in in `auth.json`; the host checks them and says what to run.
    Adc,
    /// A custom local llama-swap server: the setup flow runs on Enter (no key, nothing stored).
    LlamaSwap,
    /// Shown, not sign-in-able (Devin).
    Unsupported,
}

/// One entry of the base list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaseProvider {
    /// The name in the left pane.
    pub label: &'static str,
    /// The Pi built-in provider id of the JSON. `None` for entries Pi cannot use.
    pub pi_provider: Option<&'static str>,
    /// How the entry signs in.
    pub method: Method,
    /// The env var that holds a key for this entry, if any.
    pub env: Option<&'static str>,
    /// One line of help under the entry.
    pub note: &'static str,
}

/// The entries after the JSON file's: the Google routes of this engine (the file is Node spidair's too, and it has no
/// such rows). The last entry of [`BASE`] that the JSON file also holds is `OpenRouter`.
pub const ENGINE_ONLY: usize = 2;

/// The base list: the entries of `config/login-providers.json` in its order, then the [`ENGINE_ONLY`] ones.
pub const BASE: &[BaseProvider] = &[
    BaseProvider {
        label: "Anthropic",
        pi_provider: Some("anthropic"),
        method: Method::OAuth,
        env: None,
        note: "subscription sign-in in the browser",
    },
    BaseProvider {
        label: "Anthropic API",
        pi_provider: Some("anthropic"),
        method: Method::ApiKey,
        env: Some("ANTHROPIC_API_KEY"),
        note: "API key from the Anthropic console",
    },
    BaseProvider {
        label: "OpenAI",
        pi_provider: Some("openai"),
        method: Method::ApiKey,
        env: Some("OPENAI_API_KEY"),
        note: "API key from the OpenAI platform",
    },
    BaseProvider {
        label: "OpenCode Go",
        pi_provider: Some("opencode-go"),
        method: Method::ApiKey,
        env: Some("OPENCODE_API_KEY"),
        note: "OpenCode Zen and Go key",
    },
    BaseProvider {
        label: "llama-swap (local)",
        pi_provider: Some("llama-swap"),
        method: Method::LlamaSwap,
        env: None,
        note: "local llama-swap server on this machine or your network",
    },
    BaseProvider {
        label: "Gemini",
        pi_provider: Some("google"),
        method: Method::ApiKey,
        env: Some("GEMINI_API_KEY"),
        note: "Google AI Studio key",
    },
    BaseProvider {
        label: "Devin",
        pi_provider: None,
        method: Method::Unsupported,
        env: None,
        note: "Devin's public API is a sessions API, not a chat-model endpoint, so spidair cannot use it as a model provider",
    },
    BaseProvider {
        label: "OmniRoute",
        pi_provider: Some("omniroute"),
        method: Method::ApiKey,
        env: Some("OMNIROUTE_API_KEY"),
        note: "key for the OmniRoute gateway; its models are discovered from the gateway",
    },
    BaseProvider {
        label: "OpenRouter",
        pi_provider: Some("openrouter"),
        method: Method::ApiKey,
        env: Some("OPENROUTER_API_KEY"),
        note: "OpenRouter key",
    },
    BaseProvider {
        label: "Google AI subscription (Antigravity)",
        pi_provider: Some("google-antigravity"),
        method: Method::OAuth,
        env: None,
        note: "Google AI subscription sign-in in the browser (Antigravity)",
    },
    BaseProvider {
        label: "Google Cloud Vertex AI (gcloud project)",
        pi_provider: Some("google-vertex"),
        method: Method::Adc,
        env: None,
        note: "uses your gcloud sign-in; add projects with /import-providers",
    },
];

/// The provider id the host's `/login <id>` takes for an entry, or `None` when the entry does not sign in through it
/// (llama-swap, unsupported). Main's `/login` keeps the Anthropic API key as its own provider, `anthropic-api`; the
/// subscription stays `anthropic`.
pub fn login_id(entry: &BaseProvider) -> Option<&'static str> {
    match (entry.method, entry.pi_provider) {
        (Method::ApiKey, Some("anthropic")) => Some("anthropic-api"),
        (Method::OAuth | Method::ApiKey | Method::Adc, provider) => provider,
        (Method::LlamaSwap | Method::Unsupported, _) => None,
    }
}

/// The provider id the host's `/login` takes for the llama-swap row: its setup flow (detect, pick, test, save the URL
/// in the spidair config). Not a [`login_id`]: nothing is stored in `auth.json`, so ctrl+x has nothing to log out of.
pub const LLAMA_SWAP_LOGIN: &str = "llama-swap";

/// What the signed-in marker reads for one entry. Only presence, never a value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignedInFacts {
    /// The entry's env var is set and not empty.
    pub env_set: bool,
    /// `auth.json` holds a credential for the entry's login id.
    pub stored: bool,
    /// The llama-swap URL is saved in the spidair config.
    pub saved_llama_swap: bool,
}

/// Node's `isSignedIn`: unsupported is never signed in; llama-swap is signed in when its URL is saved; otherwise an env
/// var or a stored credential.
pub fn is_signed_in(entry: &BaseProvider, facts: SignedInFacts) -> bool {
    match entry.method {
        // The ADC row's credentials are gcloud's, not the store's: the row only checks them.
        Method::Unsupported | Method::Adc => false,
        Method::LlamaSwap => facts.saved_llama_swap,
        Method::OAuth | Method::ApiKey => facts.env_set || facts.stored,
    }
}

/// The row's action text per method (Node's `ACTION`).
pub fn action_label(method: Method) -> &'static str {
    match method {
        Method::OAuth => "Sign in with your account",
        Method::ApiKey => "Sign in with an API key",
        Method::Adc => "Check gcloud credentials",
        Method::LlamaSwap => "Set up llama-swap",
        Method::Unsupported => "Not available",
    }
}

/// The right-pane help under an entry's row (Node's `entryHelp`).
pub fn entry_help(entry: &BaseProvider) -> Vec<String> {
    let mut lines = Vec::new();
    match entry.method {
        Method::OAuth => lines.push("Your browser opens to sign in. The sign-in is kept in auth.json.".to_owned()),
        Method::ApiKey => {
            lines.push("You are asked for the key. It is kept in auth.json.".to_owned());
            if let Some(env) = entry.env {
                lines.push(format!("Or set {env} in your shell. The key stays out of files."));
            }
        }
        Method::Adc => {
            lines.push("No key is stored: Vertex AI uses your gcloud sign-in.".to_owned());
            lines.push("Enter checks it and says what to run if it is not set.".to_owned());
            lines.push("Add projects with /import-providers.".to_owned());
        }
        Method::LlamaSwap => {
            lines.push("Custom setup, step by step:".to_owned());
            lines
                .push("1. spidair probes the usual local ports (read-only) and reads a running llama-swap.".to_owned());
            lines.push("2. You pick the URL it found, or type your own. Nothing is used before you pick.".to_owned());
            lines.push("3. One connection test calls GET /v1/models.".to_owned());
            lines.push("4. The URL and model names go to your spidair config, not to the repo.".to_owned());
        }
        Method::Unsupported => {}
    }
    lines
}

/// The label of an external provider's single row.
pub const EXTERNAL_ACTION: &str = "Sign in (external provider)";

/// The state column of an external provider's row (no signed-in fact exists: the engine never sees its credentials).
pub const EXTERNAL_STATE: &str = "external";

/// The mark of an external provider's group.
const EXTERNAL_MARK: &str = "◇";

/// One row value of the panel: a base entry or an external provider process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginEntry {
    /// An entry of [`BASE`].
    Base(&'static BaseProvider),
    /// An external provider process, by its configured name.
    External(String),
}

/// The right-pane help of an external provider.
fn external_help(name: &str) -> Vec<String> {
    vec![
        format!("The command comes from ~/.config/spidair/providers.d/{name}.json."),
        "The process asks for what it needs.".to_owned(),
        "Nothing goes to auth.json.".to_owned(),
    ]
}

/// The "add a provider" help, the last group (Node's `ADD_PROVIDER_HELP`).
pub const ADD_PROVIDER_HELP: &[&str] = &[
    "Add a provider by editing the repo:",
    "config/login-providers.json: one entry with label, piProvider, method, env.",
    "piProvider is a Pi built-in id (docs/providers.md).",
    "",
    "Custom OpenAI-compatible endpoint:",
    "config/model-profiles.json: add a providers entry (baseUrl, api, apiKeyEnv)",
    "and profiles for its models. The launcher writes models.json into the",
    "spidair agent dir (SPIDAIR_AGENT_DIR, else ~/.config/spidair/agent).",
    "",
    "External provider process: drop a JSON file in ~/.config/spidair/providers.d/ (name, command, args); see docs/engine/EXTERNAL-PROVIDERS.md.",
    "",
    "Never put a key in these files. Use an env var or /login.",
];

/// The label of the last group.
const ADD_LABEL: &str = "+ Add another provider";

/// One group per entry, in table order, then one per external provider, then the add group. Each entry has one action
/// row (Devin's says "Not available" so Enter can explain it); the help lines follow. `signed_in` holds the labels of
/// the signed-in entries; `external` the names of the external providers.
pub fn groups(signed_in: &[String], external: &[String]) -> Vec<Group<LoginEntry>> {
    let mut groups: Vec<Group<LoginEntry>> = BASE
        .iter()
        .map(|entry| {
            let marked = signed_in.iter().any(|label| label == entry.label);
            Group {
                label: entry.label.to_owned(),
                mark: if marked { "●" } else { "○" }.to_owned(),
                rows: vec![Row {
                    label: action_label(entry.method).to_owned(),
                    detail: String::new(),
                    columns: Some(vec![if marked { "signed in" } else { "not set" }.to_owned()]),
                    footer: Some(entry.note.to_owned()),
                    favorite: false,
                    mark: " ".to_owned(),
                    dim: false,
                    search: entry.label.to_lowercase(),
                    value: LoginEntry::Base(entry),
                }],
                help: entry_help(entry),
            }
        })
        .collect();
    groups.extend(external.iter().map(|name| Group {
        label: name.clone(),
        mark: EXTERNAL_MARK.to_owned(),
        rows: vec![Row {
            label: EXTERNAL_ACTION.to_owned(),
            detail: String::new(),
            columns: Some(vec![EXTERNAL_STATE.to_owned()]),
            footer: Some("runs its own sign-in; the engine never sees the credentials".to_owned()),
            favorite: false,
            mark: " ".to_owned(),
            dim: false,
            search: name.to_lowercase(),
            value: LoginEntry::External(name.clone()),
        }],
        help: external_help(name),
    }));
    groups.push(Group {
        label: ADD_LABEL.to_owned(),
        mark: " ".to_owned(),
        rows: Vec::new(),
        help: ADD_PROVIDER_HELP.iter().map(|line| (*line).to_owned()).collect(),
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_matches_the_json_file() {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../../../../config/login-providers.json")).expect("valid JSON");
        let items = raw["providers"].as_array().expect("providers array");
        assert_eq!(
            items.len() + ENGINE_ONLY,
            BASE.len(),
            "the file's entries, then the engine-only ones"
        );
        for (entry, item) in BASE.iter().zip(items) {
            let text = |field: &str| item[field].as_str().map(str::to_owned);
            assert_eq!(Some(entry.label.to_owned()), text("label"), "label");
            assert_eq!(
                entry.pi_provider.map(str::to_owned),
                text("piProvider"),
                "{}: piProvider",
                entry.label
            );
            let method = match text("method").as_deref() {
                Some("oauth") => Method::OAuth,
                Some("api_key") => Method::ApiKey,
                Some("llama-swap") => Method::LlamaSwap,
                Some("unsupported") => Method::Unsupported,
                other => panic!("{}: unknown method {other:?}", entry.label),
            };
            assert_eq!(entry.method, method, "{}: method", entry.label);
            assert_eq!(entry.env.map(str::to_owned), text("env"), "{}: env", entry.label);
            assert_eq!(Some(entry.note.to_owned()), text("note"), "{}: note", entry.label);
        }
    }

    #[test]
    fn the_login_ids_are_main_s_provider_ids() {
        let ids: Vec<Option<&str>> = BASE.iter().map(login_id).collect();
        assert_eq!(
            ids,
            [
                Some("anthropic"),
                Some("anthropic-api"),
                Some("openai"),
                Some("opencode-go"),
                None,
                Some("google"),
                None,
                Some("omniroute"),
                Some("openrouter"),
                Some("google-antigravity"),
                Some("google-vertex"),
            ]
        );
    }

    #[test]
    fn the_marker_follows_node_is_signed_in() {
        let oauth = &BASE[0];
        let llama = &BASE[4];
        let devin = &BASE[6];
        let stored = SignedInFacts {
            stored: true,
            ..SignedInFacts::default()
        };
        assert!(is_signed_in(oauth, stored));
        assert!(!is_signed_in(oauth, SignedInFacts::default()));
        let env = SignedInFacts {
            env_set: true,
            ..SignedInFacts::default()
        };
        assert!(is_signed_in(&BASE[2], env));
        assert!(!is_signed_in(llama, env), "llama-swap ignores env and stored");
        assert!(is_signed_in(
            llama,
            SignedInFacts {
                saved_llama_swap: true,
                ..SignedInFacts::default()
            }
        ));
        let everything = SignedInFacts {
            env_set: true,
            stored: true,
            saved_llama_swap: true,
        };
        assert!(!is_signed_in(devin, everything), "unsupported is never signed in");
    }

    #[test]
    fn groups_follow_the_table_with_the_marker_and_the_add_group() {
        let signed = vec!["OpenAI".to_owned()];
        let groups = groups(&signed, &[]);
        assert_eq!(groups.len(), BASE.len() + 1);
        assert_eq!(groups[2].mark, "●");
        assert_eq!(groups[0].mark, "○");
        assert_eq!(groups[1].rows[0].label, "Sign in with an API key");
        assert_eq!(
            groups[6].rows[0].label, "Not available",
            "Devin's row exists so Enter can explain it"
        );
        assert_eq!(groups.last().map(|g| g.label.as_str()), Some(ADD_LABEL));
        assert!(groups.last().is_some_and(|g| g.rows.is_empty()));
    }

    #[test]
    fn external_groups_sit_between_the_base_entries_and_the_add_group() {
        let names = vec!["fake".to_owned(), "other".to_owned()];
        let groups = groups(&[], &names);
        assert_eq!(groups.len(), BASE.len() + 3);
        let fake = &groups[BASE.len()];
        assert_eq!(fake.label, "fake");
        assert_eq!(fake.mark, "◇");
        assert_eq!(fake.rows.len(), 1);
        assert_eq!(fake.rows[0].label, EXTERNAL_ACTION);
        assert_eq!(fake.rows[0].columns.as_deref(), Some(&[EXTERNAL_STATE.to_owned()][..]));
        assert_eq!(fake.rows[0].value, LoginEntry::External("fake".into()));
        assert!(fake.help.iter().any(|l| l.contains("providers.d/fake.json")));
        assert_eq!(groups[BASE.len() + 1].label, "other");
        assert_eq!(groups.last().map(|g| g.label.as_str()), Some(ADD_LABEL));
    }

    #[test]
    fn the_add_help_names_external_providers() {
        let shown = groups(&[], &[]).pop().expect("the add group");
        assert_eq!(shown.label, ADD_LABEL);
        assert!(
            shown
                .help
                .iter()
                .any(|l| l.contains("docs/engine/EXTERNAL-PROVIDERS.md")),
            "{:?}",
            shown.help
        );
    }
}
