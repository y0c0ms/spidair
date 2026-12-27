//! The Pi reader on fixture directories.

use std::fs;
use std::path::Path;

use spidair_import::{Existing, Found, Harness, HarnessId, Part, Paths, Secret, Status, detect, plan, read};

const KEY: &str = "FAKE-KEY-PI-0001";
const INLINE: &str = "FAKE-KEY-PI-INLINE-0002";

fn paths(home: &Path) -> Paths {
    let home = home.display().to_string();
    Paths::from_env(&|k| (k == "HOME").then(|| home.clone()), false)
}

fn agent(home: &Path) -> std::path::PathBuf {
    let d = home.join(".pi").join("agent");
    fs::create_dir_all(&d).unwrap();
    d
}

fn pi(paths: &Paths) -> Harness {
    match read(HarnessId::Pi, paths).unwrap() {
        Found::Installed(h) => h,
        Found::NotInstalled => panic!("Pi not found"),
    }
}

fn fixture(home: &Path) {
    let d = agent(home);
    fs::write(
        d.join("auth.json"),
        format!(r#"{{"openai":{{"type":"api_key","key":"{KEY}"}},"anthropic":{{"type":"oauth","access":"x"}},"blank":{{"type":"api_key","key":" "}},"junk":5}}"#),
    )
    .unwrap();
    fs::write(
        d.join("models.json"),
        format!(
            r#"{{"providers":{{
              "local":{{"baseUrl":"http://localhost:1/v1","api":"openai-completions","apiKey":"$LOCAL_KEY","weird":1,
                       "models":[{{"id":"m1","extra":true,"contextWindow":8192}}]}},
              "inline":{{"baseUrl":"http://x/v1","apiKey":"{INLINE}"}},
              "cmd":{{"baseUrl":"http://y/v1","apiKey":"!pass show y"}},
              "openai":{{"headers":{{"a":"b"}}}}
            }}}}"#
        ),
    )
    .unwrap();
}

#[test]
fn missing_dir_is_not_installed() {
    let t = tempfile::tempdir().unwrap();
    assert_eq!(read(HarnessId::Pi, &paths(t.path())).unwrap(), Found::NotInstalled);
    fs::create_dir_all(t.path().join(".pi/agent")).unwrap();
    assert_eq!(
        read(HarnessId::Pi, &paths(t.path())).unwrap(),
        Found::NotInstalled,
        "dir without files"
    );
}

#[test]
fn reads_keys_oauth_and_endpoints() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let h = pi(&paths(t.path()));
    let ids: Vec<&str> = h.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["anthropic", "cmd", "inline", "local", "openai"]);
    let row = |id: &str| h.rows.iter().find(|r| r.id == id).unwrap();
    assert!(row("anthropic").oauth && row("anthropic").key.is_none());
    assert_eq!(row("openai").key, Some(Secret(KEY.into())));
    assert!(
        row("openai").endpoint.is_none(),
        "no baseUrl: a built-in override, not an endpoint"
    );
    assert_eq!(h.counts().summary(), "2 keys, 3 endpoints, 1 sign-in");
    assert_eq!(h.source.len(), 2);
}

#[test]
fn env_reference_stays_in_the_definition() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let h = pi(&paths(t.path()));
    let local = h.rows.iter().find(|r| r.id == "local").unwrap();
    assert!(local.key.is_none());
    let e = local.endpoint.as_ref().unwrap();
    assert_eq!(e.base_url, "http://localhost:1/v1");
    assert_eq!(e.definition["apiKey"], "$LOCAL_KEY");
    let cmd = h.rows.iter().find(|r| r.id == "cmd").unwrap();
    assert_eq!(cmd.endpoint.as_ref().unwrap().definition["apiKey"], "!pass show y");
}

#[test]
fn literal_key_goes_to_key_and_never_stays_in_the_definition() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let h = pi(&paths(t.path()));
    let inline = h.rows.iter().find(|r| r.id == "inline").unwrap();
    assert_eq!(inline.key, Some(Secret(INLINE.into())));
    assert!(inline.endpoint.as_ref().unwrap().definition.get("apiKey").is_none());
}

#[test]
fn harness_only_fields_are_dropped_and_listed_sorted() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let h = pi(&paths(t.path()));
    let local = h.rows.iter().find(|r| r.id == "local").unwrap();
    assert_eq!(local.dropped, ["models.extra", "weird"]);
    let def = &local.endpoint.as_ref().unwrap().definition;
    assert!(def.get("weird").is_none());
    assert_eq!(def["models"][0]["contextWindow"], 8192);
    assert!(def["models"][0].get("extra").is_none());
}

#[test]
fn byte_order_mark_is_tolerated() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    let mut body = vec![0xEF, 0xBB, 0xBF];
    body.extend_from_slice(format!(r#"{{"openai":{{"type":"api_key","key":"{KEY}"}}}}"#).as_bytes());
    fs::write(d.join("auth.json"), body).unwrap();
    assert_eq!(pi(&paths(t.path())).counts().keys, 1);
}

#[test]
fn only_models_json_counts_as_installed() {
    let t = tempfile::tempdir().unwrap();
    fs::write(agent(t.path()).join("models.json"), "{}").unwrap();
    assert_eq!(pi(&paths(t.path())).counts().summary(), "nothing to import");
}

#[test]
fn pi_agent_dir_override_is_used() {
    let t = tempfile::tempdir().unwrap();
    let custom = t.path().join("elsewhere");
    fs::create_dir_all(&custom).unwrap();
    fs::write(
        custom.join("auth.json"),
        format!(r#"{{"openai":{{"type":"api_key","key":"{KEY}"}}}}"#),
    )
    .unwrap();
    let (home, dir) = (t.path().display().to_string(), custom.display().to_string());
    let p = Paths::from_env(
        &|k| match k {
            "HOME" => Some(home.clone()),
            "PI_CODING_AGENT_DIR" => Some(dir.clone()),
            _ => None,
        },
        false,
    );
    assert_eq!(pi(&p).counts().keys, 1);
}

#[test]
fn broken_json_is_an_error_naming_the_file_not_a_panic() {
    let t = tempfile::tempdir().unwrap();
    fs::write(agent(t.path()).join("auth.json"), format!("{{ \"k\": \"{KEY}\" ")).unwrap();
    let err = read(HarnessId::Pi, &paths(t.path())).unwrap_err();
    assert_eq!(err.to_string(), "Pi auth.json: not valid JSON");
    assert!(!format!("{err:?}").contains(KEY));
    let all = detect(&paths(t.path()));
    assert!(all.iter().any(|(id, r)| *id == HarnessId::Pi && r.is_err()));
    assert_eq!(all.len(), 5);
}

#[test]
fn debug_and_summaries_never_show_a_key() {
    let t = tempfile::tempdir().unwrap();
    fixture(t.path());
    let found = read(HarnessId::Pi, &paths(t.path())).unwrap();
    let all = detect(&paths(t.path()));
    let shown = format!(
        "{found:?} {all:?} {} {}",
        found.summary(),
        Found::NotInstalled.summary()
    );
    for secret in [KEY, INLINE] {
        assert!(!shown.contains(secret), "{secret} leaked");
    }
    assert!(shown.contains("Secret(***)"));
    assert_eq!(Found::NotInstalled.summary(), "not installed");
}

/// Windows PowerShell 5.1 writes UTF-16LE with a byte order mark (`Out-File`, `>`): the same two files read the same.
#[test]
fn a_utf16_auth_and_models_file_from_powershell_reads_like_utf8() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    let utf16le = |text: &str| -> Vec<u8> {
        [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect()
    };
    let auth = format!(r#"{{"openai":{{"type":"api_key","key":"{KEY}"}}}}"#);
    fs::write(d.join("auth.json"), utf16le(&auth)).unwrap();
    let models =
        r#"{"providers":{"local":{"baseUrl":"http://localhost:1/v1","apiKey":"$LOCAL_KEY","models":[{"id":"m"}]}}}"#;
    fs::write(d.join("models.json"), utf16le(models)).unwrap();
    let h = pi(&paths(t.path()));
    let row = |id: &str| {
        h.rows
            .iter()
            .find(|r| r.id == id)
            .unwrap_or_else(|| panic!("{id}: {:?}", h.rows))
    };
    assert_eq!(row("openai").key, Some(Secret(KEY.into())));
    let endpoint = row("local").endpoint.as_ref().expect("the local endpoint");
    assert_eq!(endpoint.base_url, "http://localhost:1/v1");
}

#[test]
fn a_models_file_with_comments_reads_and_keeps_the_auth_keys() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    fs::write(
        d.join("auth.json"),
        format!(r#"{{"openai":{{"type":"api_key","key":"{KEY}"}}}}"#),
    )
    .unwrap();
    fs::write(
        d.join("models.json"),
        r#"// my providers
{
  "providers": {
    /* block */ "local": {"baseUrl": "http://localhost:1/v1", "api": "openai-completions", "models": [{"id": "m1"}]},
  },
}
"#,
    )
    .unwrap();
    let h = pi(&paths(t.path()));
    assert_eq!(h.counts().keys, 1);
    assert_eq!(h.counts().endpoints, 1);
}

#[test]
fn header_and_url_templates_are_reported_not_sent_literally() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    fs::write(
        d.join("models.json"),
        r#"{"providers": {
          "local": {"baseUrl": "http://localhost:1/v1", "api": "openai-completions",
                    "headers": {"x-key": "$TOKEN", "cmd": "!pass show", "ok": "yes"}},
          "templated": {"baseUrl": "$BASE_URL", "api": "openai-completions"}
        }}"#,
    )
    .unwrap();
    let h = pi(&paths(t.path()));
    let local = h.rows.iter().find(|r| r.id == "local").unwrap();
    assert_eq!(local.dropped, ["headers.cmd", "headers.x-key"]);
    let def = &local.endpoint.as_ref().unwrap().definition;
    assert_eq!(def["headers"], serde_json::json!({"ok": "yes"}));
    let templated = h.rows.iter().find(|r| r.id == "templated").unwrap();
    assert!(templated.endpoint.is_none(), "a template URL is not offered");
    assert!(
        templated.dropped.contains(&"baseUrl".to_string()),
        "{:?}",
        templated.dropped
    );
}

/// The key status of each row of `h` as the import plans it into an empty agent directory with `google` built in.
fn key_statuses(h: &Harness) -> Vec<(String, Option<Status>)> {
    let builtin = ["google".to_owned()].into();
    let empty = serde_json::Map::new();
    let existing = Existing {
        auth: &empty,
        providers: &empty,
        builtin: &builtin,
    };
    plan(&h.rows, &existing)
        .into_iter()
        .map(|row| {
            let key = row.parts.into_iter().find(|(part, _)| *part == Part::Key);
            (row.id, key.map(|(_, status)| status))
        })
        .collect()
}

#[test]
fn a_builtin_key_for_a_templated_url_is_not_offered() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    fs::write(
        d.join("auth.json"),
        format!(r#"{{"google":{{"type":"api_key","key":"{KEY}"}},"router":{{"type":"api_key","key":"{INLINE}"}}}}"#),
    )
    .unwrap();
    fs::write(
        d.join("models.json"),
        r#"{"providers":{"google":{"baseUrl":"$PROXY","api":"openai-completions"},
            "router":{"baseUrl":"$ROUTER","api":"openai-completions"}}}"#,
    )
    .unwrap();
    assert_eq!(
        key_statuses(&pi(&paths(t.path()))),
        [
            ("google".to_owned(), Some(Status::NotOffered("built in here".into()))),
            // Not built in: nothing sends it anywhere but where the user's own definition says.
            ("router".to_owned(), Some(Status::New)),
        ]
    );
}

#[test]
fn a_builtin_key_whose_override_drops_something_else_is_offered() {
    let t = tempfile::tempdir().unwrap();
    let d = agent(t.path());
    fs::write(
        d.join("auth.json"),
        format!(r#"{{"google":{{"type":"api_key","key":"{KEY}"}}}}"#),
    )
    .unwrap();
    fs::write(d.join("models.json"), r#"{"providers":{"google":{"weird":1}}}"#).unwrap();
    assert_eq!(
        key_statuses(&pi(&paths(t.path()))),
        [("google".to_owned(), Some(Status::New))]
    );
}

/// Pi reads a key of its `auth.json` by the rules spidair has (`$NAME` is a variable, `$$` a dollar, a leading `!` a command:
/// Pi's `resolveConfigValue`), so the import copies it as it stands: escaping it would send the name instead of the key.
#[test]
fn a_pi_key_keeps_the_meaning_it_has_in_pi() {
    let t = tempfile::tempdir().unwrap();
    fs::write(
        agent(t.path()).join("auth.json"),
        r#"{"named":{"type":"api_key","key":"$PI_KEY"},"dollar":{"type":"api_key","key":"ab$$cd"}}"#,
    )
    .unwrap();
    let mut auth = serde_json::Map::new();
    let h = pi(&paths(t.path()));
    for row in &h.rows {
        let key = row.key.as_ref().expect("a key").0.clone();
        auth.insert(row.id.clone(), serde_json::json!({"type": "api_key", "key": key}));
    }
    let spidair = t.path().join("spidair-agent");
    fs::create_dir_all(&spidair).unwrap();
    fs::write(spidair.join("auth.json"), serde_json::to_string(&auth).unwrap()).unwrap();
    let cfg = spidair_config::Config::load(
        spidair_config::AgentDir::new(&spidair),
        spidair_config::Env::fixed([("PI_KEY", KEY)]),
    )
    .expect("config");
    assert_eq!(cfg.auth_for("named").unwrap().expect("key").token().0, KEY);
    assert_eq!(cfg.auth_for("dollar").unwrap().expect("key").token().0, "ab$cd");
}
