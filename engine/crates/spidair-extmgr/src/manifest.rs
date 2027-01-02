//! `extension.toml`: the manifest every extension carries.

use semver::{Version, VersionReq};
use serde::Deserialize;

/// The parsed `extension.toml`. Unknown keys are an error, so a misspelt key cannot pass silently.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The kebab-case id (`a-z`, `0-9`, single dashes). For a user extension it equals its directory name.
    pub id: String,
    /// The display name.
    pub name: String,
    /// The extension's own version.
    pub version: Version,
    /// The spidair API versions it runs on, e.g. `^1`.
    pub api: VersionReq,
    /// Whether it is on unless the config disables it.
    pub default_on: bool,
    /// One line for `/help`-style listings.
    pub description: String,
    /// The ids of the extensions it needs: it loads only while each of them is on (see `resolve`).
    #[serde(default)]
    pub requires: Vec<String>,
}

impl Manifest {
    /// Parses the text of `file`. Errors name the file and the line: `file:line: message`.
    pub fn parse(text: &str, file: &str) -> Result<Self, String> {
        let manifest: Self = toml::from_str(text).map_err(|e| locate(file, text, &e))?;
        if !valid_id(&manifest.id) {
            return Err(format!(
                "{file}: id {:?} must be kebab-case (a-z, 0-9, single dashes)",
                manifest.id
            ));
        }
        for (n, needed) in manifest.requires.iter().enumerate() {
            if !valid_id(needed) || *needed == manifest.id || manifest.requires[..n].contains(needed) {
                return Err(format!(
                    "{file}: requires {needed:?} must be a kebab-case id of another extension, named once"
                ));
            }
        }
        Ok(manifest)
    }
}

/// Checks that the manifest's API range admits the host's API version. The error is the user-facing skip message.
pub fn check_api(manifest: &Manifest, host: &Version) -> Result<(), String> {
    if manifest.api.matches(host) {
        Ok(())
    } else {
        Err(format!(
            "extension {} needs spidair API {}, this spidair provides {host}: skipped",
            manifest.id, manifest.api
        ))
    }
}

/// Whether `id` is kebab-case: non-empty, `a-z`, `0-9` and single dashes between them.
pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn locate(file: &str, text: &str, err: &toml::de::Error) -> String {
    let line = err
        .span()
        .and_then(|span| text.get(..span.start))
        .map_or(1, |before| before.matches('\n').count() + 1);
    format!("{file}:{line}: {}", err.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str =
        "id = \"away\"\nname = \"Away\"\nversion = \"0.1.0\"\napi = \"^1\"\ndefault_on = true\ndescription = \"d\"\n";

    #[test]
    fn a_good_manifest_parses() {
        let m = Manifest::parse(GOOD, "x/extension.toml").expect("parses");
        assert_eq!(m.id, "away");
        assert_eq!(m.version, Version::new(0, 1, 0));
        assert!(m.default_on);
    }

    #[test]
    fn a_syntax_error_names_file_and_line() {
        let bad = "id = \"away\"\nname = \n";
        let err = Manifest::parse(bad, "ext/x/extension.toml").expect_err("bad toml");
        assert!(err.starts_with("ext/x/extension.toml:2: "), "{err}");
    }

    #[test]
    fn a_missing_key_and_an_unknown_key_are_errors() {
        let no_name = GOOD.replace("name = \"Away\"\n", "");
        assert!(Manifest::parse(&no_name, "f").is_err());
        let extra = format!("{GOOD}colour = \"red\"\n");
        assert!(
            Manifest::parse(&extra, "f")
                .expect_err("unknown key")
                .contains("colour")
        );
    }

    #[test]
    fn requires_is_optional_and_names_other_extensions_once() {
        assert_eq!(
            Manifest::parse(GOOD, "f").expect("parses").requires,
            Vec::<String>::new()
        );
        let m = Manifest::parse(&format!("{GOOD}requires = [\"voice\"]\n"), "f").expect("parses");
        assert_eq!(m.requires, ["voice"]);
        for bad in ["\"away\"", "\"V x\"", "\"voice\", \"voice\""] {
            let err = Manifest::parse(&format!("{GOOD}requires = [{bad}]\n"), "f").expect_err(bad);
            assert!(err.contains("requires"), "{err}");
        }
    }

    #[test]
    fn bad_semver_is_an_error() {
        let bad = GOOD.replace("0.1.0", "one");
        assert!(Manifest::parse(&bad, "f").is_err());
        let bad_req = GOOD.replace("^1", ">>1");
        assert!(Manifest::parse(&bad_req, "f").is_err());
    }

    #[test]
    fn ids_must_be_kebab_case() {
        for id in ["", "-a", "a-", "a--b", "A", "a_b", "a b"] {
            let text = GOOD.replace("id = \"away\"", &format!("id = {id:?}"));
            let err = Manifest::parse(&text, "f").expect_err(id);
            assert!(err.contains("kebab-case"), "{id}: {err}");
        }
        assert!(valid_id("thinking-guard-2"));
    }

    #[test]
    fn api_range_is_checked_against_the_host() {
        let m = Manifest::parse(GOOD, "f").expect("parses");
        assert!(check_api(&m, &Version::new(1, 4, 2)).is_ok());
        let err = check_api(&m, &Version::new(2, 0, 0)).expect_err("mismatch");
        assert_eq!(
            err,
            "extension away needs spidair API ^1, this spidair provides 2.0.0: skipped"
        );
    }
}
