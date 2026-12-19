//! Tests of the shell detection with an injected host: the environment, PATH, the files and the folders are in memory.

use std::collections::HashMap;

use super::*;

/// An in-memory host: the variables, the files (with their text, empty for a program), the folders and the platform.
#[derive(Default)]
struct MemHost {
    windows: bool,
    vars: HashMap<String, String>,
    files: HashMap<String, String>,
    dirs: HashMap<String, Vec<String>>,
}

impl MemHost {
    fn unix() -> Self {
        Self::default()
    }

    fn windows() -> Self {
        Self {
            windows: true,
            ..Self::default()
        }
    }

    fn var(mut self, name: &str, value: &str) -> Self {
        self.vars.insert(name.to_owned(), value.to_owned());
        self
    }

    fn file(mut self, path: &str, text: &str) -> Self {
        self.files.insert(path.to_owned(), text.to_owned());
        self
    }

    fn dir(mut self, path: &str, children: &[&str]) -> Self {
        self.dirs
            .insert(path.to_owned(), children.iter().map(|c| (*c).to_owned()).collect());
        self
    }
}

impl Host for MemHost {
    fn var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
    }

    fn windows(&self) -> bool {
        self.windows
    }

    fn is_file(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    fn read(&self, path: &str) -> Option<String> {
        self.files.get(path).cloned()
    }

    fn subdirs(&self, dir: &str) -> Vec<String> {
        self.dirs.get(dir).cloned().unwrap_or_default()
    }
}

/// The Windows programs a machine has in the tests: PowerShell 7 on PATH, Windows PowerShell and cmd in the system root.
fn windows_with_pwsh() -> MemHost {
    MemHost::windows()
        .var("SystemRoot", "C:\\Windows")
        .var("PATH", "C:\\Tools;C:\\Program Files\\PowerShell\\7")
        .file("C:\\Program Files\\PowerShell\\7\\pwsh.exe", "")
        .file("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", "")
        .file("C:\\Windows\\System32\\cmd.exe", "")
        .file("C:\\Windows\\System32\\wsl.exe", "")
}

const PWSH: &str = "C:\\Program Files\\PowerShell\\7\\pwsh.exe";
const WINDOWS_POWERSHELL: &str = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
const CMD: &str = "C:\\Windows\\System32\\cmd.exe";
const WSL: &str = "C:\\Windows\\System32\\wsl.exe";
const GIT_BASH: &str = "C:\\Program Files\\Git\\bin\\bash.exe";

#[test]
fn unix_default_is_the_shell_variable_and_the_choices_are_the_etc_shells_that_exist() {
    let host = MemHost::unix()
        .var("SHELL", "/usr/bin/zsh")
        .file("/usr/bin/zsh", "")
        .file("/bin/bash", "")
        .file("/bin/sh", "")
        .file(
            "/etc/shells",
            "# comment\n/bin/sh\n/bin/bash\n\n/usr/bin/zsh\n/usr/bin/fish\n/bin/bash\n",
        );
    let found = detect(&host);
    assert_eq!(found.default, "/usr/bin/zsh");
    assert_eq!(
        found.choices,
        ["/bin/sh", "/bin/bash", "/usr/bin/zsh"],
        "fish is listed but not installed"
    );
}

#[test]
fn unix_default_without_shell_variable_is_the_passwd_entry_of_the_user() {
    let host = MemHost::unix()
        .var("USER", "ana")
        .file("/bin/fish", "")
        .file("/bin/sh", "")
        .file(
            "/etc/passwd",
            "root:x:0:0:root:/root:/bin/sh\nana:x:1000:1000::/home/ana:/bin/fish\n",
        )
        .file("/etc/shells", "/bin/sh\n/bin/fish\n");
    let found = detect(&host);
    assert_eq!(found.default, "/bin/fish");
    assert_eq!(found.choices, ["/bin/sh", "/bin/fish"]);
}

#[test]
fn unix_default_that_is_not_in_etc_shells_is_still_a_choice_first() {
    let host = MemHost::unix()
        .var("SHELL", "/opt/nu/bin/nu")
        .file("/opt/nu/bin/nu", "")
        .file("/etc/shells", "/bin/sh\n");
    let found = detect(&host);
    assert_eq!(found.default, "/opt/nu/bin/nu");
    assert_eq!(found.choices, ["/opt/nu/bin/nu"]);
}

#[test]
fn unix_default_falls_back_to_bin_sh_when_nothing_names_a_shell() {
    let found = detect(&MemHost::unix());
    assert_eq!(found.default, "/bin/sh");
    assert_eq!(found.choices, ["/bin/sh"]);
}

#[test]
fn windows_terminal_default_profile_is_the_default_when_its_settings_can_be_read() {
    let local = "C:\\Users\\ana\\AppData\\Local";
    let settings = r#"{
        // the user's settings
        "defaultProfile": "{2}",
        "profiles": { "list": [
            { "guid": "{1}", "commandline": "%SystemRoot%\\System32\\cmd.exe" },
            { "guid": "{2}", "commandline": "\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -NoLogo" }
        ] }
    }"#;
    let host = windows_with_pwsh()
        .var("LOCALAPPDATA", local)
        .dir(
            &format!("{local}\\Packages"),
            &[
                &format!("{local}\\Packages\\Microsoft.Other_8wek"),
                &format!("{local}\\Packages\\Microsoft.WindowsTerminal_8wekyb3d8bbwe"),
            ],
        )
        .file(
            &format!("{local}\\Packages\\Microsoft.WindowsTerminal_8wekyb3d8bbwe\\LocalState\\settings.json"),
            settings,
        );
    let found = detect(&host);
    assert_eq!(found.default, PWSH, "the default profile wins over PATH");
    assert!(found.choices.contains(&PWSH.to_owned()), "{:?}", found.choices);
    assert!(found.choices.contains(&CMD.to_owned()));
}

#[test]
fn an_unpackaged_terminal_settings_file_is_read_when_there_is_no_package() {
    let local = "C:\\Users\\ana\\AppData\\Local";
    let host = windows_with_pwsh().var("LOCALAPPDATA", local).file(
        &format!("{local}\\Microsoft\\Windows Terminal\\settings.json"),
        r#"{"defaultProfile":"{9}","profiles":{"list":[{"guid":"{9}","commandline":"%SystemRoot%\\System32\\wsl.exe -d Ubuntu"}]}}"#,
    );
    assert_eq!(detect(&host).default, WSL);
}

#[test]
fn windows_terminal_settings_that_name_a_missing_program_fall_back_to_pwsh() {
    let local = "C:\\Users\\ana\\AppData\\Local";
    let host = windows_with_pwsh().var("LOCALAPPDATA", local).file(
        &format!("{local}\\Microsoft\\Windows Terminal\\settings.json"),
        r#"{"defaultProfile":"{9}","profiles":{"list":[{"guid":"{9}","commandline":"C:\\Tools\\nu.exe"}]}}"#,
    );
    assert_eq!(detect(&host).default, PWSH);
}

#[test]
fn windows_without_terminal_settings_the_default_is_pwsh_on_path_then_windows_powershell() {
    let found = detect(&windows_with_pwsh());
    assert_eq!(found.default, PWSH);
    assert_eq!(found.choices, [PWSH, WINDOWS_POWERSHELL, CMD, WSL]);

    let without_pwsh = MemHost::windows()
        .var("SystemRoot", "C:\\Windows")
        .var("PATH", "C:\\Tools")
        .file(WINDOWS_POWERSHELL, "");
    assert_eq!(detect(&without_pwsh).default, WINDOWS_POWERSHELL);
}

#[test]
fn git_bash_is_offered_from_program_files_or_next_to_git_exe() {
    let in_program_files = windows_with_pwsh()
        .var("ProgramFiles", "C:\\Program Files")
        .file(GIT_BASH, "");
    assert!(detect(&in_program_files).choices.contains(&GIT_BASH.to_owned()));

    let next_to_git = windows_with_pwsh()
        .var("ProgramFiles", "D:\\Apps")
        .var("PATH", "C:\\Program Files\\Git\\cmd;C:\\Program Files\\PowerShell\\7")
        .file("C:\\Program Files\\Git\\cmd\\git.exe", "")
        .file(GIT_BASH, "");
    assert!(detect(&next_to_git).choices.contains(&GIT_BASH.to_owned()));

    let no_git = windows_with_pwsh().var("ProgramFiles", "C:\\Program Files");
    assert!(!detect(&no_git).choices.contains(&GIT_BASH.to_owned()));
}

#[test]
fn a_missing_candidate_is_not_a_choice() {
    let host = MemHost::windows()
        .var("SystemRoot", "C:\\Windows")
        .var("PATH", "C:\\Tools")
        .file(WINDOWS_POWERSHELL, "")
        .file(CMD, "");
    assert_eq!(
        detect(&host).choices,
        [WINDOWS_POWERSHELL, CMD],
        "the cmd and wsl that exist"
    );
}

#[test]
fn a_saved_shell_that_exists_is_used_and_one_that_is_missing_falls_back_with_a_notice() {
    let host = MemHost::unix().file("/bin/bash", "").file("/bin/sh", "");
    let found = Detected {
        default: "/bin/sh".to_owned(),
        choices: vec!["/bin/sh".to_owned(), "/bin/bash".to_owned()],
    };
    let saved = resolve(&host, &found, Some("/bin/bash"), None);
    assert_eq!(saved.program, "/bin/bash");
    assert_eq!(saved.source, Source::Saved);
    assert_eq!(missing_notice(&saved), None);

    let gone = resolve(&host, &found, Some("/opt/gone/zsh"), None);
    assert_eq!(gone.program, "/bin/sh");
    assert_eq!(gone.source, Source::Detected);
    assert_eq!(
        missing_notice(&gone).as_deref(),
        Some("shell /opt/gone/zsh is not found: /bin/sh is used")
    );

    let none = resolve(&host, &found, Some("  "), None);
    assert_eq!(none.source, Source::Detected);
    assert_eq!(none.missing, None, "an empty saved value is no choice");
}

#[test]
fn spidair_shell_overrides_a_saved_shell_and_the_default() {
    let host = MemHost::unix().file("/bin/bash", "");
    let found = Detected {
        default: "/bin/sh".to_owned(),
        choices: vec!["/bin/sh".to_owned()],
    };
    let env = resolve(&host, &found, Some("/bin/bash"), Some(" bash "));
    assert_eq!(env.program, "bash", "a name is passed on, as the environment wrote it");
    assert_eq!(env.source, Source::Environment);
    assert_eq!(resolve(&host, &found, None, Some("")).source, Source::Detected);
}

#[test]
fn environment_variables_in_a_command_line_are_expanded_and_unknown_ones_kept() {
    let host = MemHost::windows().var("SystemRoot", "C:\\Windows").file(CMD, "");
    assert_eq!(
        expand_variables(&host, "%SystemRoot%\\System32\\cmd.exe /k"),
        format!("{CMD} /k")
    );
    assert_eq!(expand_variables(&host, "%NOPE%\\x"), "%NOPE%\\x");
    assert_eq!(expand_variables(&host, "100% done"), "100% done");
}
