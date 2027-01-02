//! The `document` tool (pdf-agent, 2026-12-30): the model shows a PDF in the PDF tab, goes to a page or a text, zooms, and
//! marks the text as its own highlight. It rides an unlisted lazy bundle (see `setup::UNLISTED_TOOLS`): `enable_tools` does
//! not name it, so no declaration a session has sent changes; a prompt that speaks of a PDF loads it, as `tool_search` does.
//! Only the interactive TUI registers it. The app hands the call to the PDF view (`spidair_tui::panel::side::document`).

use std::time::Duration;

use serde_json::{Value, json};
use spidair_tui::app::UiRequest;
use spidair_tui::panel::edit::{Proposal, applied, occurrences};
use spidair_tui::panel::side::document::{
    Change, DocCall, DocRequest, Read, Target, Zoom, is_source, is_word, typed_path,
};
use spidair_types::{BoxFuture, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

/// The tool name the model calls.
pub(crate) const TOOL_NAME: &str = "document";

/// How long a call waits for the view: a search reads the text of the pages it passes.
const ANSWER_WITHIN: Duration = Duration::from_mins(2);

/// What the model reads about the tool. Kept short: it is sent with every request once loaded.
const DESCRIPTION: &str = "Show a PDF in the Canvas tab; the operator keeps his keys. Fields are optional and run in order: \
    path opens a PDF; page (from 1) or text goes there (text: from that page or the one shown on; alone again: its next \
    place; ≈ in the answer: only most of its words, not marked); zoom: fit (the text fills the view), width, in, out; mark: \
    true highlights the text, with an optional note; unmark removes your marks holding that text, or \"all\"; get: screen \
    (page, selection) or marks (yours); copy: true writes a copy with the marks, only if the operator asks. The PDF itself \
    is never changed.";

/// The tool that proposes changes to a source written together. A tool of its own: `document`'s declaration stays the bytes
/// a session that loaded it has already sent, so no such session reads its cached prompt again.
pub(crate) const PROPOSE_NAME: &str = "propose_edit";

/// What the model reads about [`PROPOSE_NAME`].
const PROPOSE_DESCRIPTION: &str = "Propose a change to a .tex or .md document you write with the operator (not code): old, \
    once in the file, becomes new. The source and its page show it; it is written only when the operator accepts.";

/// The tool: its calls go to the app over `ui`, and its answer is the view's.
pub(crate) struct DocumentTool {
    ui: UnboundedSender<UiRequest>,
}

impl DocumentTool {
    /// The tool, sending its calls to the app over `ui`.
    pub(crate) fn new(ui: UnboundedSender<UiRequest>) -> Self {
        Self { ui }
    }
}

/// The call `args` asks for, paths taken from `cwd`; `Err` names the field that is wrong.
fn request(args: &Value, cwd: &std::path::Path) -> std::result::Result<DocRequest, String> {
    let text = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_owned);
    // A model that puts the sentence in `mark` and gives no `text` means that sentence: it is the text to find and mark.
    let mark_text = text("mark").filter(|_| text("text").is_none_or(|t| t.trim().is_empty()));
    let page = match args.get("page").and_then(Value::as_u64) {
        Some(0) => return Err("page counts from 1".into()),
        page => page.map(|page| usize::try_from(page - 1).unwrap_or(usize::MAX)),
    };
    let looked_for = text("text").or_else(|| mark_text.clone());
    let at = match looked_for.filter(|text| !text.trim().is_empty()) {
        Some(text) => Some(Target::Text(text)),
        None => page.map(Target::Page),
    };
    let zoom = match text("zoom").as_deref() {
        None => None,
        Some("in") => Some(Zoom::In),
        Some("out") => Some(Zoom::Out),
        Some("width") => Some(Zoom::Width),
        Some("fit") => Some(Zoom::Fit),
        Some(other) => return Err(format!("zoom is in, out, width or fit, not {other}")),
    };
    let read = match text("get").as_deref() {
        None => None,
        Some("screen") => Some(Read::Screen),
        Some("marks") => Some(Read::Marks),
        Some(other) => return Err(format!("get is screen or marks, not {other}")),
    };
    let colour = match text("colour") {
        None => None,
        Some(name) => Some(colour(&name).ok_or_else(|| format!("unknown colour {name}: a name or #rrggbb"))?),
    };
    // A note alone marks too; a string in `mark` beside a `text` is taken as its note.
    let mark_note = text("mark").filter(|_| mark_text.is_none());
    let note = text("note")
        .or(mark_note)
        .or_else(|| mark_text.as_ref().map(|_| String::new()));
    let marked = args.get("mark").and_then(Value::as_bool).unwrap_or(false);
    let mark = match note {
        Some(note) => Some(note),
        None => marked.then(String::new),
    };
    let unmark = text("unmark").map(|t| if t.trim() == "all" { String::new() } else { t });
    Ok(DocRequest {
        open: text("path")
            .filter(|p| !p.trim().is_empty())
            .map(|p| typed_path(&p, cwd)),
        from: page.filter(|_| matches!(at, Some(Target::Text(_)))),
        at,
        zoom,
        mark,
        colour,
        unmark,
        copy: args.get("copy").and_then(Value::as_bool).unwrap_or(false),
        read,
        propose: None,
    })
}

/// The colour `name` names: one of a few names or `#rrggbb`.
fn colour(name: &str) -> Option<[u8; 3]> {
    let name = name.trim().to_ascii_lowercase();
    let named = match name.as_str() {
        "yellow" => Some([255, 214, 0]),
        "blue" => Some([64, 156, 255]),
        "green" => Some([60, 200, 90]),
        "red" => Some([235, 70, 70]),
        "orange" => Some([255, 150, 40]),
        "purple" => Some([170, 100, 230]),
        "pink" => Some([255, 105, 180]),
        _ => None,
    };
    named.or_else(|| {
        let hex = name.strip_prefix('#')?;
        let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
        (hex.len() == 6).then_some(())?;
        Some([byte(0)?, byte(2)?, byte(4)?])
    })
}

impl Tool for DocumentTool {
    fn definition(&self) -> ToolDef {
        let string = json!({"type": "string"});
        ToolDef {
            name: TOOL_NAME.into(),
            description: DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": string, "page": {"type": "integer"}, "text": string,
                    "zoom": {"enum": ["fit", "width", "in", "out"]}, "mark": {"type": "boolean"}, "note": string,
                    "colour": string,
                    "unmark": string, "get": {"enum": ["screen", "marks"]}, "copy": {"type": "boolean"}
                }
            }),
            ..Default::default()
        }
    }

    /// The calls of one message act on one tab, in the message's order.
    fn queue(&self, _args: &Value) -> Option<&'static str> {
        Some(TOOL_NAME)
    }

    fn execute(&self, _id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let request = match request(&args, &ctx.cwd) {
                Ok(request) => request,
                Err(e) => return Ok(ToolOutcome::Done(ToolOutput::error(e))),
            };
            Ok(ToolOutcome::Done(answered(&self.ui, request, &ctx).await))
        })
    }
}

/// The answer of the app to `request`.
async fn answered(ui: &UnboundedSender<UiRequest>, request: DocRequest, ctx: &ToolContext) -> ToolOutput {
    // A call that ends here before its answer is dropped with its channel: the tab does nothing for it then.
    tokio::select! {
        biased;
        () = ctx.cancel.cancelled() => ToolOutput::text("stopped: nothing more is done"),
        answer = tokio::time::timeout(ANSWER_WITHIN, ask(ui, request)) => answer
            .unwrap_or_else(|_| ToolOutput::error("no answer within two minutes: nothing more is done")),
    }
}

/// The `propose_edit` tool: a proposal goes to the app over `ui`.
pub(crate) struct ProposeTool {
    ui: UnboundedSender<UiRequest>,
}

impl ProposeTool {
    /// The tool, sending its proposals to the app over `ui`.
    pub(crate) fn new(ui: UnboundedSender<UiRequest>) -> Self {
        Self { ui }
    }
}

impl Tool for ProposeTool {
    fn definition(&self) -> ToolDef {
        let string = json!({"type": "string"});
        ToolDef {
            name: PROPOSE_NAME.into(),
            description: PROPOSE_DESCRIPTION.into(),
            parameters: json!({
                "type": "object",
                "properties": {"path": string, "old": string, "new": string},
                "required": ["path", "old", "new"]
            }),
            ..Default::default()
        }
    }

    /// In the message's order with the `document` calls.
    fn queue(&self, _args: &Value) -> Option<&'static str> {
        Some(TOOL_NAME)
    }

    fn execute(&self, _id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let request = match change(&args, &ctx.cwd).await {
                // A Word file has no source: the view that draws it opens it and takes the proposal.
                Ok(change) => DocRequest {
                    open: is_word(&change.file).then(|| change.file.clone()),
                    propose: Some(change),
                    ..DocRequest::default()
                },
                Err(e) => return Ok(ToolOutcome::Done(ToolOutput::error(e))),
            };
            Ok(ToolOutcome::Done(answered(&self.ui, request, &ctx).await))
        })
    }
}

/// The largest source a change is proposed for.
const SOURCE_BYTES: u64 = 2 * 1024 * 1024;

/// The change `args` proposes (`old`, `new` and the source's `path`), checked against the file as it is now. A link is
/// followed: the source named on screen is the one that is written.
async fn change(args: &Value, cwd: &std::path::Path) -> std::result::Result<Change, String> {
    let text = |key: &str| args.get(key).and_then(Value::as_str);
    let (Some(old), Some(new), Some(path)) = (text("old").filter(|o| !o.is_empty()), text("new"), text("path")) else {
        return Err("a proposal needs path, old and new".into());
    };
    if old == new {
        return Err("old and new are the same".into());
    }
    let mut file = typed_path(path, cwd);
    if tokio::fs::symlink_metadata(&file)
        .await
        .is_ok_and(|meta| meta.is_symlink())
    {
        file = tokio::fs::canonicalize(&file)
            .await
            .map_err(|e| format!("{path}: {e}"))?;
    }
    if is_word(&file) {
        // The view reads the .docx and checks the text against it.
        let proposal = Proposal {
            old: old.to_owned(),
            new: new.to_owned(),
        };
        return Ok(Change {
            file,
            proposal,
            line: 0,
            whole: false,
        });
    }
    if !is_source(&file) {
        return Err(format!(
            "only a .tex, .md or .docx file takes a proposal, not {}",
            file.display()
        ));
    }
    let size = tokio::fs::metadata(&file).await.map_err(|e| format!("{path}: {e}"))?;
    if !size.is_file() || size.len() > SOURCE_BYTES {
        return Err(format!("{path} is not a source file under 2 MB"));
    }
    let source = tokio::fs::read_to_string(&file)
        .await
        .map_err(|e| format!("{path}: {e}"))?;
    let proposal = Proposal {
        old: old.to_owned(),
        new: new.to_owned(),
    };
    if applied(&source, &proposal).is_none() {
        return Err("old must be in the file exactly once, as it is written there: give more of it".into());
    }
    let first = old.lines().next().unwrap_or(old);
    let at = occurrences(&source, old).1.or_else(|| source.find(first)).unwrap_or(0);
    let line = u32::try_from(source[..at].matches('\n').count() + 1).unwrap_or(u32::MAX);
    Ok(Change {
        whole: source.contains("\\documentclass"),
        file,
        proposal,
        line,
    })
}

/// Hands `request` to the app and waits for the tab's answer. The file is looked for here, off the screen's thread: a share
/// that does not answer would hold the keys.
async fn ask(ui: &UnboundedSender<UiRequest>, request: DocRequest) -> ToolOutput {
    if let Some(path) = request.open.clone() {
        let there = tokio::fs::metadata(&path).await.is_ok_and(|meta| meta.is_file());
        if !there {
            return ToolOutput::error(format!("there is no file {}", path.display()));
        }
    }
    let (reply, answer) = oneshot::channel();
    if ui.send(UiRequest::Document(DocCall::new(request, reply))).is_err() {
        return ToolOutput::error("the side panel is not on screen");
    }
    match answer.await {
        Ok(text) => ToolOutput::text(text),
        Err(_) => ToolOutput::error("the Canvas tab did not answer"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[tokio::test]
    async fn a_word_file_takes_a_proposal_that_its_view_checks() {
        let args = json!({"path": "r.docx", "old": "a", "new": "b"});
        let got = change(&args, Path::new("/w")).await.expect("a change");
        assert!(got.file.ends_with("r.docx"));
        assert_eq!(got.proposal.old, "a");
    }

    #[test]
    fn one_call_opens_goes_zooms_and_marks() {
        let args = json!({"path": "t.pdf", "text": "the energy", "zoom": "fit", "mark": true, "note": "too long", "colour": "green"});
        let got = request(&args, Path::new("/w")).expect("valid");
        // Windows puts its drive in front of a rooted path.
        let open = std::path::absolute("/w/t.pdf").expect("absolute");
        assert_eq!(got.open, Some(open));
        assert_eq!(got.at, Some(Target::Text("the energy".into())));
        assert_eq!(got.zoom, Some(Zoom::Fit));
        assert_eq!(got.mark.as_deref(), Some("too long"));
        assert_eq!(got.colour, Some([60, 200, 90]));
        assert!(got.shows());
    }

    #[test]
    fn pages_count_from_one_and_wrong_values_say_which_field() {
        let page = request(&json!({"page": 3}), Path::new("/")).expect("valid");
        assert_eq!(page.at, Some(Target::Page(2)));
        assert!(
            !request(&json!({"get": "marks"}), Path::new("/"))
                .expect("valid")
                .shows()
        );
        assert!(
            request(&json!({"page": 0}), Path::new("/"))
                .unwrap_err()
                .contains("from 1")
        );
        assert!(
            request(&json!({"zoom": "huge"}), Path::new("/"))
                .unwrap_err()
                .contains("zoom")
        );
        assert!(
            request(&json!({"get": "all"}), Path::new("/"))
                .unwrap_err()
                .contains("get")
        );
        assert!(
            request(&json!({"colour": "#12"}), Path::new("/"))
                .unwrap_err()
                .contains("colour")
        );
    }

    #[test]
    fn a_note_alone_marks_and_a_string_mark_is_its_note() {
        let note = request(&json!({"note": "units?"}), Path::new("/")).expect("valid");
        assert_eq!(note.mark.as_deref(), Some("units?"));
        let string = request(&json!({"mark": "units?", "text": "the energy"}), Path::new("/")).expect("valid");
        assert_eq!(
            string.mark.as_deref(),
            Some("units?"),
            "beside a text, a string mark is the note"
        );
        let sentence = request(&json!({"mark": "the energy", "page": 2}), Path::new("/")).expect("valid");
        assert_eq!(
            sentence.at,
            Some(Target::Text("the energy".into())),
            "without one, it is the text"
        );
        assert_eq!(sentence.mark.as_deref(), Some(""));
        let off = request(&json!({"mark": false}), Path::new("/")).expect("valid");
        assert_eq!(off.mark, None);
    }

    /// Review of 30 Dec, L1: `page: 3, text: "energy"` went to page 1.
    #[test]
    fn a_page_beside_a_text_is_where_the_search_starts() {
        let both = request(&json!({"page": 3, "text": "energy"}), Path::new("/")).expect("valid");
        assert_eq!((both.at, both.from), (Some(Target::Text("energy".into())), Some(2)));
        let page = request(&json!({"page": 3}), Path::new("/")).expect("valid");
        assert_eq!((page.at, page.from), (Some(Target::Page(2)), None));
        assert!(request(&json!({"page": 0, "text": "energy"}), Path::new("/")).is_err());
    }

    /// A call the operator stops while the tab works on it leaves nobody waiting: the tab sees that and does nothing.
    #[tokio::test]
    async fn a_stopped_call_and_one_for_a_file_that_is_not_there_end_without_the_tab() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tool = DocumentTool::new(tx);
        // Calls of one message act in their order.
        assert_eq!(tool.queue(&json!({})), Some("document"));
        let text = |outcome: ToolOutcome| match outcome {
            ToolOutcome::Done(out) => out.content[0].as_text().unwrap_or_default().to_owned(),
            ToolOutcome::Pending(_) => String::new(),
        };
        let gone = tool.execute("1".into(), json!({"path": "/no/such.pdf"}), ToolContext::default());
        let missing = std::path::absolute("/no/such.pdf").expect("absolute");
        assert_eq!(
            text(gone.await.expect("ran")),
            format!("there is no file {}", missing.display())
        );
        assert!(rx.try_recv().is_err(), "the tab was not asked");

        let ctx = ToolContext::default();
        let cancel = ctx.cancel.clone();
        let (out, call) = tokio::join!(tool.execute("2".into(), json!({"page": 2}), ctx), async {
            let Some(UiRequest::Document(call)) = rx.recv().await else {
                panic!("the tab is asked");
            };
            assert!(!call.stopped());
            cancel.cancel();
            call
        });
        assert!(text(out.expect("ran")).starts_with("stopped"));
        assert!(call.stopped());

        let (out, ()) = tokio::join!(
            tool.execute("3".into(), json!({"page": 2}), ToolContext::default()),
            async {
                if let Some(UiRequest::Document(call)) = rx.recv().await {
                    call.answer("a.pdf p2/7 100%");
                }
            }
        );
        assert_eq!(text(out.expect("ran")), "a.pdf p2/7 100%");
    }

    #[test]
    fn a_blank_text_leaves_the_page_and_every_colour_named_is_known() {
        let page = request(&json!({"page": 2, "text": " "}), Path::new("/")).expect("valid");
        assert_eq!(page.at, Some(Target::Page(1)));
        let mut seen = Vec::new();
        for name in ["yellow", "blue", "green", "red", "orange", "purple", "Pink"] {
            let rgb = colour(name).unwrap_or_else(|| panic!("{name} is known"));
            assert!(!seen.contains(&rgb), "{name} is a colour of its own");
            seen.push(rgb);
        }
        assert_eq!(colour("mauve"), None);
    }

    /// A proposal is made against the file as it is: a text that is not there once, or another kind of file, is refused.
    #[tokio::test]
    async fn a_proposal_is_checked_against_the_file() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("a.tex"), "\\documentclass{article}\nx x\ny\n").expect("write");
        let ask = async |args: Value| change(&args, dir.path()).await;
        let good = ask(json!({"path": "a.tex", "old": "y", "new": "z"})).await;
        let good = good.expect("valid");
        assert_eq!((good.line, good.whole), (3, true));
        for args in [
            json!({"path": "a.tex", "old": "x", "new": "z"}),
            json!({"path": "a.tex", "old": "absent", "new": "z"}),
            json!({"path": "a.tex", "old": "y"}),
            json!({"path": "a.pdf", "old": "y", "new": "z"}),
        ] {
            assert!(ask(args.clone()).await.is_err(), "{args}");
        }
    }

    #[test]
    fn mark_true_and_unmark_all_mean_no_note_and_every_mark() {
        let got = request(
            &json!({"mark": true, "unmark": "all", "colour": "#0A0b0C"}),
            Path::new("/"),
        )
        .expect("valid");
        assert_eq!(got.mark.as_deref(), Some(""));
        assert_eq!(got.unmark.as_deref(), Some(""));
        assert_eq!(got.colour, Some([10, 11, 12]));
        let some = request(&json!({"unmark": "energy"}), Path::new("/")).expect("valid");
        assert_eq!(some.unmark.as_deref(), Some("energy"));
    }

    /// The description is sent with every request once the tool is loaded: the operator asked for under about 150 tokens.
    #[test]
    fn the_declaration_stays_small() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let def = DocumentTool::new(tx).definition();
        assert_eq!(def.name, "document");
        for field in [
            "path", "page", "text", "zoom", "mark", "note", "colour", "unmark", "get", "copy",
        ] {
            assert!(def.parameters["properties"][field].is_object(), "{field} is declared");
        }
        assert!(def.description.starts_with("Show a PDF"), "{}", def.description);
        let all = format!("{}{}{}", def.name, def.description, def.parameters);
        // About four characters a token in English text and JSON: 1000 characters are about 250 tokens.
        assert!(
            def.description.len() <= 800,
            "description: {} characters",
            def.description.len()
        );
        assert!(all.len() <= 1200, "declaration: {} characters", all.len());
    }

    /// A session that loaded `document` has sent this declaration: an update that changed a byte of it would make that
    /// session read its cached prompt again. These are the bytes that shipped with step 1.
    #[test]
    fn the_document_declaration_is_the_one_that_shipped() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let def = DocumentTool::new(tx).definition();
        assert_eq!(
            def.description,
            "Show a PDF in the Canvas tab; the operator keeps his keys. Fields are optional and run in order: \
    path opens a PDF; page (from 1) or text goes there (text: from that page or the one shown on; alone again: its next \
    place; ≈ in the answer: only most of its words, not marked); zoom: fit (the text fills the view), width, in, out; mark: \
    true highlights the text, with an optional note; unmark removes your marks holding that text, or \"all\"; get: screen \
    (page, selection) or marks (yours); copy: true writes a copy with the marks, only if the operator asks. The PDF itself \
    is never changed."
        );
        let string = json!({"type": "string"});
        let shipped = json!({
            "type": "object",
            "properties": {
                "path": string, "page": {"type": "integer"}, "text": string,
                "zoom": {"enum": ["fit", "width", "in", "out"]}, "mark": {"type": "boolean"}, "note": string,
                "colour": string,
                "unmark": string, "get": {"enum": ["screen", "marks"]}, "copy": {"type": "boolean"}
            }
        });
        assert_eq!(def.parameters.to_string(), shipped.to_string());
    }

    /// Review of 31 Dec: `notes.md -> ~/.bashrc` passed the extension check, and `y` wrote the target.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_is_judged_and_named_by_what_it_points_at() {
        let dir = tempfile::tempdir().expect("dir");
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("profile"), "a\n").expect("write");
        std::fs::write(at("real.md"), "a\n").expect("write");
        std::os::unix::fs::symlink(at("profile"), at("notes.md")).expect("link");
        std::os::unix::fs::symlink(at("real.md"), at("other.md")).expect("link");
        let ask = async |path: &str| change(&json!({"path": path, "old": "a", "new": "b"}), dir.path()).await;
        assert!(ask("notes.md").await.is_err());
        let followed = ask("other.md").await.expect("a source");
        assert_eq!(followed.file, at("real.md").canonicalize().expect("there"));
    }

    /// The app of the test: takes the one call, looks at it and answers.
    async fn takes(asked: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>, path: &str, opens: bool) {
        let Some(UiRequest::Document(call)) = asked.recv().await else {
            panic!("no call");
        };
        assert_eq!(call.request.open.is_some(), opens, "{path}");
        let change = call.request.propose.clone().expect("the change");
        assert!(change.file.ends_with(path));
        call.answer("proposed");
    }

    #[tokio::test]
    async fn a_proposal_is_a_tool_of_its_own_in_the_queue_of_the_document_calls() {
        let (ui, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let tool = ProposeTool::new(ui);
        let def = tool.definition();
        assert_eq!(def.name, PROPOSE_NAME);
        assert_eq!(def.description, PROPOSE_DESCRIPTION);
        assert_eq!(def.parameters["required"], json!(["path", "old", "new"]));
        assert_eq!(tool.queue(&json!({})), Some(TOOL_NAME));

        // The app gets the change; a Word file is also opened, for the view that draws it.
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("r.docx"), "x").expect("write");
        std::fs::write(dir.path().join("r.tex"), "a\n").expect("write");
        for (path, opens) in [("r.docx", true), ("r.tex", false)] {
            let ctx = ToolContext {
                cwd: dir.path().to_path_buf(),
                ..ToolContext::default()
            };
            let args = json!({"path": path, "old": "a", "new": "b"});
            let (done, ()) = tokio::join!(tool.execute("c".into(), args, ctx), takes(&mut asked, path, opens));
            done.expect("ran");
        }
    }

    /// A source of exactly 2 MB takes a proposal; one byte more does not.
    #[tokio::test]
    async fn a_source_takes_a_proposal_up_to_two_megabytes() {
        let dir = tempfile::tempdir().expect("dir");
        let args = json!({"path": "r.tex", "old": "a", "new": "b"});
        for (size, taken) in [(2 * 1024 * 1024, true), (2 * 1024 * 1024 + 1, false)] {
            std::fs::write(dir.path().join("r.tex"), format!("a{}", " ".repeat(size - 1))).expect("write");
            assert_eq!(change(&args, dir.path()).await.is_ok(), taken, "{size}");
        }
    }
}
