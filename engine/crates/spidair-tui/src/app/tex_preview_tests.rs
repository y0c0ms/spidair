//! Tests of [`super`], with a `latexmk` of their own.

#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::*;
use crate::theme::Theme;

/// An app that builds with a `latexmk` which copies the source into the PDF, or fails when it says `BAD`, and a document.
fn app() -> (tempfile::TempDir, App, PathBuf) {
    let dir = tempfile::tempdir().expect("dir");
    let main = dir.path().join("main.tex");
    fs::write(
        &main,
        "\\documentclass{article}\n\\begin{document}\nx\n\\end{document}\n",
    )
    .expect("write");
    let latexmk = dir.path().join("latexmk");
    let body = r#"#!/bin/sh
for a in "$@"; do case "$a" in -outdir=*) out=${a#-outdir=};; esac; done
if /bin/grep -q BAD main.tex; then echo './main.tex:3: Bad.' >"$out/main.log"; exit 1; fi
/bin/cp main.tex "$out/main.pdf""#;
    fs::write(&latexmk, body).expect("write");
    fs::set_permissions(&latexmk, fs::Permissions::from_mode(0o755)).expect("mode");
    let mut app = App::new(Theme::default());
    app.tex.tools.search = dir.path().into();
    app.tex.tools.cache = dir.path().join("spidair/tex-preview");
    (dir, app, main)
}

/// Ticks, the clock run ahead past the looks and the settling, until `done`.
fn until(app: &mut App, done: impl Fn(&App) -> bool) {
    let limit = Instant::now() + Duration::from_secs(10);
    let mut now = Instant::now();
    while !done(app) {
        assert!(Instant::now() < limit, "never happened");
        now += Duration::from_millis(700);
        app.tick_tex_preview(now);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn building(app: &App) -> bool {
    app.tex.watched.as_ref().is_some_and(|w| w.building.is_some())
}

#[test]
fn a_changed_source_is_built_again_and_a_failed_build_keeps_the_preview() {
    let (_dir, mut app, main) = app();
    let preview = app.tex.tools.preview(&main);
    app.tex.watch(&main, &main, 1, true, true);
    assert!(app.tex.next_deadline(Instant::now()).is_some());
    until(&mut app, |app| !building(app));
    assert!(preview.is_file());
    assert!(!main.with_extension("pdf").exists(), "nothing beside the source");

    // No view has it open and none is waited for: nothing more is built.
    fs::write(&main, "changed once\n").expect("write");
    until(&mut app, |app| app.tex.watched.is_none());
    assert!(!fs::read_to_string(&preview).expect("read").contains("once"));

    // A page that is waited for is built for.
    app.tex.watch(&main, &main, 1, false, true);
    fs::write(&main, "changed twice\n").expect("write");
    until(&mut app, |app| {
        fs::read_to_string(&preview).is_ok_and(|text| text.contains("twice")) && !building(app)
    });

    app.tex.watch(&main, &main, 1, false, true);
    fs::write(&main, "BAD\n").expect("write");
    until(&mut app, building);
    until(&mut app, |app| !building(app));
    let mut term = Terminal::new(TestBackend::new(120, 30)).expect("terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let shown: String = term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect();
    assert!(shown.contains("main.tex:3: Bad."), "{shown}");
    assert!(fs::read_to_string(&preview).expect("read").contains("twice"));
}
