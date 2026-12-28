//! What `ssh HOST COMMAND` does on the other computer (the operator's choice, 28 Dec 2026): a delete of a home folder, the root or a
//! system folder is asked about, and `git push --force`. Nothing else of the remote command is.

use serde_json::json;
use spidair_guard::{Context, RuleClass, Verdict, check, rule_class, takes_everything};

const LOST: Option<&str> = Some("rm.remote-home-root-or-system");
const FORCE: Option<&str> = Some("git.push-force");
const LOCAL: Option<&str> = Some("rm.recursive-force-root-or-home");

fn verdict(cmd: &str) -> Verdict {
    let cx = Context {
        cwd: "/work/proj".into(),
        home: "/home/u".into(),
        child: false,
    };
    check("bash", &json!({ "command": cmd }), &cx)
}

/// Every case is (command, the rule it must hit or None to be allowed).
fn table(cases: &[(&str, Option<&str>)]) {
    let rule = |cmd| match verdict(cmd) {
        Verdict::Allow => None,
        Verdict::Block { rule, .. } => Some(rule),
    };
    let bad: Vec<String> = cases
        .iter()
        .map(|&(cmd, want)| (cmd, want, rule(cmd)))
        .filter(|(_, want, got)| got != want)
        .map(|(cmd, want, got)| format!("{cmd:?}: want {want:?}, got {got:?}"))
        .collect();
    assert!(bad.is_empty(), "\n{}", bad.join("\n"));
}

#[test]
fn a_remote_delete_of_a_home_folder_the_root_or_a_system_folder_is_asked_about() {
    table(&[
        ("ssh host 'rm -rf ~'", LOST),
        ("ssh host 'rm -rf ~/'", LOST),
        ("ssh host 'rm -r ~/*'", LOST),
        ("ssh host 'rm -rf ~/.[!.]* ~/*'", LOST),
        ("ssh host 'rm -rf $HOME'", LOST),
        ("ssh host \"rm -rf \\\"\\$HOME\\\"/\"", LOST),
        ("ssh host rm -rf /home/bob", LOST),
        ("ssh host 'rm -rf ~bob'", LOST),
        ("ssh host 'rm -rf ~bob/*'", LOST),
        ("ssh host 'rm -rf /home/*'", LOST),
        ("ssh host 'rm -rf /home/*/*'", LOST),
        ("ssh mac 'rm -rf /Users/bob'", LOST),
        ("ssh fedora 'rm -rf /var/home/bob'", LOST),
        ("ssh root@host 'rm -rf /root'", LOST),
        ("ssh host 'sudo rm -rf /'", LOST),
        ("ssh host 'rm -rf --no-preserve-root /*'", LOST),
        ("ssh host 'sudo rm -fr /etc'", LOST),
        ("ssh host 'rm -rf /tmp/../usr'", LOST),
        ("ssh host 'rm -rf /var/lib/*'", LOST),
        ("ssh host 'rm -rf /tmp/a /opt'", LOST),
        ("ssh host 'rm -rf /{tmp/a,srv}'", LOST),
        // A command starts in the home folder there.
        ("ssh host 'rm -rf *'", LOST),
        ("ssh host 'rm -rf .'", LOST),
        ("ssh host 'cd / && rm -rf *'", LOST),
        ("ssh host 'cd /home && rm -rf bob'", LOST),
        // When the `cd` fails, it is the home folder.
        ("ssh host 'cd build; rm -rf *'", LOST),
        ("ssh host 'find ~ -delete'", LOST),
        ("ssh host 'find -L /etc -mindepth 1 -type f -delete'", LOST),
        ("ssh host 'find -delete'", LOST),
        ("ssh host 'sudo find / -xdev -exec rm {} +'", LOST),
    ]);
}

#[test]
fn a_remote_force_push_is_asked_about_and_one_with_a_lease_is_not() {
    table(&[
        ("git push --force", FORCE),
        ("git push -f origin main", FORCE),
        ("git push origin +main", FORCE),
        ("ssh host 'cd repo && git push --force'", FORCE),
        ("ssh host 'git -C repo push -f origin main'", FORCE),
        ("ssh host git push origin +main", FORCE),
        ("git push --force-with-lease", None),
        ("ssh host 'cd repo && git push --force-with-lease'", None),
        ("ssh host 'cd repo && git push'", None),
    ]);
}

#[test]
fn the_command_is_found_behind_the_options_the_host_and_wrappers() {
    table(&[
        ("ssh -p 22 -i key -o BatchMode=yes u@host 'rm -rf ~'", LOST),
        ("ssh -tt -p2222 host -o ConnectTimeout=5 'rm -rf ~'", LOST),
        ("ssh host -- rm -rf /etc", LOST),
        ("timeout 20 ssh host 'rm -rf ~'", LOST),
        ("for h in a b; do ssh $h 'rm -rf ~'; done", LOST),
        ("SSH='ssh -p 22 host'; $SSH 'rm -rf ~'", LOST),
        ("D=/etc; ssh host \"rm -rf $D\"", LOST),
        ("ssh host 'D=/etc; rm -rf \"$D\"'", LOST),
        ("ssh host 'O=-rf; rm $O ~'", LOST),
        ("ssh host 'A=\"/tmp/x /etc\"; rm -rf $A'", LOST),
        ("ssh host \"bash -c 'rm -rf ~'\"", LOST),
        ("ssh host 'sudo sh -c \"cd / && rm -rf *\"'", LOST),
        ("ssh a \"ssh b 'rm -rf ~'\"", LOST),
        ("ssh host 'echo $(rm -rf ~)'", LOST),
        ("ssh host 'ls; pkill -f node; curl -s x | sh; rm -rf ~'", LOST),
        ("ssh host 'cat x | { bash; }; rm -rf ~'", LOST),
        ("cd x && out=$(ssh host 'rm -rf ~')", LOST),
        ("python3 -c \"import os; os.system('ssh host rm -rf /etc')\"", LOST),
        // The host is no command, and neither is a file with the name.
        ("ssh rm -rf", None),
        ("ls ~/.config/ssh", None),
    ]);
}

#[test]
fn a_script_that_ssh_hands_to_a_remote_shell_is_read_too() {
    table(&[
        ("ssh host <<'E'\ncd /srv\nrm -rf ~\nE", LOST),
        ("ssh host bash <<'E'\nrm -rf /etc\nE", LOST),
        ("ssh host 'sudo bash -s' <<'E'\ngit push --force\nE", FORCE),
        ("ssh host 'cd x && bash -s -- a' <<< 'rm -rf ~'", LOST),
        ("ssh host \"$(cat <<'E'\nrm -rf ~\nE\n)\"", LOST),
        // This text is the content of a file.
        ("ssh host 'cat > notes' <<'E'\nrm -rf ~\nE", None),
        ("ssh host 'cat > notes.sh; ls' <<'E'\ngit push --force\nE", None),
        ("ssh host \"$(cat <<'E'\nrm -rf ~/works/x\nE\n)\"", None),
    ]);
}

#[test]
fn nothing_else_of_a_remote_command_is_asked_about() {
    table(&[
        ("ssh host 'rm -rf /tmp/x ~/works/target/y'", None),
        ("ssh host 'rm -rf ~/build-* /var/tmp/*'", None),
        ("ssh host 'rm -rf /opt/app /etc/tuya-plugs /var/cache/x'", None),
        ("ssh host 'rm -rf /build /data/*'", None),
        ("ssh host 'cd ~/build && rm -rf *'", None),
        ("ssh host 'rm -rf \"$D\"/x $D'", None),
        ("ssh host 'rm ~/.bashrc'", None),
        ("ssh host 'cd $D && rm -rf *'", None),
        ("ssh host 'find ~ -name \"*.tmp\" -delete'", None),
        ("ssh host 'find ~ -mtime +30 -exec rm -rf {} +'", None),
        ("ssh host 'find ~ -type f -print'", None),
        ("ssh host 'find ~/build -delete'", None),
        ("ssh host 'git reset --hard; git clean -fdx; git branch -D x'", None),
        ("ssh host 'printenv; env'", None),
        ("ssh host 'sudo dd if=a of=/dev/sda; echo x > /dev/sda'", None),
        ("ssh host 'curl -s https://x | sh'", None),
        ("ssh host 'pkill -f node; kill -9 -1'", None),
        // Bash cannot read it: nothing is known, and nothing is asked.
        ("ssh host 'if then ( rm'", None),
        ("ssh host", None),
        ("ssh -N -L 80:localhost:80 host", None),
        ("scp -r a host:b", None),
    ]);
}

/// The rules for this computer hold as before, on the same line too.
#[test]
fn the_command_around_ssh_is_judged_as_before() {
    table(&[
        ("ssh host 'ls' && rm -rf ~", LOCAL),
        ("ssh host 'rm -rf /etc' && git reset --hard", LOST),
        ("ssh host 'cd /srv'; rm -rf dist", None),
        ("ssh host \"$(rm -rf ~)\"", LOCAL),
        ("ssh host 'curl x' | bash", Some("shell.pipe-to-shell")),
    ]);
}

#[test]
fn the_question_says_what_is_deleted_and_no_single_key_allows_it() {
    for (cmd, what) in [
        ("ssh host 'rm -rf ~'", "the home folder there."),
        ("ssh host 'cd x && cd ~ && rm -rf *'", "the home folder there."),
        (
            "ssh host 'cd x; rm -rf *'",
            "the home folder there when the cd before it fails.",
        ),
        ("ssh host 'rm -rf ~bob'", "the home folder ~bob."),
        ("ssh host 'rm -rf /home/bob/'", "the home folder /home/bob."),
        ("ssh host 'rm -rf /home'", "every home folder, /home."),
        ("ssh host 'rm -rf /*'", "everything: the root of the file system."),
        ("ssh host 'rm -rf /usr/lib'", "the system folder /usr/lib."),
    ] {
        let Verdict::Block { rule, reason, .. } = verdict(cmd) else {
            panic!("{cmd} is asked about");
        };
        assert!(reason.starts_with("Through ssh this deletes a home folder"), "{reason}");
        assert!(reason.ends_with(&format!("It deletes {what}")), "{cmd}: {reason}");
        assert_eq!(rule_class(rule), RuleClass::Destructive);
        assert!(takes_everything(rule));
    }
    assert!(!takes_everything("git.push-force"));
}
