//! The process environment as UTF-8 pairs: a variable whose name or value is not valid Unicode is skipped rather than
//! panicking (`std::env::vars` panics on the first such pair).

use std::collections::BTreeMap;
use std::ffi::OsString;

/// Every process environment variable whose name and value are valid UTF-8, sorted by name.
pub fn utf8_env() -> BTreeMap<String, String> {
    valid_vars(std::env::vars_os())
}

/// [`utf8_env`] over a given list of pairs (for tests and callers with their own environment).
fn valid_vars(vars: impl IntoIterator<Item = (OsString, OsString)>) -> BTreeMap<String, String> {
    vars.into_iter()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::ffi::OsStringExt as _;

    use super::*;

    #[test]
    fn utf8_env_reads_the_process_environment() {
        let expected = valid_vars(std::env::vars_os());
        assert_eq!(utf8_env(), expected);
        assert!(!expected.is_empty(), "a test process has environment variables");
    }

    #[test]
    fn a_variable_with_a_non_utf8_name_or_value_is_skipped() {
        let vars = valid_vars([
            (OsString::from("GOOD"), OsString::from("yes")),
            (OsString::from_vec(vec![0xff]), OsString::from("name")),
            (OsString::from("ODD_VALUE"), OsString::from_vec(vec![0xfe])),
        ]);
        assert_eq!(vars.len(), 1);
        assert_eq!(vars.get("GOOD").map(String::as_str), Some("yes"));
    }
}
