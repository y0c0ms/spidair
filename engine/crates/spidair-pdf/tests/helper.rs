//! The helper binary over its real stdio: the protocol a client speaks, and a clean exit when its input closes.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use spidair_pdf::wire::Reply;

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
