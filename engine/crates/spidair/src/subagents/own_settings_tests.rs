//! A `subagents` key of the agent dir's own settings file takes effect (#63).

use spidair_subagents::settings::Mode;

use super::*;

#[test]
fn a_subagent_key_of_the_agent_dirs_settings_takes_effect() {
    let home = tempfile::tempdir().expect("home");
    let base = home.path().join(".config").join("spidair");
    let agent = base.join("agent");
    std::fs::create_dir_all(&agent).expect("dirs");
    let shared = base.join("config.json");
    let own = agent.join("settings.json");
    let write = |path: &Path, text: &str| std::fs::write(path, text).expect("write");
    write(
        &shared,
        r#"{"subagents": {"mode": "lead", "maxActiveRuns": 100, "defaultModel": "a/panel"}}"#,
    );
    write(
        &own,
        r#"{"theme": "x", "subagents": {"maxActiveRuns": 2, "defaultModel": "b/old"}}"#,
    );
    let home_var = home.path().to_string_lossy().into_owned();
    let env = Env::fixed([("HOME", home_var.clone())]);
    let settings = subagent_settings(&env, None);
    assert_eq!(settings.max_active_runs, 2, "the user's key is over the shared file's");
    assert_eq!(
        settings.default_model.as_deref(),
        Some("a/panel"),
        "what /model wrote stays"
    );
    assert!(matches!(settings.mode, Mode::Lead), "other keys stay");

    // Without a shared file the user's keys are all there is; without either, the defaults.
    std::fs::remove_file(&shared).expect("remove");
    let settings = subagent_settings(&env, None);
    assert_eq!(
        (settings.max_active_runs, settings.default_model.as_deref()),
        (2, Some("b/old"))
    );
    assert_eq!(subagent_settings_found(&env, None).1.as_deref(), Some(shared.as_path()));
    write(&own, "{}");
    assert_eq!(
        subagent_settings_found(&env, None),
        (Settings::default(), None),
        "no file is named for defaults"
    );

    // A file named by hand is the whole answer.
    let named = base.join("named.json");
    write(&named, r#"{"subagents": {"maxActiveRuns": 7}}"#);
    write(&own, r#"{"subagents": {"maxActiveRuns": 2}}"#);
    let env = Env::fixed([
        ("HOME", home_var),
        ("SPIDAIR_CONFIG", named.to_string_lossy().into_owned()),
    ]);
    assert_eq!(subagent_settings(&env, None).max_active_runs, 7);
}
