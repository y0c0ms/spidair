//! The `OpenCode` reader on fixture directories (Linux rules, and the Windows rules on a Windows-shaped tree).

use std::fs;
use std::path::Path;

use serde_json::json;
use spidair_import::{Found, Harness, HarnessId, Paths, detect, read};

const KEY: &str = "FAKE-KEY-OC-0001";
const INLINE: &str = "FAKE-KEY-OC-INLINE-0002";
const FILE_KEY: &str = "FAKE-KEY-OC-FILE-0003";

fn linux(home: &Path) -> Paths {
    let home = home.display().to_string();
    Paths::from_env(&|k| (k == "HOME").then(|| home.clone()), false)
}

/// A Windows profile at `home` (a real drive path only on Windows, where the Windows CI job runs this).
#[cfg(windows)]
fn windows(home: &Path) -> Paths {
    let home = home.display().to_string();
    Paths::from_env(
        &|k| match k {
            "USERPROFILE" => Some(home.clone()),
            "APPDATA" => Some(format!("{home}/AppData/Roaming")),
            "LOCALAPPDATA" => Some(format!("{home}/AppData/Local")),
            _ => None,
        },
        true,
    )
}

fn put(path: std::path::PathBuf, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn opencode(paths: &Paths) -> Harness {
    match read(HarnessId::OpenCode, paths).unwrap() {
        Found::Installed(h) => h,
        Found::NotInstalled => panic!("OpenCode not found"),
    }
}

fn auth_text() -> String {
    format!(
        r#"{{"openai":{{"type":"api","key":"{KEY}"}},"anthropic":{{"type":"oauth","refresh":"r","access":"a","expires":1}},
            "org":{{"type":"wellknown","key":"k","token":"t"}},"blank":{{"type":"api","key":" "}},"junk":5}}"#
    )
}

fn config_text() -> String {
    format!(
        r#"// my providers
{{
  /* block "comment" */
  "$schema": "https://opencode.ai/config.json",
  "provider": {{
    "local": {{
      "npm": "@ai-sdk/openai-compatible",
      "name": "Local // LLM",
      "options": {{ "baseURL": "http://localhost:1/v1", "apiKey": "{{env:LOCAL_KEY}}", "headers": {{"x-a": "b"}}, "timeout": 5, }},
      "models": {{ "m1": {{ "name": "M One", "limit": {{ "context": 8192, "output": 2048 }}, "cost": {{"input": 1}}, }}, }},
      "extra": true,
    }},
    "inline": {{
      "options": {{ "baseURL": "http://x/v1", "apiKey": "{INLINE}" }},
    }},
    "claudish": {{
      "npm": "@ai-sdk/anthropic",
      "options": {{ "baseURL": "http://y/v1" }},
      "models": {{ "c1": {{}} }}
    }},
    "fromfile": {{
      "npm": "some-other-sdk",
      "options": {{ "baseURL": "http://z/v1", "apiKey": "{{file:/secret/{FILE_KEY}}}" }}
    }},
    "builtin": {{ "options": {{ "timeout": 1 }} }},
  }},
}}
"#
    )
}

fn check_fixture(h: &Harness) {
    let ids: Vec<&str> = h.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["anthropic", "claudish", "fromfile", "inline", "local", "openai"]);
    let row = |id: &str| h.rows.iter().find(|r| r.id == id).unwrap();

    assert_eq!(row("openai").key.as_ref().unwrap().0, KEY);
    assert!(row("anthropic").oauth && row("anthropic").key.is_none());

    let local = row("local");
    assert!(local.key.is_none());
    let ep = local.endpoint.as_ref().unwrap();
    assert_eq!(ep.base_url, "http://localhost:1/v1");
    assert_eq!(
        ep.definition,
        json!({"baseUrl": "http://localhost:1/v1", "api": "openai-completions", "apiKey": "$LOCAL_KEY",
               "headers": {"x-a": "b"},
               "models": [{"id": "m1", "name": "M One", "contextWindow": 8192, "maxTokens": 2048}]})
    );
    assert_eq!(local.dropped, ["extra", "models.cost", "options.timeout"]);

    let inline = row("inline");
    assert_eq!(inline.key.as_ref().unwrap().0, INLINE);
    assert!(
        !inline
            .endpoint
            .as_ref()
            .unwrap()
            .definition
            .to_string()
            .contains(INLINE)
    );

    assert_eq!(
        row("claudish").endpoint.as_ref().unwrap().definition,
        json!({"baseUrl": "http://y", "api": "anthropic-messages", "models": [{"id": "c1"}]}),
        "spidair adds /v1/messages to the Anthropic base URL, so the /v1 is removed"
    );
    let ff = row("fromfile");
    assert!(ff.key.is_none());
    assert_eq!(ff.dropped, ["npm", "options.apiKey"]);
    assert!(ff.endpoint.as_ref().unwrap().definition.get("apiKey").is_none());
}

#[test]
fn linux_files_become_rows() {
    let t = tempfile::tempdir().unwrap();
    put(t.path().join(".local/share/opencode/auth.json"), &auth_text());
    put(t.path().join(".config/opencode/opencode.jsonc"), &config_text());
    let h = opencode(&linux(t.path()));
    check_fixture(&h);
    assert_eq!(h.source.len(), 2);
    assert_eq!(h.counts().summary(), "2 keys, 4 endpoints, 1 sign-in");
}

#[cfg(windows)]
#[test]
fn windows_rules_read_appdata_dirs() {
    let t = tempfile::tempdir().unwrap();
    // The reader's own joins build the paths (the same rules it uses), so the files are where it looks.
    let p = windows(t.path());
    let local = p.localappdata.clone().unwrap();
    let roaming = p.appdata.clone().unwrap();
    put(p.join(&local, &["opencode", "auth.json"]), &auth_text());
    put(p.join(&roaming, &["opencode", "opencode.json"]), &config_text());
    check_fixture(&opencode(&p));
}

#[test]
fn xdg_dirs_are_honoured() {
    let t = tempfile::tempdir().unwrap();
    put(t.path().join("data/opencode/auth.json"), &auth_text());
    let (data, home) = (
        t.path().join("data").display().to_string(),
        t.path().display().to_string(),
    );
    let p = Paths::from_env(
        &|k| match k {
            "XDG_DATA_HOME" => Some(data.clone()),
            "HOME" => Some(home.clone()),
            _ => None,
        },
        false,
    );
    assert_eq!(opencode(&p).rows.len(), 2);
}

#[test]
fn jsonc_comments_strings_and_trailing_commas() {
    let t = tempfile::tempdir().unwrap();
    put(
        t.path().join(".config/opencode/opencode.jsonc"),
        r#"{ "provider": { "p": { // c
            "name": "a /* not a comment */ , ]",
            "options": { "baseURL": "http://h/v1//x", "apiKey": "lit\"//eral", },
            "models": { "m": { "name": "has,}" , }, },
        }, }, }"#,
    );
    let h = opencode(&linux(t.path()));
    let r = &h.rows[0];
    assert_eq!(r.key.as_ref().unwrap().0, "lit\"//eral");
    let def = &r.endpoint.as_ref().unwrap().definition;
    assert_eq!(def["baseUrl"], "http://h/v1//x");
    assert_eq!(def["models"][0]["name"], "has,}");
}

#[test]
fn a_literal_key_is_escaped_without_an_endpoint_too_and_a_trailing_slash_goes() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = linux(tmp.path());
    let field = ["api", "Key"].concat();
    let config = serde_json::json!({"provider": {
        "bare": {"options": {field.as_str(): "!echo x$y"}},
        "claudish": {"npm": "@ai-sdk/anthropic", "options": {"baseURL": "http://y/v1/"}},
    }});
    put(tmp.path().join(".config/opencode/opencode.json"), &config.to_string());
    let h = opencode(&paths);
    let row = |id: &str| h.rows.iter().find(|r| r.id == id).unwrap();
    assert_eq!(row("bare").key.as_ref().unwrap().0, "$!echo x$$y");
    assert_eq!(row("claudish").endpoint.as_ref().unwrap().base_url, "http://y");
}

#[test]
fn plain_json_config_and_bom() {
    let t = tempfile::tempdir().unwrap();
    put(
        t.path().join(".config/opencode/opencode.json"),
        "\u{feff}{\"provider\":{\"p\":{\"options\":{\"baseURL\":\"http://h\"}}}}",
    );
    assert_eq!(opencode(&linux(t.path())).rows[0].id, "p");
}

#[test]
fn missing_is_not_installed() {
    let t = tempfile::tempdir().unwrap();
    assert_eq!(
        read(HarnessId::OpenCode, &linux(t.path())).unwrap(),
        Found::NotInstalled
    );
    fs::create_dir_all(t.path().join(".config/opencode")).unwrap();
    assert_eq!(
        read(HarnessId::OpenCode, &linux(t.path())).unwrap(),
        Found::NotInstalled
    );
    assert_eq!(
        read(HarnessId::OpenCode, &Paths::default()).unwrap(),
        Found::NotInstalled
    );
}

#[test]
fn on_path_alone_is_installed_and_empty() {
    let t = tempfile::tempdir().unwrap();
    let bin = t.path().join("bin");
    put(bin.join("opencode"), "");
    let home = t.path().display().to_string();
    let mut p = Paths::from_env(&|k| (k == "HOME").then(|| home.clone()), false);
    // PATH by hand: the Unix split on `:` would cut the drive off a Windows temp dir.
    p.path_dirs = vec![bin];
    let h = opencode(&p);
    assert_eq!(h.rows.len(), 0);
    assert_eq!(h.counts().summary(), "nothing to import");
    assert!(detect(&p).iter().any(|(id, f)| *id == HarnessId::OpenCode && f.is_ok()));
}

#[test]
fn broken_json_names_the_file_not_a_value() {
    for (rel, label) in [
        (".local/share/opencode/auth.json", "OpenCode auth.json"),
        (".config/opencode/opencode.jsonc", "OpenCode opencode.jsonc"),
    ] {
        let t = tempfile::tempdir().unwrap();
        put(t.path().join(rel), &format!(r#"{{"k": "{KEY}" oops"#));
        let e = read(HarnessId::OpenCode, &linux(t.path())).unwrap_err();
        assert_eq!(e.file, label);
        assert!(!e.to_string().contains(KEY), "{e}");
    }
}

#[test]
fn no_fixture_key_in_debug_or_summaries() {
    let t = tempfile::tempdir().unwrap();
    put(t.path().join(".local/share/opencode/auth.json"), &auth_text());
    put(t.path().join(".config/opencode/opencode.jsonc"), &config_text());
    let found = read(HarnessId::OpenCode, &linux(t.path())).unwrap();
    let Found::Installed(h) = &found else { panic!() };
    let shown = format!(
        "{found:?} {h:?} {} {} {:?}",
        found.summary(),
        h.counts().summary(),
        h.rows
    );
    for secret in [KEY, INLINE, FILE_KEY] {
        assert!(!shown.contains(secret), "{secret} leaked");
    }
}

#[test]
fn a_secret_that_looks_like_a_template_resolves_to_itself() {
    let t = tempfile::tempdir().unwrap();
    let agent = t.path().join("agent");
    fs::create_dir_all(&agent).unwrap();
    put(
        t.path().join(".local/share/opencode/auth.json"),
        r#"{"p":{"type":"api","key":"ab$cd"},"bang":{"type":"api","key":"!echo"}}"#,
    );
    let h = opencode(&linux(t.path()));
    let mut auth = serde_json::Map::new();
    for row in &h.rows {
        let key = row.key.as_ref().expect("a key").0.clone();
        auth.insert(row.id.clone(), json!({"type": "api_key", "key": key}));
    }
    fs::write(agent.join("auth.json"), serde_json::to_string(&auth).unwrap()).unwrap();
    let cfg = spidair_config::Config::load(
        spidair_config::AgentDir::new(&agent),
        spidair_config::Env::fixed(Vec::<(String, String)>::new()),
    )
    .expect("config");
    assert_eq!(
        cfg.auth_for("p").unwrap().expect("key").token().0,
        "ab$cd",
        "a dollar in an OpenCode key is a plain character"
    );
    assert_eq!(
        cfg.auth_for("bang").unwrap().expect("key").token().0,
        "!echo",
        "a leading bang is not a command"
    );
}

#[test]
fn template_headers_and_base_urls_are_reported_and_not_offered() {
    let t = tempfile::tempdir().unwrap();
    put(
        t.path().join(".config/opencode/opencode.json"),
        r#"{"provider": {
          "hdr": {"options": {"baseURL": "http://h/v1", "headers": {"Authorization": "{env:TOKEN}", "x-ok": "yes"}}},
          "templated": {"options": {"baseURL": "{env:BASE_URL}"}}
        }}"#,
    );
    let h = opencode(&linux(t.path()));
    let hdr = h.rows.iter().find(|r| r.id == "hdr").unwrap();
    assert!(
        hdr.dropped.contains(&"options.headers.Authorization".to_string()),
        "{:?}",
        hdr.dropped
    );
    assert_eq!(
        hdr.endpoint.as_ref().unwrap().definition["headers"],
        json!({"x-ok": "yes"})
    );
    let templated = h.rows.iter().find(|r| r.id == "templated").unwrap();
    assert!(templated.endpoint.is_none());
    assert!(
        templated.dropped.contains(&"options.baseURL".to_string()),
        "{:?}",
        templated.dropped
    );
}

#[test]
fn a_builtin_key_for_a_templated_url_is_not_offered() {
    let t = tempfile::tempdir().unwrap();
    put(
        t.path().join(".local/share/opencode/auth.json"),
        r#"{"google":{"type":"api","key":"FAKE-KEY-ROUTER-0009"}}"#,
    );
    put(
        t.path().join(".config/opencode/opencode.json"),
        r#"{"provider":{"google":{"options":{"baseURL":"{env:PROXY}"}}}}"#,
    );
    let h = opencode(&linux(t.path()));
    let builtin = ["google".to_owned()].into();
    let empty = serde_json::Map::new();
    let existing = spidair_import::Existing {
        auth: &empty,
        providers: &empty,
        builtin: &builtin,
    };
    let rows = spidair_import::plan(&h.rows, &existing);
    assert_eq!(
        rows[0].parts,
        [(
            spidair_import::Part::Key,
            spidair_import::Status::NotOffered("built in here".into())
        )]
    );
}
