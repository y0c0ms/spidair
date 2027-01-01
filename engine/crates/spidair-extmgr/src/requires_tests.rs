use super::*;
use crate::discover::Loaded;

fn ext(id: &str, requires: &[&str]) -> Scanned {
    let manifest = Manifest::parse(
        &format!(
            "id = \"{id}\"\nname = \"n\"\nversion = \"1.0.0\"\napi = \"^1\"\ndefault_on = true\ndescription = \"d\"\nrequires = {requires:?}\n"
        ),
        "t",
    )
    .expect("manifest");
    Scanned {
        dir: id.into(),
        file: format!("{id}/extension.toml"),
        loaded: Ok(Loaded { manifest, schema: None }),
    }
}

/// `(state, message)` of each extension, in the order given.
fn run(user: &[Scanned], disabled: &[&str], compiled: &[&str]) -> Vec<(ExtState, String)> {
    let config = ExtConfig {
        disabled: disabled.iter().map(|d| (*d).to_owned()).collect(),
        ..ExtConfig::default()
    };
    resolve(&[], user, &config, &Version::new(1, 0, 0), compiled)
        .into_iter()
        .map(|e| (e.state, e.message.unwrap_or_default()))
        .collect()
}

#[test]
fn an_unmet_requirement_holds_off_the_whole_chain() {
    let user = [ext("a", &["b"]), ext("b", &["c"]), ext("c", &[])];
    let all = ["a", "b", "c"];
    assert!(run(&user, &[], &all).iter().all(|(s, _)| *s == ExtState::Active));
    let off = run(&user, &["c"], &all);
    assert_eq!(off[0], (ExtState::Disabled, "needs b, which is off".into()));
    assert_eq!(off[1], (ExtState::Disabled, "needs c, which is off".into()));
    assert_eq!(off[2], (ExtState::Disabled, String::new()));
}

#[test]
fn a_missing_or_unbuilt_requirement_is_named() {
    let missing = run(&[ext("a", &["voice"])], &[], &["a"]);
    assert_eq!(missing[0].1, "needs voice, which is not installed");
    let unbuilt = run(&[ext("a", &["b"]), ext("b", &[])], &[], &["a"]);
    assert_eq!(unbuilt[0].0, ExtState::Disabled);
    assert!(unbuilt[0].1.contains("spidair ext build"), "{}", unbuilt[0].1);
}

#[test]
fn a_requires_cycle_is_refused_and_named() {
    let user = [ext("a", &["b"]), ext("b", &["a"]), ext("c", &["a"])];
    let got = run(&user, &[], &["a", "b", "c"]);
    assert_eq!(got[0], (ExtState::Incompatible, "requires cycle: a -> b -> a".into()));
    assert_eq!(got[1], (ExtState::Incompatible, "requires cycle: b -> a -> b".into()));
    assert_eq!(got[2], (ExtState::Disabled, "needs a, which cannot load".into()));
}

#[test]
fn the_runtime_holds_off_only_what_requires_something() {
    let user = [ext("a", &["b"]), ext("b", &[])];
    let host = Version::new(1, 0, 0);
    assert_eq!(held_off_by_requires(&[], &user, &[], &host), []);
    let held = held_off_by_requires(&[], &user, &["b".to_owned()], &host);
    assert_eq!(held, [("a".to_owned(), "needs b, which is off".to_owned())]);
}

#[test]
fn a_validated_requirement_keeps_its_dependant_validated() {
    let got = run(&[ext("a", &["b"]), ext("b", &[])], &[], &[]);
    assert_eq!(
        got,
        [
            (ExtState::Validated, String::new()),
            (ExtState::Validated, String::new())
        ]
    );
}

#[test]
fn only_an_extension_with_requires_is_held_off_by_them() {
    let broken = Scanned {
        dir: "broken".into(),
        file: "broken/extension.toml".into(),
        loaded: Err("broken/extension.toml:2: expected a value".into()),
    };
    assert_eq!(held_off_by_requires(&[], &[broken], &[], &Version::new(1, 0, 0)), []);
}
