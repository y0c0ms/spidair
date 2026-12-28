//! Rule ids and the message the model gets when one blocks a call (cc-safety-net and secret-guard wording).

/// One rule per line: `id: message`. Ids follow cc-safety-net where the rule comes from there.
const RULES: &str = "\
git.reset-hard: git reset --hard destroys uncommitted changes. Use 'git stash' first.
git.reset-merge: git reset --merge can lose uncommitted changes. Use 'git stash' first.
git.checkout-force: git checkout --force discards uncommitted changes. Use 'git stash' first.
git.checkout-double-dash: git checkout -- <path> discards uncommitted changes. Use 'git stash' first.
git.checkout-ref-path: git checkout <ref> -- <path> overwrites working files. Use 'git stash' first.
git.checkout-ambiguous: git checkout with several arguments may overwrite files. Use git switch/restore.
git.checkout-path: git checkout <path> discards uncommitted changes to it. Use 'git stash' first. To change branch use git switch.
git.switch-discard-changes: git switch --discard-changes discards uncommitted changes. Stash first.
git.switch-force: git switch --force discards uncommitted changes. Use 'git stash' first.
git.restore-worktree: git restore --worktree discards working tree changes. Use 'git stash' first.
git.restore-unstaged: git restore discards changes. Use 'git stash' first, or --staged to only unstage.
git.clean-force: git clean -f removes untracked files permanently. Preview with 'git clean -n'.
git.rm-force: git rm --force removes files from the working tree. Use 'git rm --cached' to keep them.
git.push-force: git push --force destroys remote history. Use --force-with-lease.
git.push-delete: git push deletes remote refs. Ask the user to run it if deletion is intended.
git.push-mirror: git push --mirror can force-update and delete remote refs. Ask the user to run it.
git.branch-force-delete: git branch -D deletes without a merge check. Use -d for a safe delete.
git.stash-drop: git stash drop deletes stashed changes. Check 'git stash list' first.
git.stash-clear: git stash clear deletes ALL stashed changes. Ask the user to run it if intended.
git.worktree-remove-force: git worktree remove --force can delete uncommitted changes. Drop --force.
rm.powershell-recursive: PowerShell Remove-Item -Recurse, or an encoded command that cannot be checked. Delete explicit files, or ask the user.
rm.cmd-recursive: rd /s and del /s delete a whole folder tree. Delete explicit files, or ask the user.
rm.robocopy-delete: robocopy /MIR and /PURGE delete everything in the target that the source does not have, /MOVE and /MOV the source. Copy without them (/E), preview with /L, or ask the user.
rm.git-metadata: Git metadata and hooks are protected. Ask the user before modifying them.
rm.recursive-force-root-or-home: rm -rf of the root or home directory is always blocked.
rm.recursive-force-home-cwd: rm -rf while working in the home directory. Change to a project directory first.
rm.recursive-force-cwd-self: rm -rf of the current directory. Delete explicit paths inside it instead.
rm.recursive-force-outside-cwd: rm -rf outside the working directory. Delete only paths inside it or /tmp.
rm.recursive-force-dynamic-target: rm -rf of a path known only at run time. Use literal paths in cwd or /tmp.
rm.remote-home-root-or-system: Through ssh this deletes a home folder, the root or a system folder of the other computer. Delete only the folders you made there, by their full path.
find.delete: find -delete removes files permanently. Run with -print first to preview.
find.exec-rm-recursive-force: find -exec rm -rf is dangerous. Use an explicit file list instead.
xargs.rm-recursive-force-dynamic: xargs rm -rf with dynamic input is dangerous. Use an explicit file list.
parallel.rm-recursive-force-dynamic: parallel rm -rf with dynamic input is dangerous. Use explicit files.
dd.device-write: dd to a /dev device can destroy a disk. Ask the user to run device writes.
mkfs.device: Formatting or wiping a disk erases it. Ask the user to run it manually.
shred.target: shred destroys the target permanently. Use rm, or ask the user to run shred.
redirect.block-device: Writing to a disk device can destroy it. Ask the user to run device writes.
shell.pipe-to-shell: Piping into a shell runs unchecked text. Save it to a file, read it, then run it.
kill.all-processes: kill -1 signals every process of the user, this session included. Kill one process by its PID.
kill.self-match: pkill -f or killall -r would kill a process running now: this shell, the harness or a background job. Check first: pgrep -af PATTERN, then kill <PID>; or bracket the first char: pkill -f \"[r]sync ...\"
shell.unparsed: The guard cannot tell for sure how bash reads this command, so no rule was checked. Write it in a simpler way, or look at it closely before you allow it.
shell.too-deep: The command nests shells too deeply to be checked. Flatten it.
input.redaction-marker: The new text holds a redaction marker in place of a value the redactor hid, and the file would lose the real one. Nothing was written. Change only the lines around that value with edit, or ask the user.
input.malformed: The call has no command or path string and cannot be checked. Send it as a string.
test.unfiltered-suite: Running a whole test suite with no file, name or pattern can outlast the time limit. Run only the related tests: a file path or a name filter, for example 'npx vitest run path/to/file.test.ts' or 'cargo test <name>'.
secret.file: The call reads a file that holds secrets. Ask the user for the non-secret part you need.
secret.unresolved-upload: The upload names a file only known at run time, so the guard cannot see what leaves. Name the file literally, for example curl -d @notes.md.
secret.dump-environment: Dumping the environment shows secret values. List names: env | cut -d= -f1
";

/// What the operator can do about a call a rule blocks (see [`rule_class`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleClass {
    /// The call destroys work, data or a disk: the operator is asked, allow once or deny.
    Destructive,
    /// The call shows or sends a secret: refused on the first two identical attempts, asked on the third.
    Secret,
    /// The guard cannot tell what the call does (see `shell.unparsed`): the operator is asked, allow once or deny.
    Unread,
    /// A check the guard cannot make: refused.
    Refuse,
}

/// The id prefixes of the destructive rules (cc-safety-net's destructive family, and the device writes).
const DESTRUCTIVE: [&str; 10] = [
    "git.",
    "kill.all-processes",
    "rm.",
    "find.",
    "xargs.",
    "parallel.",
    "dd.",
    "mkfs.",
    "shred.",
    "redirect.block-device",
];

/// The class of the rule `rule`. A rule that is neither a secret nor destructive is refused.
pub fn rule_class(rule: &str) -> RuleClass {
    if rule.starts_with("secret.") {
        RuleClass::Secret
    } else if DESTRUCTIVE.iter().any(|prefix| rule.starts_with(prefix)) {
        RuleClass::Destructive
    } else if rule == super::UNREAD {
        RuleClass::Unread
    } else {
        RuleClass::Refuse
    }
}

/// Whether the rule `rule` is about a delete of a whole home folder, the root or (through `ssh`) a system folder: one key press must not
/// allow it, and no answer for the session does.
pub fn takes_everything(rule: &str) -> bool {
    ["rm.recursive-force-root-or-home", "rm.remote-home-root-or-system"].contains(&rule)
}

/// How bad a broken rule is, the worst first: a call that broke several is blocked by the first of them.
pub(super) fn severity(rule: &str) -> u8 {
    match rule_class(rule) {
        RuleClass::Refuse => 0,
        RuleClass::Destructive if takes_everything(rule) => 1,
        RuleClass::Secret => 2,
        RuleClass::Destructive => 3,
        RuleClass::Unread => 4,
    }
}

/// The message of a rule.
fn message(rule: &str) -> &'static str {
    let line = RULES.lines().find_map(|l| l.strip_prefix(rule)?.strip_prefix(": "));
    line.unwrap_or("Blocked by the command guard.")
}

/// The verdict for a blocked call: the rule's message, then the blocked call's detail (what it would hit).
pub(super) fn block(blocked: super::Blocked) -> super::Verdict {
    let super::Blocked {
        rule,
        detail,
        target,
        also,
    } = blocked;
    let with = |rule: &str, detail: Option<String>| match detail {
        Some(detail) => format!("{} {detail}", message(rule)).into(),
        None => message(rule).into(),
    };
    super::Verdict::Block {
        rule,
        reason: with(rule, detail),
        target,
        also: also.into_iter().map(|b| (b.rule, with(b.rule, b.detail))).collect(),
    }
}
