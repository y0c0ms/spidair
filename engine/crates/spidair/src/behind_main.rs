//! The dev build's behind-main notice. A dev build from a checkout that is at least [`THRESHOLD`] merges behind
//! `origin/main` says so once at startup, and names up to [`MAX_SUBJECTS`] of the newer merges whose CHANGELOG line
//! mentions a cache, 400 or crash fix. It reads the checkout's last fetch with git and makes no network call. A release
//! build, a build outside a checkout, a missing checkout, a git error or a timeout says nothing.
//!
//! Off with `build-identity.warn: false` in the user settings or the config file (the same reading as `cache-control`).

use std::time::Duration;

use spidair_tui::app::UiRequest;
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

use crate::build_identity::dev_checkout;
use crate::cache_notice::setting_enabled;
use crate::config::Env;

/// The settings namespace and key of the switch.
const NAMESPACE: &str = "build-identity";
const WARN: &str = "warn";
/// Merges behind main from which the notice shows.
const THRESHOLD: u64 = 5;
/// Newer merges named in the notice.
const MAX_SUBJECTS: usize = 3;
/// The longest a git call may take; the check is abandoned after it (the child is killed).
const GIT_TIMEOUT: Duration = Duration::from_secs(2);
/// A CHANGELOG line with one of these (lower case) is a fix the operator would want.
const FIX_WORDS: [&str; 3] = ["cache", "400", "crash"];

/// Checks the build in the background and sends the notice to the UI, once, if it is behind. Returns at once.
pub(crate) fn watch(ui: UnboundedSender<UiRequest>, env: &Env) {
    if !setting_enabled(env, NAMESPACE, WARN) {
        return;
    }
    let Some((commit, repo)) = dev_checkout() else { return };
    tokio::spawn(async move {
        if let Some(text) = behind_notice(repo, commit).await {
            ui.send(UiRequest::Notice { text }).ok();
        }
    });
}

/// The notice for a build of `commit` in the checkout at `repo`, or `None` when it is not behind by [`THRESHOLD`].
async fn behind_notice(repo: &str, commit: &str) -> Option<String> {
    let range = format!("{commit}..origin/main");
    // Main lands branches as squashed one-parent commits named `merge ...`, so a merge is told by its subject on the
    // first-parent line, not by its parent count.
    let subjects = git(repo, &["log", "--first-parent", "--format=%s", &range]).await?;
    let behind = u64::try_from(subjects.lines().filter(|subject| is_merge(subject)).count()).ok()?;
    if behind < THRESHOLD {
        return None;
    }
    let log = git(
        repo,
        &[
            "log",
            "--first-parent",
            "--diff-merges=first-parent",
            "-p",
            "--unified=0",
            "--format=%x1e%s",
            &range,
            "--",
            "engine/CHANGELOG.md",
        ],
    )
    .await
    .unwrap_or_default();
    Some(notice_text(behind, commit, &fix_subjects(&log)))
}

/// The stdout of `git -C repo <args>`, or `None` when git cannot run, fails or takes longer than [`GIT_TIMEOUT`].
async fn git(repo: &str, args: &[&str]) -> Option<String> {
    let run = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(GIT_TIMEOUT, run).await.ok()?.ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The subjects of the merges in `log` (the output of the `git log` in [`behind_notice`]) whose added CHANGELOG lines
/// mention a [`FIX_WORDS`] word, newest first, at most [`MAX_SUBJECTS`].
fn fix_subjects(log: &str) -> Vec<String> {
    log.split('\u{1e}')
        .filter_map(|record| {
            let (subject, patch) = record.split_once('\n')?;
            if !is_merge(subject) {
                return None;
            }
            let fix = patch
                .lines()
                .filter_map(|line| line.strip_prefix('+'))
                .filter(|line| !line.starts_with("++"))
                .any(mentions_fix);
            fix.then(|| subject.trim().to_owned())
        })
        .take(MAX_SUBJECTS)
        .collect()
}

/// Whether a first-parent commit of main is a landed branch: a real merge or a squashed one, both named `merge ...`.
fn is_merge(subject: &str) -> bool {
    subject.starts_with("merge ")
}

fn mentions_fix(line: &str) -> bool {
    let line = line.to_lowercase();
    FIX_WORDS.iter().any(|word| line.contains(word))
}

/// The notice text: the distance, the build's commit, and the newer fixes when there are any.
fn notice_text(behind: u64, commit: &str, fixes: &[String]) -> String {
    let base = format!("this build is {behind} merges behind main ({commit})");
    if fixes.is_empty() {
        base
    } else {
        format!("{base}; a newer build has fixes for: {}", fixes.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command as StdCommand;

    use super::*;

    #[test]
    fn a_merge_whose_changelog_line_mentions_a_fix_word_is_named_newest_first() {
        let log = "\u{1e}merge engine/newest (aaa, 1 commits, squashed)\n\
                   diff --git a/engine/CHANGELOG.md b/engine/CHANGELOG.md\n\
                   +++ b/engine/CHANGELOG.md\n\
                   @@ -1 +1,2 @@\n\
                   +- provider: a request that was refused with a 400 no longer busts the cache (engine/newest)\n\
                   \u{1e}merge engine/tui (bbb)\n\
                   +- tui: a label moved (engine/tui)\n\
                   \u{1e}merge engine/crash (ccc)\n\
                   +- tui: a crash on resize is fixed (engine/crash)\n";
        assert_eq!(
            fix_subjects(log),
            vec![
                "merge engine/newest (aaa, 1 commits, squashed)".to_owned(),
                "merge engine/crash (ccc)".to_owned(),
            ]
        );
    }

    #[test]
    fn the_notice_names_the_distance_the_commit_and_the_fixes() {
        assert_eq!(
            notice_text(7, "4cc5dadc4fa2", &["merge engine/a".to_owned()]),
            "this build is 7 merges behind main (4cc5dadc4fa2); a newer build has fixes for: merge engine/a"
        );
        assert_eq!(
            notice_text(5, "4cc5dadc4fa2", &[]),
            "this build is 5 merges behind main (4cc5dadc4fa2)"
        );
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// A checkout whose `origin/main` is `merges` merges after the returned commit. Merge `n` adds the CHANGELOG line
    /// `lines[n]`, so the test sees which merges count as fixes.
    fn checkout_behind(dir: &Path, lines: &[&str]) -> String {
        checkout_behind_as(dir, lines, false)
    }

    /// [`checkout_behind`], with every branch landed as main lands it today: one squashed commit named `merge ...`.
    /// A direct commit that is not a merge sits between them and must not count.
    fn checkout_behind_as(dir: &Path, lines: &[&str], squash: bool) -> String {
        git_in(dir, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(dir.join("engine")).unwrap();
        std::fs::write(dir.join("engine/CHANGELOG.md"), "## 2026-12-11\n").unwrap();
        git_in(dir, &["add", "."]);
        git_in(dir, &["commit", "-q", "-m", "base"]);
        let base = git_in(dir, &["rev-parse", "--short=12", "HEAD"]);
        for (n, line) in lines.iter().enumerate() {
            let branch = format!("engine/fix-{n}");
            git_in(dir, &["checkout", "-q", "-b", &branch, "main"]);
            let mut changelog = std::fs::read_to_string(dir.join("engine/CHANGELOG.md")).unwrap();
            changelog = format!("{changelog}- area: {line} ({branch})\n");
            std::fs::write(dir.join("engine/CHANGELOG.md"), &changelog).unwrap();
            git_in(dir, &["commit", "-q", "-am", &format!("change {n}")]);
            git_in(dir, &["checkout", "-q", "main"]);
            if squash {
                git_in(dir, &["merge", "-q", "--squash", &branch]);
                let subject = format!("merge {branch} (abc{n}, 1 commits, squashed)");
                git_in(dir, &["commit", "-q", "-m", &subject]);
                std::fs::write(
                    dir.join("engine/CHANGELOG.md"),
                    format!("{changelog}- area: crash note {n}\n"),
                )
                .unwrap();
                git_in(dir, &["commit", "-q", "-am", &format!("direct fix {n}")]);
            } else {
                git_in(
                    dir,
                    &["merge", "-q", "--no-ff", "-m", &format!("merge {branch}"), &branch],
                );
            }
        }
        git_in(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
        base
    }

    #[tokio::test]
    async fn a_build_five_merges_behind_names_the_newer_fixes() {
        let dir = tempfile::tempdir().unwrap();
        let base = checkout_behind(
            dir.path(),
            &[
                "cache hit rate is kept",
                "label moved",
                "a 400 is no longer retried",
                "crash on resize",
                "docs",
            ],
        );
        let notice = behind_notice(dir.path().to_str().unwrap(), &base)
            .await
            .expect("behind by five");
        assert_eq!(
            notice,
            format!(
                "this build is 5 merges behind main ({base}); a newer build has fixes for: \
                 merge engine/fix-3; merge engine/fix-2; merge engine/fix-0"
            )
        );
    }

    #[tokio::test]
    async fn a_build_five_squashed_merges_behind_names_the_newer_fixes() {
        let dir = tempfile::tempdir().unwrap();
        let base = checkout_behind_as(
            dir.path(),
            &[
                "cache hit rate is kept",
                "label moved",
                "a 400 is no longer retried",
                "docs",
                "tidy",
            ],
            true,
        );
        let notice = behind_notice(dir.path().to_str().unwrap(), &base)
            .await
            .expect("behind by five squashed merges");
        assert_eq!(
            notice,
            format!(
                "this build is 5 merges behind main ({base}); a newer build has fixes for: \
                 merge engine/fix-2 (abc2, 1 commits, squashed); merge engine/fix-0 (abc0, 1 commits, squashed)"
            )
        );
    }

    #[tokio::test]
    async fn four_squashed_merges_and_direct_commits_are_not_worth_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let base = checkout_behind_as(dir.path(), &["cache a", "cache b", "cache c", "cache d"], true);
        assert_eq!(behind_notice(dir.path().to_str().unwrap(), &base).await, None);
    }

    #[tokio::test]
    async fn four_merges_behind_is_not_worth_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let base = checkout_behind(dir.path(), &["cache a", "cache b", "cache c", "cache d"]);
        assert_eq!(behind_notice(dir.path().to_str().unwrap(), &base).await, None);
    }

    #[tokio::test]
    async fn a_missing_checkout_is_silent() {
        assert_eq!(
            behind_notice("/nonexistent/spidair-checkout", "4cc5dadc4fa2").await,
            None
        );
    }
}
