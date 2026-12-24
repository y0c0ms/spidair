//! The helper binary over its real stdio: the protocol a client speaks, and a clean exit when its input closes.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use spidair_pdf::annot::{Annot, Shape};
use spidair_pdf::wire::{Envelope, Reply, Request};

#[path = "../src/fixture.rs"]
mod fixture;

#[test]
fn the_helper_answers_info_render_and_text_then_exits_when_its_input_closes() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let pdf = dir.path().join("hello.pdf");
    fixture::write_hello(&pdf).expect("the fixture is written");
    let helper =
        std::env::var("NEXTEST_BIN_EXE_spidair-pdf").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair-pdf").to_owned());
    let mut child = Command::new(helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the helper starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let path = pdf.display().to_string().replace('\\', "\\\\");
    writeln!(stdin, r#"{{"id":1,"op":"info","path":"{path}"}}"#).expect("write");
    writeln!(
        stdin,
        r#"{{"id":2,"op":"render","path":"{path}","page":0,"scale":1.0,"x":0,"y":0,"w":200,"h":300}}"#
    )
    .expect("write");
    writeln!(stdin, r#"{{"id":3,"op":"text","path":"{path}","page":0}}"#).expect("write");
    drop(stdin);
    let replies: Vec<Reply> = stdout
        .lines()
        .map(|l| serde_json::from_str(&l.expect("a line")).expect("a reply"))
        .collect();
    let status = child.wait().expect("the helper exits");
    assert!(status.success(), "the helper exits cleanly when its input closes");
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0].id, 1);
    assert_eq!(replies[0].pages.as_ref().map(Vec::len), Some(1));
    assert_eq!(replies[1].size, Some((200, 300)));
    assert!(
        replies[1].png.as_deref().is_some_and(|p| !p.is_empty()),
        "the render has a PNG"
    );
    assert!(
        replies[2].text.as_deref().is_some_and(|t| t.contains("Hello")),
        "{:?}",
        replies[2].text
    );
}

/// Sends `requests` to a helper of its own and gives its replies.
#[expect(clippy::expect_used, reason = "a test's own helper: a failure here is the test's")]
fn ask(requests: &[Request]) -> Vec<Reply> {
    let helper =
        std::env::var("NEXTEST_BIN_EXE_spidair-pdf").unwrap_or_else(|_| env!("CARGO_BIN_EXE_spidair-pdf").to_owned());
    let mut child = Command::new(helper)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the helper starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    for (id, request) in (1..).zip(requests) {
        let request = request.clone();
        let line = serde_json::to_string(&Envelope { id, request }).expect("a request");
        writeln!(stdin, "{line}").expect("write");
    }
    drop(stdin);
    let replies = stdout
        .lines()
        .map(|l| serde_json::from_str(&l.expect("a line")).expect("a reply"))
        .collect();
    assert!(child.wait().expect("the helper exits").success());
    replies
}

#[test]
fn a_mark_saved_in_the_pdf_is_read_back_and_left_out_of_its_page() {
    let dir = tempfile::tempdir().expect("a temp dir");
    let path = dir.path().join("turned.pdf");
    fixture::write_page(&path, &[("Rotate", 90.into())]).expect("the fixture is written");
    let mark = Annot {
        id: "spidair-1".into(),
        page: 0,
        color: [221, 51, 51],
        width: 3.0,
        filled: true,
        shape: Shape::Rect {
            rect: [20.0, 30.0, 120.0, 80.0],
        },
    };
    let render = Request::Render {
        path: path.clone(),
        page: 0,
        scale: 1.0,
        x: 0,
        y: 0,
        w: 300,
        h: 300,
        annots: Vec::new(),
        marks: Vec::new(),
    };
    let info = Request::Info { path: path.clone() };
    let save = Request::Save {
        path: path.clone(),
        out: path,
        annots: vec![mark.clone()],
        notes: Vec::new(),
        seen: None,
    };
    let mut drawn_over = render.clone();
    if let Request::Render { annots, .. } = &mut drawn_over {
        annots.push(mark.clone());
    }
    let replies = ask(&[render.clone(), save, info, render, drawn_over]);
    assert_eq!(replies[1].error, None);
    assert!(replies[0].png.is_some(), "{:?}", replies[0].error);
    assert_ne!(
        replies[4].png, replies[0].png,
        "the mark is in the window that is compared"
    );
    assert_eq!(replies[2].annots.len(), 1);
    assert!(replies[2].annots[0].looks_like(&mark), "{:?}", replies[2].annots);
    assert_eq!(
        replies[0].png, replies[3].png,
        "the page's picture does not have the mark: the tab draws it"
    );
}
