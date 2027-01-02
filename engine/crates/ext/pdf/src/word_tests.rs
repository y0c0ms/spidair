use super::*;
use crate::docx;

#[test]
fn the_date_is_utc_iso() {
    assert_eq!(date(UNIX_EPOCH), "1970-01-01T00:00:00Z");
    assert_eq!(
        date(UNIX_EPOCH + Duration::from_secs(1_798_743_599)),
        "2026-12-31T18:59:59Z"
    );
}

#[test]
fn a_file_word_holds_open_or_a_link_is_not_written() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.docx");
    fs::write(&file, docx::tests::REPORT).expect("written");
    let change = Proposal {
        old: "sixteen".into(),
        new: "thirty-two".into(),
    };
    for lock in ["~$port.docx", ".~lock.report.docx#"] {
        fs::write(dir.path().join(lock), "").expect("locked");
        let refused = accept_on_disk(&file, &change).expect_err(lock);
        assert!(refused.contains("open in Word"), "{refused}");
        fs::remove_file(dir.path().join(lock)).expect("unlocked");
    }
    #[cfg(unix)]
    {
        let link = dir.path().join("link.docx");
        std::os::unix::fs::symlink(&file, &link).expect("linked");
        assert!(accept_on_disk(&link, &change).is_err());
    }
    assert_eq!(fs::read(&file).expect("read"), docx::tests::REPORT);
}

#[test]
fn libreoffice_draws_the_tracked_change_and_the_file_is_not_touched() {
    if office(&std::env::var_os("PATH").expect("a PATH")).is_none() {
        eprintln!("skipped: no LibreOffice here");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.docx");
    fs::write(&file, docx::tests::REPORT).expect("written");
    let change = Proposal {
        old: "sixteen".into(),
        new: "thirty-two".into(),
    };
    let drawn = draw(&file, &dir.path().join("drawn"), std::slice::from_ref(&change)).expect("drawn");
    assert_eq!(drawn.first.map(|(p, _)| p), Some(change));
    assert!(fs::read(&drawn.pdf).expect("a pdf").starts_with(b"%PDF"));
    assert_eq!(fs::read(&file).expect("read"), docx::tests::REPORT);
}

#[test]
fn another_format_under_the_name_does_not_reach_libreoffice() {
    if office(&std::env::var_os("PATH").expect("a PATH")).is_none() {
        eprintln!("skipped: no LibreOffice here");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.docx");
    fs::write(&file, "<html><body>not a Word file</body></html>").expect("written");
    let refused = draw(&file, &dir.path().join("drawn"), &[]).expect_err("refused");
    assert!(refused.contains("not a .docx"), "{refused}");
}

/// A `.docx` with a picture that is only linked, from a server here: drawing it must not call that server.
#[test]
fn a_linked_picture_is_not_fetched() {
    if office(&std::env::var_os("PATH").expect("a PATH")).is_none() {
        eprintln!("skipped: no LibreOffice here");
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bound");
    listener.set_nonblocking(true).expect("nonblocking");
    let url = format!("http://{}/picture.png", listener.local_addr().expect("address"));
    let relation = format!(
        "<Relationship Id=\"rIdLinked\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" \
         Target=\"{url}\" TargetMode=\"External\"/></Relationships>"
    );
    let picture = "<w:p><w:r><w:drawing><wp:inline xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\">\
        <wp:extent cx=\"952500\" cy=\"952500\"/><wp:docPr id=\"77\" name=\"linked\"/>\
        <a:graphic xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\">\
        <a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
        <pic:pic xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
        <pic:nvPicPr><pic:cNvPr id=\"77\" name=\"linked\"/><pic:cNvPicPr/></pic:nvPicPr>\
        <pic:blipFill><a:blip xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" r:link=\"rIdLinked\"/>\
        <a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
        <pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"952500\" cy=\"952500\"/></a:xfrm><a:prstGeom prst=\"rect\"/></pic:spPr>\
        </pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>";
    let linked = docx::tests::with_part("word/document.xml", |xml| {
        xml.replacen("<w:body>", &format!("<w:body>{picture}"), 1)
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.docx");
    fs::write(&file, linked).expect("written");
    // The relationship goes into the same package.
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(fs::read(&file).expect("read"))).expect("a zip");
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..zip.len() {
        let mut part = zip.by_index(i).expect("a part");
        let name = part.name().expect("a name").into_owned();
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut part, &mut bytes).expect("read");
        if name == "word/_rels/document.xml.rels" {
            let xml = String::from_utf8(bytes).expect("utf-8");
            bytes = xml.replace("</Relationships>", &relation).into_bytes();
        }
        out.start_file(name, zip::write::SimpleFileOptions::default())
            .expect("started");
        out.write_all(&bytes).expect("written");
    }
    fs::write(&file, out.finish().expect("done").into_inner()).expect("written");
    draw(&file, &dir.path().join("drawn"), &[]).expect("drawn");
    assert!(
        listener
            .accept()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
        "LibreOffice asked the server for the linked picture"
    );
}

/// The place `y` looks for is what the drawn page's text holds: a deletion and a one-word replacement.
#[test]
fn the_place_of_a_change_is_on_the_drawn_page() {
    if office(&std::env::var_os("PATH").expect("a PATH")).is_none()
        || Command::new("pdftotext").arg("-v").output().is_err()
    {
        eprintln!("skipped: no LibreOffice or pdftotext here");
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("report.docx");
    fs::write(&file, docx::tests::REPORT).expect("written");
    for (old, new) in [("sixteen", "thirty-two"), ("closes the ", "")] {
        let change = Proposal {
            old: old.into(),
            new: new.into(),
        };
        let drawn = draw(&file, &dir.path().join("drawn"), std::slice::from_ref(&change)).expect("drawn");
        let text = Command::new("pdftotext")
            .arg(&drawn.pdf)
            .arg("-")
            .output()
            .expect("text")
            .stdout;
        let lines: Vec<String> = String::from_utf8_lossy(&text).lines().map(str::to_owned).collect();
        let place = drawn.first.expect("placed").1;
        assert!(
            crate::highlight::find(&lines, &place, 0).is_some(),
            "{place:?} in {lines:?}"
        );
    }
}

#[test]
fn the_date_counts_leap_days() {
    for (seconds, iso) in [
        (951_782_400, "2000-02-29T00:00:00Z"),
        (978_307_199, "2000-12-31T23:59:59Z"),
        (1_709_251_199, "2024-02-29T23:59:59Z"),
        (4_107_542_399, "2100-02-28T23:59:59Z"),
        (4_107_542_400, "2100-03-01T00:00:00Z"),
        (13_569_465_600, "2400-01-01T00:00:00Z"),
        (13_574_563_200, "2400-02-29T00:00:00Z"),
    ] {
        assert_eq!(date(UNIX_EPOCH + Duration::from_secs(seconds)), iso);
    }
}

#[test]
fn a_path_is_written_as_a_file_url() {
    assert_eq!(url(Path::new("/a b/c-d_e.f~g:1/é")), "file:///a%20b/c-d_e.f~g:1/%C3%A9");
    assert_eq!(url(Path::new("C:\\x y")), "file:///C:/x%20y");
}

#[test]
fn a_file_is_read_and_a_sidecar_is_plain_up_to_their_sizes() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("f");
    let sized = |bytes: u64| fs::File::create(&file).and_then(|f| f.set_len(bytes)).expect("sized");
    sized(32 * 1024 * 1024);
    assert!(read(&file).is_ok());
    sized(32 * 1024 * 1024 + 1);
    assert!(read(&file).is_err());
    assert_eq!(read(dir.path()), Err("it is not a file under 32 MB".to_owned()));
    sized(4 * 1024 * 1024 - 1);
    assert!(plain(&file));
    sized(4 * 1024 * 1024);
    assert!(!plain(&file));
    assert!(!plain(dir.path()));
    assert!(stamp_of(&file).is_some_and(|(len, _)| len == 4 * 1024 * 1024));
}

#[test]
fn the_drawing_profile_runs_nothing_and_follows_nothing() {
    let dir = tempfile::tempdir().expect("dir");
    harden(dir.path()).expect("written");
    let xcu = fs::read_to_string(dir.path().join("user/registrymodifications.xcu")).expect("read");
    for part in [
        "oor:path=\"/org.openoffice.Office.Common/Security/Scripting\"><prop oor:name=\"DisableMacrosExecution\"",
        "oor:path=\"/org.openoffice.Inet/Settings\"><prop oor:name=\"ooInetProxyType\"",
    ] {
        assert!(xcu.contains(part), "{part} in {xcu}");
    }
}

/// A `soffice` of shell: `body` runs with the folder it writes to as `$out` and the copy it draws as `$copy`.
#[cfg(unix)]
fn fake_office(body: &str) -> (tempfile::TempDir, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("soffice");
    let head = "#!/bin/sh\nfor a; do case $p in --outdir) out=$a;; esac; p=$a; copy=$a; done\n";
    fs::write(&file, format!("{head}{body}\n")).expect("write");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("mode");
    (dir, file)
}

#[cfg(unix)]
#[test]
fn a_drawing_runs_libreoffice_and_says_where_the_first_change_is() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("report.docx");
    fs::write(&file, crate::docx::tests::REPORT).expect("write");
    let (bin, program) = fake_office("/bin/sleep 0.3; /bin/cp \"$copy\" \"$out/report.pdf\"");
    assert_eq!(office(bin.path().as_os_str()), Some(program.clone()));
    assert_eq!(office(OsStr::new("relative")), None);

    let drawn_into = dir.path().join("drawn");
    let proposals = [
        Proposal {
            old: "sixteen".into(),
            new: "thirty-two".into(),
        },
        Proposal {
            old: "closes the".into(),
            new: "ends the".into(),
        },
    ];
    let within = Duration::from_secs(20);
    let drawn = draw_by(Some(program), within, &file, &drawn_into, &proposals).expect("drawn");
    assert_eq!(drawn.pdf, drawn_into.join("report.pdf"));
    assert!(drawn.marked);
    let (first, place) = drawn.first.expect("placed");
    assert_eq!(first, proposals[0]);
    assert!(
        place.contains("sixteenthirty-two") && !place.contains("ends"),
        "{place}"
    );
    // A change that was in the file before is not taken for the first proposal's.
    let earlier = Proposal {
        old: "batching".into(),
        new: "queueing".into(),
    };
    let tracked = crate::docx::tracked(crate::docx::tests::REPORT, &earlier, "2026-01-01T00:00:00Z").expect("tracked");
    let changed = dir.path().join("changed.docx");
    fs::write(&changed, tracked).expect("write");
    let (_keep, copies) = fake_office("/bin/cp \"$copy\" \"$out/changed.pdf\"");
    let again = draw_by(Some(copies), within, &changed, &drawn_into, &proposals[1..]).expect("drawn");
    let (_, place) = again.first.expect("placed");
    assert!(!place.contains("queueing"), "{place}");
    // An addition takes one id only, and is placed by it.
    let addition = [Proposal {
        old: "sixteen".into(),
        new: "sixteen more".into(),
    }];
    let (_keep, copies) = fake_office("/bin/cp \"$copy\" \"$out/report.pdf\"");
    let added = draw_by(Some(copies), within, &file, &dir.path().join("added"), &addition).expect("drawn");
    assert!(added.first.is_some_and(|(_, place)| place.contains("more")));
    // What was handed to it holds both changes, and the file itself none.
    let handed = fs::read(&drawn.pdf).expect("read");
    let text = crate::docx::text(&handed).expect("reads").join("\n");
    assert!(text.contains("thirty-two") && text.contains("ends the"), "{text}");
    assert_eq!(fs::read(&file).expect("read"), crate::docx::tests::REPORT);

    let (_bin, slow) = fake_office("exec /bin/sleep 3");
    let said = draw_by(Some(slow), Duration::from_millis(100), &file, &drawn_into, &[]);
    assert!(said.is_err_and(|e| e.contains("two minutes")));
    let none = draw_by(None, within, &file, &drawn_into, &[]);
    assert!(none.is_err_and(|e| e.contains("not installed")));
}

#[test]
fn a_drawing_asked_for_while_one_runs_is_drawn_after_it() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("report.docx");
    fs::write(&file, crate::docx::tests::REPORT).expect("write");
    let mut word = Word::new(&file, &dir.path().join("store"));
    assert!(!word.drawing());
    word.draw();
    assert!(word.drawing() && word.stamp.is_some());
    word.draw();
    for again in [true, false] {
        let until = Instant::now() + Duration::from_secs(150);
        let result = loop {
            if let Some(result) = word.drawn(Instant::now()) {
                break result;
            }
            assert!(Instant::now() < until, "never drawn");
            std::thread::sleep(Duration::from_millis(20));
        };
        // With `LibreOffice` a drawing, without it the reason.
        match result {
            Ok(pdf) => assert!(pdf.is_file()),
            Err(e) => assert!(e.contains("LibreOffice"), "{e}"),
        }
        assert_eq!(word.drawing(), again);
    }
}

/// The first proposal is gone to; one that queues behind it is not, and the kept file is replaced, never written through.
#[test]
fn a_first_proposal_is_gone_to_and_a_queued_one_is_not() {
    let dir = tempfile::tempdir().expect("dir");
    let file = dir.path().join("report.docx");
    fs::write(&file, crate::docx::tests::REPORT).expect("write");
    let mut word = Word::new(&file, &dir.path().join("store"));
    let proposal = |old: &str| Proposal {
        old: old.into(),
        new: "x".into(),
    };
    word.propose(proposal("sixteen")).expect("taken");
    assert!(word.go);
    word.go = false;
    word.propose(proposal("closes the")).expect("taken");
    assert!(!word.go);
    assert_eq!(word.keep(), Ok(()), "kept again over its own file");
}
