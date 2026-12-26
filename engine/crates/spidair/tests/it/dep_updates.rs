//! The dependency updates' wiring (`docs/engine/design/dep-updates.md`): dependabot raises alerts and no version pull
//! requests, the weekly timer runs the tool at night, and the tool keeps the five verify steps a dependency branch must
//! pass (msrv, deny, the release build's size and time, race, the golden path). Read from the files, so an edit that
//! drops one of them fails here, before a dependency branch is merged without it.

/// The dependabot configuration, from the test's directory (`engine/crates/spidair/tests/it`) up to the repository root.
const DEPENDABOT: &str = include_str!("../../../../../.github/dependabot.yml");
const TIMER: &str = include_str!("../../../../tools/systemd/dep-update.timer");
const SERVICE: &str = include_str!("../../../../tools/systemd/dep-update.service");
const TOOL: &str = include_str!("../../../../tools/dep-update");

#[test]
fn dependabot_raises_alerts_not_version_pull_requests() {
    let ecosystems = DEPENDABOT.matches("package-ecosystem:").count();
    assert_eq!(
        ecosystems, 2,
        "github-actions and cargo are the two ecosystems:\n{DEPENDABOT}"
    );
    assert_eq!(
        DEPENDABOT
            .lines()
            .filter(|line| line.trim() == "open-pull-requests-limit: 0")
            .count(),
        ecosystems,
        "every updates entry must set open-pull-requests-limit: 0 (alerts only):\n{DEPENDABOT}"
    );
}

#[test]
fn dep_update_timer_runs_weekly_at_night() {
    let line = TIMER.lines().find(|line| line.starts_with("OnCalendar=")).unwrap();
    let rest = line
        .strip_prefix("OnCalendar=Sun *-*-* ")
        .unwrap_or_else(|| panic!("not a Sunday timer: {line}"));
    let hour: u32 = rest.split(':').next().unwrap().parse().unwrap();
    assert!(hour < 6, "the run starts in the night, after the quiet window: {line}");
    assert!(
        TIMER.contains("Persistent=true"),
        "a run missed while the machine was off must start at the next boot"
    );
}

#[test]
fn dep_update_service_runs_the_wrapper_command() {
    assert!(
        SERVICE.contains("ExecStart=%h/bin/dep-update run"),
        "the service runs the wrapper:\n{SERVICE}"
    );
    assert!(
        SERVICE.contains("TimeoutStartSec="),
        "a run that waits for a measurement must have a limit"
    );
}

#[test]
fn dep_update_runs_the_five_verify_steps_on_each_branch() {
    for step in ["(\"msrv\"", "(\"deny\"", "(\"build\"", "(\"race\"", "(\"smoke\""] {
        assert!(TOOL.contains(step), "the verify steps must include {step}");
    }
    assert!(
        TOOL.contains("test(golden_path)"),
        "the smoke step is the installed binary's golden path"
    );
    assert!(
        TOOL.contains("TOLERANCE = 0.10"),
        "the size and build-time budget is +10 % over main"
    );
}
