//! Tests of [`super`].

use super::*;
use std::sync::Mutex;

/// `main.tex` with `body` as its source, and tools whose previews are kept in the same temporary folder.
fn document(body: &str) -> (tempfile::TempDir, PathBuf, TexTools) {
    let dir = tempfile::tempdir().expect("dir");
    let main = dir.path().join("thesis").join("main.tex");
    fs::create_dir_all(dir.path().join("thesis")).expect("dir");
    fs::write(&main, body).expect("write");
    let mut tools = TexTools::from_env();
    tools.cache = dir.path().join("spidair/tex-preview");
    (dir, main, tools)
}

/// A folder with the shell script `body` as the program `name` in it: the search path of a build under test.
#[cfg(unix)]
fn programs(name: &str, body: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join(name);
    fs::write(&file, format!("#!/bin/sh\n{body}\n")).expect("write");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("mode");
    dir
}

/// A `latexmk` that writes down its arguments and makes the PDF and `SyncTeX` file in the output folder.
#[cfg(unix)]
const MAKES: &str = r#"for a in "$@"; do case "$a" in -outdir=*) out=${a#-outdir=};; esac; done
echo "$@" >"$out/ran"; echo %PDF >"$out/main.pdf"; echo s >"$out/main.synctex.gz""#;

#[cfg(unix)]
#[test]
fn a_preview_is_built_in_the_cache_and_nothing_is_written_beside_the_sources() {
    let (_dir, main, mut tools) = document("\\documentclass{article}\n\\include{chapters/a}\n");
    let sources_dir = main.parent().expect("folder");
    fs::create_dir(sources_dir.join("chapters")).expect("dir");
    fs::write(sources_dir.join("chapters/a.tex"), "a\n").expect("write");
    let latexmk = programs("latexmk", MAKES);
    tools.search = latexmk.path().into();
    compile(&main, &tools).expect("built");
    let pdf = tools.preview(&main);
    assert!(pdf.starts_with(&tools.cache) && pdf.is_file() && pdf.with_extension("synctex.gz").is_file());
    assert_eq!(source_dir_of(&pdf).as_deref(), Some(sources_dir));
    assert_eq!(source_dir_of(&main).as_deref(), Some(sources_dir));
    assert_eq!(
        fs::read_dir(sources_dir).expect("read").count(),
        2,
        "only what he wrote"
    );
    assert!(tools.folder(&main).join("build/chapters").is_dir());
    let ran = fs::read_to_string(tools.folder(&main).join("build/ran")).expect("ran");
    for flag in [
        "-norc ",
        "-pdf ",
        "-pdflatex=pdflatex -no-shell-escape",
        "-synctex=1",
        "-outdir=",
    ] {
        assert!(ran.contains(flag), "{flag}: {ran}");
    }
    assert!(is_newer(&pdf, &main));
}

#[cfg(unix)]
#[test]
fn a_failed_build_keeps_the_preview_before_and_says_the_first_error_and_its_line() {
    let (_dir, main, mut tools) = document("x\n");
    let good = programs("latexmk", MAKES);
    tools.search = good.path().into();
    compile(&main, &tools).expect("built");
    let failing = programs(
        "latexmk",
        r#"for a in "$@"; do case "$a" in -outdir=*) out=${a#-outdir=};; esac; done
printf 'x\n./main.tex:7: Undefined control sequence.\n./main.tex:9: more\n' >"$out/main.log"; exit 1"#,
    );
    tools.search = failing.path().into();
    assert_eq!(
        compile(&main, &tools),
        Err("main.tex:7: Undefined control sequence.".to_owned())
    );
    assert!(tools.preview(&main).is_file());

    let slow = programs("latexmk", "exec /bin/sleep 3");
    tools.search = slow.path().into();
    tools.within = Duration::from_millis(100);
    assert_eq!(
        compile(&main, &tools),
        Err("stopped: the build ran too long".to_owned())
    );

    tools.search = OsString::new();
    assert!(!tools.can_build());
    assert!(compile(&main, &tools).expect_err("no programs").contains("installed"));
    // A folder of `PATH` that is not absolute is not searched: it could be the document's own.
    assert!(on_path("sh", OsStr::new("../../../../../../../../../../../../bin")).is_none());
    assert!(on_path("sh", OsStr::new("/bin")).is_some());
}

#[cfg(unix)]
#[test]
fn without_latexmk_the_engine_runs_the_bibliography_between_its_passes() {
    let (_dir, main, mut tools) = document("x\n");
    let bin = programs(
        "pdflatex",
        r#"for a in "$@"; do case "$a" in -output-directory=*) out=${a#-output-directory=};; esac; done
echo tex >>"$out/ran"; echo '\bibdata{refs}' >"$out/main.aux"; echo %PDF >"$out/main.pdf""#,
    );
    fs::copy(
        programs("bibtex", "echo bib >>ran").path().join("bibtex"),
        bin.path().join("bibtex"),
    )
    .expect("copy");
    tools.search = bin.path().into();
    compile(&main, &tools).expect("built");
    let ran = fs::read_to_string(tools.folder(&main).join("build/ran")).expect("ran");
    assert_eq!(ran, "tex\nbib\ntex\ntex\n");
}

#[test]
fn the_engine_is_read_from_the_document() {
    let both = programs_of(&["xelatex", "lualatex"]);
    let none = OsString::new();
    for (body, search, engine) in [
        ("\\documentclass{article}\n", &both.1, Engine::Pdf),
        ("\\usepackage{fontspec}\n", &both.1, Engine::Xe),
        ("\\usepackage[math-style=ISO]{unicode-math}\n", &both.1, Engine::Xe),
        ("\\usepackage{fontspec}\n", &none, Engine::Lua),
        ("\\usepackage{fontspec,luacode}\n", &both.1, Engine::Lua),
        ("% \\usepackage{fontspec}\n", &both.1, Engine::Pdf),
        ("% !TeX program = lualatex\n", &both.1, Engine::Lua),
        ("%!TEX TS-program = xelatex\n", &both.1, Engine::Xe),
        (
            "% !TeX program = pdflatex\n\\usepackage{fontspec}\n",
            &both.1,
            Engine::Pdf,
        ),
    ] {
        let (_dir, main, _) = document(body);
        assert_eq!(Engine::of(&main, search), engine, "{body}");
    }
}

fn programs_of(names: &[&str]) -> (tempfile::TempDir, OsString) {
    let dir = tempfile::tempdir().expect("dir");
    for name in names {
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        fs::write(dir.path().join(file), "").expect("write");
    }
    let search = dir.path().into();
    (dir, search)
}

#[test]
fn the_sources_are_the_chapters_bibliography_pictures_and_own_packages() {
    let (_dir, main, _) = document(
        "\\documentclass{own}\n\\usepackage{mine,graphicx}\n\\input{ch}\n\\includegraphics[width=1cm]{fig}\n\
         \\bibliography{refs}\n% \\input{no}\n",
    );
    let dir = main.parent().expect("folder");
    for name in [
        "ch.tex",
        "fig.png",
        "refs.bib",
        "own.cls",
        "mine.sty",
        "no.tex",
        "other.txt",
    ] {
        fs::write(dir.join(name), "x\n").expect("write");
    }
    let mut named: Vec<String> = sources(&main)
        .iter()
        .map(|f| f.file_name().expect("name").to_string_lossy().into_owned())
        .collect();
    named.sort();
    assert_eq!(
        named,
        ["ch.tex", "fig.png", "main.tex", "mine.sty", "own.cls", "refs.bib"]
    );
    let pdf = dir.join("main.pdf");
    assert!(!is_newer(&pdf, &main));
    fs::write(&pdf, "%PDF").expect("write");
    assert!(is_newer(&pdf, &main));
    let later = SystemTime::now() + Duration::from_secs(60);
    let picture = fs::File::options().write(true).open(dir.join("fig.png")).expect("open");
    picture.set_modified(later).expect("date");
    assert!(!is_newer(&pdf, &main));
}

#[test]
fn a_log_without_file_lines_still_gives_the_line() {
    assert_eq!(
        first_error("! Emergency stop.\n<*> x\nl.12 \\foo\n"),
        Some("line 12: Emergency stop.".to_owned())
    );
    assert_eq!(first_error("all good\n"), None);
}

/// A folder that tries to run things: a `\write18` in the source and a `latexmkrc`, which is Perl code. Neither runs.
/// Needs a TeX installation; without one there is nothing to see.
#[cfg(unix)]
#[test]
fn a_hostile_folder_runs_nothing_when_it_is_built() {
    let (_dir, main, tools) =
        document("\\documentclass{article}\\begin{document}\\immediate\\write18{touch escaped}Hi\\end{document}\n");
    let dir = main.parent().expect("folder");
    for rc in ["latexmkrc", ".latexmkrc"] {
        fs::write(dir.join(rc), "system('touch from_rc');\n$pdflatex = 'touch from_rc';\n").expect("write");
    }
    let built = compile(&main, &tools);
    for folder in [dir.to_path_buf(), tools.folder(&main).join("build")] {
        assert!(!folder.join("escaped").exists(), "shell escape ran");
        assert!(!folder.join("from_rc").exists(), "a latexmkrc ran");
    }
    if on_path("pdflatex", &tools.search).is_some() {
        built.expect("builds");
        assert!(tools.preview(&main).is_file());
    }
}

/// Review of 31 Dec, P1.4: a second `y` during a build started another one on the same `.aux`.
#[test]
fn one_build_of_a_root_runs_at_a_time_and_a_call_during_it_gets_the_next() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (running, built) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (go, held) = std::sync::mpsc::channel::<()>();
    let held = Arc::new(Mutex::new(held));
    let ask = || {
        let (running, built, held) = (running.clone(), built.clone(), held.clone());
        build_in_turn(PathBuf::from("/in/turn/preview"), move || {
            assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0, "two builds at once");
            held.lock().expect("lock").recv().expect("let on");
            running.fetch_sub(1, Ordering::SeqCst);
            built.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };
    let first = ask();
    let until = Instant::now() + Duration::from_secs(10);
    while running.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < until, "the build never started");
        std::thread::yield_now();
    }
    let (second, third) = (ask(), ask());
    go.send(()).expect("first");
    go.send(()).expect("second");
    for answer in [first, second, third] {
        answer
            .recv_timeout(Duration::from_secs(10))
            .expect("answered")
            .expect("built");
    }
    assert_eq!(built.load(Ordering::SeqCst), 2);
}

/// Chapters, a picture and a bibliography resolve from the cache, and `SyncTeX` names the sources where they are.
/// Needs `latexmk` and `bibtex`; without them there is nothing to see.
#[test]
fn a_document_of_many_files_builds_from_the_cache() {
    let (_dir, main, tools) = document(
        "\\documentclass{report}\\usepackage{graphicx}\\begin{document}\n\\include{chapters/a}\n\
         \\includegraphics[width=2cm]{figs/dot}\n\\bibliographystyle{plain}\\bibliography{refs}\\end{document}\n",
    );
    if ["latexmk", "pdflatex", "bibtex"]
        .iter()
        .any(|p| on_path(p, &tools.search).is_none())
    {
        return;
    }
    let dir = main.parent().expect("folder");
    fs::create_dir(dir.join("chapters")).expect("dir");
    fs::create_dir(dir.join("figs")).expect("dir");
    fs::write(dir.join("chapters/a.tex"), "\\chapter{A}\nSee \\cite{k}.\n").expect("write");
    fs::write(
        dir.join("refs.bib"),
        "@book{k, title={T}, author={A B}, year={2000}, publisher={P}}\n",
    )
    .expect("write");
    // A 1×1 grey PNG.
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\0\0\0\0:~\x9bU\0\0\0\nIDATx\x9cch\0\0\0\x82\0\x81w\xcd\x72\xb6\0\0\0\0IEND\xaeB`\x82";
    fs::write(dir.join("figs/dot.png"), png).expect("write");
    compile(&main, &tools).expect("built");
    let build = tools.folder(&main).join("build");
    assert!(read(&build.join("main.bbl")).contains("bibitem{k}"));
    assert!(!read(&build.join("main.log")).contains("undefined references"));
    assert!(tools.preview(&main).with_extension("synctex.gz").is_file());
    assert_eq!(fs::read_dir(dir).expect("read").count(), 4, "only what he wrote");
}
