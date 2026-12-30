//! Rewrites the `spidair-ext` path dependency of a converted crate, and drops its `[workspace]` table.
//!
//! The converter writes a standalone crate: `spidair-ext = { path = "<relative to its out dir>" }` and its own empty
//! `[workspace]`. Inside the generated workspace the crate is a member, so the path must point at the real engine
//! and a second workspace root is an error.

use std::path::Path;

/// The dependency key whose path is rewritten.
const SPIDAIR_EXT: &str = "spidair-ext";

/// Returns `cargo_toml` with the `spidair-ext` path dependency set to `engine/crates/spidair-ext` (absolute, as
/// given). Every other line is kept as it is, including its line ending. A `spidair-ext` line without a `path` (for
/// example a workspace reference) is kept too.
#[must_use]
pub fn rewrite_spidair_ext_path(cargo_toml: &str, engine: &Path) -> String {
    let dependency = format!(
        "{SPIDAIR_EXT} = {{ path = {} }}",
        toml_path(&engine.join("crates").join(SPIDAIR_EXT))
    );
    let mut out = String::with_capacity(cargo_toml.len());
    for line in cargo_toml.split_inclusive('\n') {
        if is_spidair_ext_path(line) {
            out.push_str(&dependency);
            if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Removes the `[workspace]` table header line (a converted standalone crate has an empty one).
#[must_use]
pub(crate) fn strip_workspace_table(cargo_toml: &str) -> String {
    cargo_toml
        .split_inclusive('\n')
        .filter(|line| line.trim() != "[workspace]")
        .collect()
}

/// Whether `line` is the `spidair-ext` key with an inline path: `spidair-ext = { path = "..." }`.
fn is_spidair_ext_path(line: &str) -> bool {
    line.split_once('=')
        .is_some_and(|(key, value)| key.trim() == SPIDAIR_EXT && value.contains("path"))
}

/// A path as a TOML basic string, for a path written into a Cargo.toml. The one helper for every such path (the
/// rewrite and the workspace writer both use it). On Windows the separators are written as `/`, which Cargo and
/// Node accept, so no backslash reaches the file; any backslash that remains (on Unix a legal file-name character) and
/// every quote is escaped. A `/`-only path gives the same bytes on every OS.
pub(crate) fn toml_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    let text = if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    };
    toml_string(&text)
}

/// A TOML basic string for `text`: backslashes and quotes escaped.
fn toml_string(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{rewrite_spidair_ext_path, strip_workspace_table, toml_path};

    const CONVERTED: &str = "[package]\nname = \"ext-away\"\nversion = \"0.0.0\"\nedition = \"2024\"\npublish = false\n\n\
        [dependencies]\nspidair-ext = { path = \"../../../crates/spidair-ext\" }\n\
        serde_json = \"1\"\n\n[workspace]\n";

    #[test]
    fn rewrites_only_the_spidair_ext_path() {
        let engine = Path::new("/home/me/engine");
        let out = rewrite_spidair_ext_path(CONVERTED, engine);
        assert!(
            out.contains("\nspidair-ext = { path = \"/home/me/engine/crates/spidair-ext\" }\n"),
            "{out}"
        );
        assert!(out.contains("serde_json = \"1\"\n"));
        assert!(out.contains("name = \"ext-away\"\n"));
        assert_eq!(out.lines().count(), CONVERTED.lines().count());
    }

    #[test]
    fn keeps_a_missing_final_newline_and_other_spidair_keys() {
        let engine = Path::new("/e");
        let text = "spidair-ext-port = { path = \"x\" }\nspidair-ext = { path = \"../x\" }";
        let out = rewrite_spidair_ext_path(text, engine);
        assert_eq!(
            out,
            "spidair-ext-port = { path = \"x\" }\nspidair-ext = { path = \"/e/crates/spidair-ext\" }"
        );
    }

    #[test]
    fn leaves_a_workspace_reference_alone() {
        let text = "spidair-ext = { workspace = true }\n";
        assert_eq!(rewrite_spidair_ext_path(text, Path::new("/e")), text);
    }

    #[test]
    fn escapes_backslashes_and_quotes_in_the_path() {
        let out = rewrite_spidair_ext_path("spidair-ext = { path = \"a\" }\n", Path::new("C:\\dev \"x\""));
        // Parse the output back: the value must be the path with `/` separators on Windows (where `\` is a separator),
        // and the path as given (backslash kept, escaped in the file) on Unix, where `\` is a file-name character.
        let dir = if cfg!(windows) {
            r#"C:/dev "x""#
        } else {
            r#"C:\dev "x""#
        };
        let table: toml::Table = toml::from_str(&out).expect("valid TOML");
        let path = table["spidair-ext"]["path"].as_str().expect("path");
        assert_eq!(path, format!("{dir}/crates/spidair-ext"));
    }

    #[test]
    fn a_forward_slash_path_is_written_unchanged() {
        assert_eq!(toml_path(Path::new("/home/me/a b")), "\"/home/me/a b\"");
        assert_eq!(toml_path(Path::new("/q/\"x\"")), "\"/q/\\\"x\\\"\"");
    }

    #[test]
    fn strips_the_workspace_table_only() {
        let out = strip_workspace_table(CONVERTED);
        assert!(!out.contains("[workspace]"));
        assert!(out.ends_with("serde_json = \"1\"\n\n"));
        assert_eq!(strip_workspace_table("[workspace.package]\n"), "[workspace.package]\n");
    }
}
