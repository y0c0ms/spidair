//! Finds extensions: the built-in manifests (embedded by `ext-builtin`) and the user directory.

use std::fs;
use std::io;
use std::path::Path;

use serde_json::Value;

use crate::manifest::Manifest;
use crate::schema::parse_schema;

/// The manifest file name inside an extension directory.
pub(crate) const MANIFEST_FILE: &str = "extension.toml";
/// The optional settings schema beside the manifest.
pub(crate) const SCHEMA_FILE: &str = "settings.schema.json";

/// A manifest that parsed, with its settings schema when it has one.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    /// The parsed `extension.toml`.
    pub manifest: Manifest,
    /// The parsed `settings.schema.json`. `None` means the extension accepts no settings.
    pub schema: Option<Value>,
}

/// One extension as found on disk or built in. `loaded` is the error text when the manifest or the schema cannot be
/// read, parsed or validated; the text names the file and the line.
#[derive(Debug, Clone, PartialEq)]
pub struct Scanned {
    /// The directory name (for a built-in, its id).
    pub dir: String,
    /// The file the manifest came from, for messages (`builtin:<id>/extension.toml` for built-ins).
    pub file: String,
    /// The loaded manifest, or the error.
    pub loaded: Result<Loaded, String>,
}

impl Scanned {
    /// The extension's id: the manifest's id when it parsed, else the directory name.
    pub(crate) fn id(&self) -> &str {
        match &self.loaded {
            Ok(loaded) => &loaded.manifest.id,
            Err(_) => &self.dir,
        }
    }
}

/// The built-in extensions, in the default order (`ext_builtin::SOURCES`). Each one is parsed from the text embedded
/// in the binary, so a failure here is a build defect; it is reported as an error, not dropped.
pub fn builtin_manifests() -> Vec<Scanned> {
    ext_builtin::SOURCES
        .iter()
        .map(|source| {
            let file = format!("builtin:{}/{MANIFEST_FILE}", source.id);
            let schema_file = format!("builtin:{}/{SCHEMA_FILE}", source.id);
            Scanned {
                dir: source.id.to_string(),
                loaded: load(source.manifest, source.schema, &file, &schema_file),
                file,
            }
        })
        .collect()
}

/// Scans `<dir>/<name>/extension.toml` for every subdirectory that has one, sorted by directory name. A missing `dir`
/// gives an empty list. A directory without a manifest is not an extension and is skipped.
pub fn discover_user(dir: &Path) -> io::Result<Vec<Scanned>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut subdirs: Vec<(String, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter_map(|path| Some((path.file_name()?.to_str()?.to_string(), path)))
        .collect();
    subdirs.sort();
    Ok(subdirs
        .into_iter()
        .filter_map(|(name, path)| scan_one(name, &path))
        .collect())
}

fn scan_one(dir: String, path: &Path) -> Option<Scanned> {
    let manifest_path = path.join(MANIFEST_FILE);
    if !manifest_path.exists() {
        return None;
    }
    let file = manifest_path.display().to_string();
    let schema_path = path.join(SCHEMA_FILE);
    let schema_file = schema_path.display().to_string();
    let loaded = read(&manifest_path, &file).and_then(|manifest| {
        let schema = if schema_path.exists() {
            Some(read(&schema_path, &schema_file)?)
        } else {
            None
        };
        load(&manifest, schema.as_deref(), &file, &schema_file)
    });
    Some(Scanned { dir, file, loaded })
}

fn read(path: &Path, file: &str) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("{file}: cannot read: {e}"))
}

/// Parses a manifest and its optional schema. Used for both built-in and user extensions.
pub(crate) fn load(manifest: &str, schema: Option<&str>, file: &str, schema_file: &str) -> Result<Loaded, String> {
    let manifest = Manifest::parse(manifest, file)?;
    let schema = schema.map(|text| parse_schema(text, schema_file)).transpose()?;
    Ok(Loaded { manifest, schema })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExtConfig;
    use crate::state::{ExtState, Origin, resolve};
    use semver::Version;

    fn write(root: &Path, dir: &str, file: &str, text: &str) {
        let path = root.join(dir);
        fs::create_dir_all(&path).expect("mkdir");
        fs::write(path.join(file), text).expect("write");
    }

    fn manifest(id: &str, api: &str) -> String {
        format!(
            "id = \"{id}\"\nname = \"{id}\"\nversion = \"0.2.0\"\napi = \"{api}\"\ndefault_on = true\ndescription = \"d\"\n"
        )
    }

    #[test]
    fn builtins_are_parsed_in_default_order_with_their_schemas() {
        let found = builtin_manifests();
        let ids: Vec<&str> = found.iter().map(|s| s.dir.as_str()).collect();
        assert_eq!(ids, ext_builtin::DEFAULT_ON);
        for scanned in &found {
            let loaded = scanned.loaded.as_ref().expect("builtin parses");
            assert_eq!(loaded.manifest.id, scanned.dir);
            assert!(scanned.file.starts_with("builtin:"));
            let has_schema = matches!(scanned.dir.as_str(), "thinking-guard" | "loop-guard");
            assert_eq!(loaded.schema.is_some(), has_schema, "{}", scanned.dir);
        }
    }

    #[test]
    fn a_missing_dir_is_empty() {
        let root = tempfile::tempdir().expect("tempdir");
        let found = discover_user(&root.path().join("nope")).expect("ok");
        assert_eq!(found, Vec::<Scanned>::new());
    }

    #[test]
    fn a_good_a_broken_and_an_incompatible_extension_are_each_reported() {
        let root = tempfile::tempdir().expect("tempdir");
        write(root.path(), "good", MANIFEST_FILE, &manifest("good", "^1"));
        write(root.path(), "broken", MANIFEST_FILE, "id = \"broken\"\nname =\n");
        write(root.path(), "newer", MANIFEST_FILE, &manifest("newer", "^2"));
        write(root.path(), "no-manifest", "README.md", "not an extension");
        let found = discover_user(root.path()).expect("scan");
        let dirs: Vec<&str> = found.iter().map(|s| s.dir.as_str()).collect();
        assert_eq!(dirs, ["broken", "good", "newer"]);

        let broken = &found[0];
        let err = broken.loaded.as_ref().expect_err("bad toml");
        // Messages carry the path as the OS spells it (`\` on Windows), so build the expected prefix from a `Path`.
        let expected = format!("{}:2: ", root.path().join("broken").join(MANIFEST_FILE).display());
        assert!(err.contains(&expected), "{err}");

        let host = Version::new(1, 0, 0);
        let entries = resolve(&[], &found, &ExtConfig::default(), &host, &[]);
        let state = |id: &str| entries.iter().find(|e| e.id == id).map(|e| e.state);
        assert_eq!(state("good"), Some(ExtState::Validated));
        assert_eq!(state("broken"), Some(ExtState::Discovered));
        assert_eq!(state("newer"), Some(ExtState::Incompatible));
        let newer = entries.iter().find(|e| e.id == "newer").expect("entry");
        assert_eq!(newer.origin, Origin::User);
        assert!(
            newer
                .message
                .as_deref()
                .is_some_and(|m| m.contains("needs spidair API ^2"))
        );
    }

    #[test]
    fn a_bad_schema_file_makes_the_extension_unloadable() {
        let root = tempfile::tempdir().expect("tempdir");
        write(root.path(), "s", MANIFEST_FILE, &manifest("s", "^1"));
        write(root.path(), "s", SCHEMA_FILE, "{ not json");
        let found = discover_user(root.path()).expect("scan");
        let err = found[0].loaded.as_ref().expect_err("schema");
        assert!(err.contains("settings.schema.json:1: "), "{err}");
    }

    #[test]
    fn a_user_schema_is_loaded_next_to_the_manifest() {
        let root = tempfile::tempdir().expect("tempdir");
        write(root.path(), "s", MANIFEST_FILE, &manifest("s", "^1"));
        write(root.path(), "s", SCHEMA_FILE, "{\"type\":\"object\"}");
        let found = discover_user(root.path()).expect("scan");
        assert!(found[0].loaded.as_ref().expect("ok").schema.is_some());
    }

    #[test]
    fn an_unreadable_manifest_is_reported_not_skipped() {
        let root = tempfile::tempdir().expect("tempdir");
        // A directory where the manifest should be: it exists, so it is reported, not silently skipped.
        fs::create_dir_all(root.path().join("x").join(MANIFEST_FILE)).expect("mkdir");
        let found = discover_user(root.path()).expect("scan");
        let x = found.iter().find(|s| s.dir == "x").expect("x found");
        assert!(x.loaded.as_ref().expect_err("cannot read").contains("cannot read"));
    }

    #[test]
    fn a_root_that_is_a_file_is_an_io_error() {
        let root = tempfile::tempdir().expect("tempdir");
        let file = root.path().join("f");
        fs::write(&file, "x").expect("write");
        assert!(discover_user(&file).is_err());
    }
}
