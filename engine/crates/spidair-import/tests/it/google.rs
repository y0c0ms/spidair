//! The Google reader on fixture directories and a fake gcloud.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use spidair_import::google::{GoogleFound, parse_configurations, read_with};
use spidair_import::{Found, HarnessId, Offer, Paths, detect, read};

const ADC: &str = "FAKE-ADC-REFRESH-0001";

const LIST: &str = r#"[
  {"name":"default","is_active":true,"properties":{"core":{"account":"a@example.test","project":"proj-one"}}},
  {"name":"eu","is_active":false,"properties":{"core":{"account":"b@example.test","project":"proj-two"},"compute":{"region":"europe-west4"}}},
  {"name":"empty","is_active":false,"properties":{"core":{"account":"c@example.test"}}}
]"#;

fn lookup(vars: Vec<(String, String)>) -> impl Fn(&str) -> Option<String> {
    move |k| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
}

fn unix(home: &Path, path: &Path) -> Paths {
    let vars = vec![("HOME".into(), home.display().to_string())];
    let mut paths = Paths::from_env(&lookup(vars), false);
    // The one PATH directory by hand: the Unix split on `:` would cut the drive off a Windows temp dir (`D:\...`).
    paths.path_dirs = vec![path.to_path_buf()];
    paths
}

/// As [`unix`], with the host's rules: a test that finds a program on PATH. On Windows the temp dir is `D:\...`, and
/// Unix rules split it on `:`, losing the drive.
fn host(home: &Path, path: &Path) -> Paths {
    let vars = vec![
        ("HOME".into(), home.display().to_string()),
        ("PATH".into(), path.display().to_string()),
    ];
    Paths::from_env(&lookup(vars), cfg!(windows))
}

fn google(found: Found) -> (GoogleFound, Vec<PathBuf>) {
    let Found::Installed(h) = found else {
        panic!("not installed")
    };
    assert_eq!(h.id, HarnessId::Google);
    assert_eq!(h.rows, vec![]);
    let Offer::Google(g) = h.offers.into_iter().next().unwrap() else {
        panic!("no Google offer")
    };
    (g, h.source)
}

fn ok(out: &'static str) -> impl Fn(&Path, &[&str], Duration) -> Result<String, String> {
    move |_, _, _| Ok(out.to_string())
}

fn fake_exe(dir: &Path, name: &str) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join(name), "").unwrap();
}

#[test]
fn parses_configurations_and_skips_those_without_a_project() {
    let p = parse_configurations(LIST).unwrap();
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].configuration, "default");
    assert_eq!(p[0].project, "proj-one");
    assert_eq!(p[0].account.as_deref(), Some("a@example.test"));
    assert!(p[0].active);
    assert_eq!(p[0].location(), "global");
    assert_eq!(p[1].region.as_deref(), Some("europe-west4"));
    assert_eq!(p[1].location(), "europe-west4");
    assert!(!p[1].active);
}

#[test]
fn parser_rejects_garbage() {
    assert!(parse_configurations("not json").is_err());
    assert!(parse_configurations(r#"{"a":1}"#).is_err());
    assert_eq!(parse_configurations("[1,{},{\"name\":\"x\"}]").unwrap(), vec![]);
}

#[test]
fn nothing_is_not_installed() {
    let d = tempfile::tempdir().unwrap();
    let p = unix(d.path(), &d.path().join("bin"));
    assert_eq!(read(HarnessId::Google, &p).unwrap(), Found::NotInstalled);
    let all = detect(&p);
    assert_eq!(all.last().unwrap().1.as_ref().unwrap(), &Found::NotInstalled);
}

#[test]
fn agy_alone_is_antigravity() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    fake_exe(&bin, "agy");
    let (g, source) = google(read_with(&host(d.path(), &bin), &ok("[]")).unwrap());
    assert!(g.antigravity && g.gcloud.is_none() && !g.adc && g.local_core.is_none() && !g.omp_grant);
    assert_eq!((g.projects, g.notes), (vec![], vec![]));
    assert_eq!(source, vec![bin.join("agy")]);
}

#[test]
fn gemini_antigravity_dir_alone_is_antigravity() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join(".gemini").join("antigravity-ide")).unwrap();
    fs::create_dir_all(d.path().join(".gemini").join("other")).unwrap();
    let (g, _) = google(read_with(&unix(d.path(), &d.path().join("bin")), &ok("[]")).unwrap());
    assert!(g.antigravity);
    // A different ~/.gemini directory alone is nothing.
    let e = tempfile::tempdir().unwrap();
    fs::create_dir_all(e.path().join(".gemini").join("other")).unwrap();
    assert_eq!(
        read_with(&unix(e.path(), &e.path().join("bin")), &ok("[]")).unwrap(),
        Found::NotInstalled
    );
}

#[test]
fn gcloud_projects_come_from_the_runner() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    fake_exe(&bin, "gcloud");
    let seen = std::cell::RefCell::new(Vec::new());
    let runner = |prog: &Path, args: &[&str], t: Duration| {
        seen.borrow_mut().push((prog.to_path_buf(), args.join(" "), t));
        Ok(LIST.to_string())
    };
    let (g, _) = google(read_with(&host(d.path(), &bin), &runner).unwrap());
    assert_eq!(g.gcloud, Some(bin.join("gcloud")));
    assert_eq!(g.projects.len(), 2);
    assert!(!g.antigravity);
    let seen = seen.borrow();
    assert_eq!(seen[0].1, "config configurations list --format=json");
    assert_eq!(seen[0].2, Duration::from_secs(10));
}

#[test]
fn adc_is_presence_only_and_never_shown() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    fake_exe(&bin, "gcloud");
    let cfg = d.path().join(".config").join("gcloud");
    fs::create_dir_all(&cfg).unwrap();
    fs::write(
        cfg.join("application_default_credentials.json"),
        format!(r#"{{"refresh_token":"{ADC}"}}"#),
    )
    .unwrap();
    let (g, _) = google(read_with(&unix(d.path(), &bin), &ok("garbage")).unwrap());
    assert!(g.adc);
    assert_eq!(g.projects, vec![]);
    assert_eq!(g.notes.len(), 1);
    let shown = format!("{g:?}");
    assert!(!shown.contains(ADC) && !shown.contains("refresh_token"));
}

#[test]
fn gcloud_config_dir_alone_is_detected() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join(".config").join("gcloud")).unwrap();
    let (g, _) = google(read_with(&unix(d.path(), &d.path().join("bin")), &ok("[]")).unwrap());
    assert!(g.gcloud.is_none() && !g.adc);
    assert_eq!(g.notes, Vec::<String>::new());
}

#[test]
fn local_core_present_and_absent() {
    let d = tempfile::tempdir().unwrap();
    let direct = d.path().join("direct");
    let vars = vec![
        ("HOME".into(), d.path().display().to_string()),
        ("GEMINI_DIRECT_DIR".into(), direct.display().to_string()),
    ];
    let p = Paths::from_env(&lookup(vars), false);
    fs::create_dir_all(&direct).unwrap();
    assert_eq!(read_with(&p, &ok("[]")).unwrap(), Found::NotInstalled);
    fs::create_dir_all(direct.join("core")).unwrap();
    let (g, _) = google(read_with(&p, &ok("[]")).unwrap());
    assert_eq!(g.local_core, Some(direct.join("core")));
}

#[test]
fn local_core_default_dir_is_under_home() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join(".gemini-direct").join("core")).unwrap();
    let (g, _) = google(read_with(&unix(d.path(), &d.path().join("bin")), &ok("[]")).unwrap());
    assert_eq!(g.local_core, Some(d.path().join(".gemini-direct").join("core")));
}

#[test]
fn windows_rules_compute_the_gcloud_dir_on_any_platform() {
    let vars = vec![("APPDATA".into(), r"C:\Users\u\AppData\Roaming".into())];
    let p = Paths::from_env(&lookup(vars.clone()), true);
    assert_eq!(
        p.gcloud_config_dir().unwrap().display().to_string().replace('/', "\\"),
        r"C:\Users\u\AppData\Roaming\gcloud"
    );
    let mut vars = vars;
    vars.push(("CLOUDSDK_CONFIG".into(), r"D:\sdk".into()));
    let p = Paths::from_env(&lookup(vars), true);
    assert_eq!(p.gcloud_config_dir(), Some(PathBuf::from(r"D:\sdk")));
}

#[cfg(windows)]
#[test]
fn windows_rules_appdata_and_cloudsdk_config() {
    let d = tempfile::tempdir().unwrap();
    let appdata = d.path().join("AppData");
    let adc = appdata.join("gcloud");
    fs::create_dir_all(&adc).unwrap();
    fs::write(adc.join("application_default_credentials.json"), ADC).unwrap();
    let vars = vec![("APPDATA".into(), appdata.display().to_string())];
    let p = Paths::from_env(&lookup(vars), true);
    let (g, _) = google(read_with(&p, &ok("[]")).unwrap());
    assert!(g.adc);

    let other = d.path().join("sdk");
    fs::create_dir_all(&other).unwrap();
    let vars = vec![
        ("APPDATA".into(), appdata.display().to_string()),
        ("CLOUDSDK_CONFIG".into(), other.display().to_string()),
    ];
    let p = Paths::from_env(&lookup(vars), true);
    let (g, source) = google(read_with(&p, &ok("[]")).unwrap());
    assert!(!g.adc, "CLOUDSDK_CONFIG wins over %APPDATA%");
    assert_eq!(source, vec![other]);
}

#[cfg(windows)]
#[test]
fn windows_finds_gcloud_cmd_on_path() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    fake_exe(&bin, "gcloud.cmd");
    let vars = vec![("PATH".into(), bin.display().to_string())];
    let p = Paths::from_env(&lookup(vars), true);
    let (g, _) = google(read_with(&p, &ok(LIST)).unwrap());
    assert_eq!(g.gcloud, Some(bin.join("gcloud.cmd")));
    assert_eq!(g.projects.len(), 2);
}

#[test]
fn failing_runner_is_a_note() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    fake_exe(&bin, "gcloud");
    let fail = |_: &Path, _: &[&str], _: Duration| Err::<String, _>("exited with code 1".to_string());
    let (g, _) = google(read_with(&unix(d.path(), &bin), &fail).unwrap());
    assert_eq!(g.projects, vec![]);
    assert_eq!(
        g.notes,
        vec!["gcloud configurations list: exited with code 1".to_string()]
    );
}

#[test]
fn counts_sign_ins_and_endpoints() {
    let d = tempfile::tempdir().unwrap();
    let bin = d.path().join("bin");
    fake_exe(&bin, "gcloud");
    fake_exe(&bin, "agy");
    fs::create_dir_all(d.path().join(".gemini-direct").join("core")).unwrap();
    let Found::Installed(h) = read_with(&unix(d.path(), &bin), &ok(LIST)).unwrap() else {
        panic!()
    };
    assert_eq!(h.counts().summary(), "2 endpoints, 2 sign-ins");
    let Found::Installed(h) = read_with(&unix(d.path(), &bin), &ok("[]")).unwrap() else {
        panic!()
    };
    assert_eq!(h.counts().summary(), "2 sign-ins");
}

#[cfg(unix)]
mod fake_gcloud {
    use std::os::unix::fs::PermissionsExt;

    use spidair_import::google::run_program;

    use super::*;

    fn script(bin: &Path, body: &str) {
        fs::create_dir_all(bin).unwrap();
        let f = bin.join("gcloud");
        fs::write(&f, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn real_run_reads_the_fixture_list() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        script(
            &bin,
            &format!(
                "[ \"$1 $2 $3 $4\" = \"config configurations list --format=json\" ] || exit 3\ncat <<'EOF'\n{LIST}\nEOF"
            ),
        );
        let (g, _) = google(read(HarnessId::Google, &unix(d.path(), &bin)).unwrap());
        assert_eq!(g.projects.len(), 2);
        assert!(g.projects[0].active && !g.projects[1].active);
        assert_eq!(g.notes, Vec::<String>::new());
    }

    #[test]
    fn real_run_exit_1_is_a_note() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        script(&bin, "echo oops >&2\nexit 1");
        let (g, _) = google(read(HarnessId::Google, &unix(d.path(), &bin)).unwrap());
        assert_eq!(g.projects, vec![]);
        assert_eq!(g.notes.len(), 1);
        assert!(g.notes[0].contains("code 1"));
    }

    #[test]
    fn real_run_garbage_is_a_note() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        script(&bin, "echo '<html>'");
        let (g, _) = google(read(HarnessId::Google, &unix(d.path(), &bin)).unwrap());
        assert_eq!(g.projects, vec![]);
        assert_eq!(g.notes.len(), 1);
    }

    #[test]
    fn runner_kills_a_program_that_sleeps_past_the_timeout() {
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin");
        script(&bin, "exec sleep 30");
        let t = std::time::Instant::now();
        let r = run_program(&bin.join("gcloud"), &["x"], Duration::from_millis(200));
        assert_eq!(r, Err("timed out".to_string()));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn runner_reports_a_missing_program() {
        let r = run_program(Path::new("/nonexistent/gcloud"), &[], Duration::from_secs(1));
        assert!(r.is_err());
    }
}
