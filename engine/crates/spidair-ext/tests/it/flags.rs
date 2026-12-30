//! Tests for extension flag resolution (`getFlag`).

use spidair_ext::flags::{FlagValue, cli_value, resolve};

#[test]
fn cli_value_beats_default() {
    // spec: getFlag returns the CLI value if given, else the default
    let cli = cli_value(false, Some("cli"));
    let default = Some(FlagValue::Text("d".to_string()));
    assert_eq!(resolve(cli, default), Some(FlagValue::Text("cli".to_string())));
}

#[test]
fn default_used_when_no_cli() {
    // spec: getFlag returns the registered default when the flag was not passed
    let default = Some(FlagValue::Text("d".to_string()));
    assert_eq!(resolve(None, default), Some(FlagValue::Text("d".to_string())));
}

#[test]
fn none_when_neither_cli_nor_default() {
    // spec: getFlag returns none when there is no CLI value and no default
    assert_eq!(resolve(None, None), None);
    assert_eq!(resolve(cli_value(false, None), None), None);
}

#[test]
fn bare_bool_reads_true() {
    // spec: a bool flag passed without a value reads true
    assert_eq!(cli_value(true, None), Some(FlagValue::Bool(true)));
}

#[test]
fn bool_with_explicit_true_and_false() {
    // spec: a bool flag with an explicit value parses that value
    assert_eq!(cli_value(true, Some("true")), Some(FlagValue::Bool(true)));
    assert_eq!(cli_value(true, Some("off")), Some(FlagValue::Bool(false)));
    assert_eq!(cli_value(true, Some(" YES ")), Some(FlagValue::Bool(true)));
    assert_eq!(cli_value(true, Some("0")), Some(FlagValue::Bool(false)));
}

#[test]
fn bool_unrecognised_value_has_no_value() {
    // spec: a bool flag with an unrecognised value follows the host rule (rejected, so no value)
    assert_eq!(cli_value(true, Some("maybe")), None);
    assert_eq!(cli_value(true, Some("")), None);
}

#[test]
fn text_with_value() {
    // spec: a text flag with a value returns that text
    assert_eq!(cli_value(false, Some("cli")), Some(FlagValue::Text("cli".to_string())));
}

#[test]
fn text_without_value_is_none() {
    // spec: a text flag without a value has no value
    assert_eq!(cli_value(false, None), None);
}
