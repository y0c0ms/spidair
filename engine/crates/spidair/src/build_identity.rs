//! What the binary says about the build it came from. `build.rs` sets the values: the commit, whether the tracked tree was
//! dirty, the UTC build date, whether a release workflow built it, and the checkout a dev build came from.
//!
//! `--version` prints [`version_string`] after the name: `0.2.4 (dev, <commit>[+dirty], built <date>)` for a dev build,
//! `0.2.4 (<commit>)` for a release. The restart line and the first line of `spidair.log` use the same text.

/// The commit this binary was built from, 12 characters (`unknown` outside a checkout).
pub(crate) fn build_commit() -> &'static str {
    let commit = option_env!("SPIDAIR_BUILD_COMMIT").unwrap_or("unknown");
    commit.get(..12).unwrap_or(commit)
}

/// Whether no release workflow built this binary: every build from a checkout is a dev build.
pub(crate) fn is_dev_build() -> bool {
    option_env!("SPIDAIR_BUILD_KIND") != Some("release")
}

/// The text after `spidair ` in `--version` and the restart line (see the module comment).
pub(crate) fn version_string() -> String {
    let dirty = option_env!("SPIDAIR_BUILD_DIRTY") == Some("1");
    format_version(
        env!("CARGO_PKG_VERSION"),
        is_dev_build(),
        build_commit(),
        dirty,
        option_env!("SPIDAIR_BUILD_DATE").unwrap_or("unknown"),
    )
}

/// The version string for the given facts (pure, so the format is tested without a build).
fn format_version(version: &str, dev: bool, commit: &str, dirty: bool, built: &str) -> String {
    if !dev {
        return format!("{version} ({commit})");
    }
    let dirty = if dirty { "+dirty" } else { "" };
    format!("{version} (dev, {commit}{dirty}, built {built})")
}

/// The commit and the checkout a dev build came from, when the build knew its checkout (a build outside a git checkout
/// has none). The behind-main check reads them.
pub(crate) fn dev_checkout() -> Option<(&'static str, &'static str)> {
    if !is_dev_build() {
        return None;
    }
    let repo = option_env!("SPIDAIR_BUILD_REPO").filter(|repo| !repo.is_empty())?;
    let commit = build_commit();
    (commit != "unknown").then_some((commit, repo))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dev_build_names_its_commit_its_dirty_tree_and_its_date() {
        assert_eq!(
            format_version("0.2.4", true, "4cc5dadc4fa2", true, "2026-12-11"),
            "0.2.4 (dev, 4cc5dadc4fa2+dirty, built 2026-12-11)"
        );
        assert_eq!(
            format_version("0.2.4", true, "4cc5dadc4fa2", false, "2026-12-11"),
            "0.2.4 (dev, 4cc5dadc4fa2, built 2026-12-11)"
        );
    }

    #[test]
    fn a_release_keeps_its_version_and_names_its_commit() {
        assert_eq!(
            format_version("0.2.4", false, "4cc5dadc4fa2", false, "x"),
            "0.2.4 (4cc5dadc4fa2)"
        );
    }

    #[test]
    fn the_running_version_line_names_the_crate_version_and_a_commit() {
        let line = version_string();
        assert!(line.starts_with(env!("CARGO_PKG_VERSION")), "{line}");
        assert!(line.contains(build_commit()), "{line}");
        let commit = build_commit();
        assert!(
            commit == "unknown" || (commit.len() == 12 && commit.bytes().all(|b| b.is_ascii_hexdigit())),
            "{commit:?}"
        );
    }

    /// Tests are built from a checkout or an export, never by the release workflow.
    #[test]
    fn the_running_build_is_a_dev_build_of_a_git_commit() {
        let commit = build_commit();
        assert!(
            commit == "unknown" || (commit.len() == 12 && commit.bytes().all(|b| b.is_ascii_hexdigit())),
            "{commit}"
        );
        let line = version_string();
        assert!(line.contains(&format!(" (dev, {commit}")), "{line}");
        let dirty_tree = env!("SPIDAIR_BUILD_DIRTY") == "1";
        assert_eq!(line.contains("+dirty"), dirty_tree, "{line}");
    }

    /// What the behind-main check compares: the commit of this build, and the checkout that holds this crate.
    #[test]
    fn a_dev_build_knows_the_checkout_it_came_from() {
        let Some((commit, repo)) = dev_checkout() else {
            assert_eq!(
                build_commit(),
                "unknown",
                "only a build outside a git checkout has none"
            );
            return;
        };
        assert_eq!(commit, build_commit());
        let folder = std::path::Path::new(repo).file_name().expect("a folder");
        let mut above = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors();
        assert!(above.any(|dir| dir.file_name() == Some(folder)), "{repo}");
    }
}
