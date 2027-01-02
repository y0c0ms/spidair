//! Against a `.docx` that `LibreOffice` wrote (`tests/fixtures/report.docx`): headings, a bold phrase in its own run,
//! curly quotes, a hyperlink, a page number field, a table and a footnote.

use super::*;

pub(crate) const REPORT: &[u8] = include_bytes!("../tests/fixtures/report.docx");
const DATE: &str = "2026-12-31T19:00:00Z";

fn proposal(old: &str, new: &str) -> Proposal {
    Proposal {
        old: old.into(),
        new: new.into(),
    }
}

fn body(file: &[u8]) -> String {
    open(file).expect("a docx").1
}

/// Every part of the file but the body, as it is stored.
fn other_parts(file: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(Cursor::new(file)).expect("a zip");
    let mut parts = Vec::new();
    for i in 0..zip.len() {
        let mut part = zip.by_index_raw(i).expect("a part");
        let mut bytes = Vec::new();
        part.read_to_end(&mut bytes).expect("read");
        let name = part.name().expect("a name").into_owned();
        if name != BODY {
            parts.push((name, bytes));
        }
    }
    parts
}

#[test]
fn only_the_changed_words_are_tracked_in_their_own_look_and_nothing_else_is_touched() {
    let change = proposal(
        "request falls with batching on",
        "request falls by 38 % with batching on",
    );
    let next = tracked(REPORT, &change, DATE).expect("tracked");
    assert_eq!(other_parts(&next), other_parts(REPORT));
    let (was, is) = (body(REPORT), body(&next));
    let added = "<w:ins w:id=\"";
    assert!(is.contains(added) && is.contains("w:author=\"spidair agent\""), "{is}");
    assert!(!is.contains("<w:del "), "an addition deletes nothing: {is}");
    assert!(
        is.contains("<w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">by 38 % </w:t>"),
        "{is}"
    );
    // All that stands before and after the one run that was split is byte for byte as it was.
    let run = was.find("<w:t>falls with batching</w:t>").expect("the run");
    let start = was[..run].rfind("<w:r>").expect("its start");
    let end = run + was[run..].find("</w:r>").expect("its end") + "</w:r>".len();
    assert!(is.starts_with(&was[..start]) && is.ends_with(&was[end..]));
}

#[test]
fn a_replacement_keeps_the_old_text_as_deleted_across_runs_of_two_looks() {
    let change = proposal(
        "request falls with batching on the card",
        "request drops when batched on the card",
    );
    let next = tracked(REPORT, &change, DATE).expect("tracked");
    let now = text(&next).expect("reads").join("\n");
    assert!(now.contains("request drops when batched on the card"), "{now}");
    let rejected: Vec<String> = paragraphs(&body(&next), Side::Rejected)
        .expect("reads")
        .into_iter()
        .map(|p| p.text)
        .collect();
    let before: Vec<String> = paragraphs(&body(REPORT), Side::Accepted)
        .expect("reads")
        .into_iter()
        .map(|p| p.text)
        .collect();
    assert_eq!(rejected, before, "rejecting it in Word gives the old text back");
}

#[test]
fn straight_quotes_find_curly_ones_and_text_in_a_link_and_a_cell_is_edited() {
    for (old, new) in [
        ("is the \"floor\" of", "is the \"base\" of"),
        ("see the method used", "see the procedure used"),
        ("Joules per request", "Energy per request (J)"),
    ] {
        let next = tracked(REPORT, &proposal(old, new), DATE).expect(old);
        assert!(body(&next).contains("<w:del "), "{old}");
    }
}

#[test]
fn what_cannot_be_kept_safe_is_refused() {
    for (old, new, why) in [
        ("This is page 1 of", "This is page 2 of", "field"),
        ("footed claim closes", "footed statement ends", "object"),
        ("the", "a", "exactly once"),
        ("not in it", "x", "exactly once"),
        ("card we", "card\nwe", "one paragraph"),
        ("card we", "card\u{200b} we", "invisible"),
    ] {
        let refused = tracked(REPORT, &proposal(old, new), DATE).expect_err(old);
        assert!(refused.contains(why), "{old}: {refused}");
    }
    let next = tracked(REPORT, &proposal("sixteen", "thirty-two"), DATE).expect("tracked");
    let again = tracked(&next, &proposal("thirty-two", "eight"), DATE).expect_err("inside a tracked change");
    assert!(again.contains("already tracked"), "{again}");
    assert!(tracked(b"not a zip", &proposal("a", "b"), DATE).is_err());
}

#[test]
fn a_change_beside_a_footnote_leaves_it() {
    let next = tracked(REPORT, &proposal("closes the section", "ends the section"), DATE).expect("tracked");
    assert_eq!(body(&next).matches("<w:footnoteReference").count(), 1);
}

/// `REPORT` with `xml` for its body part.
pub(crate) fn with_part(name: &str, change: impl Fn(String) -> String) -> Vec<u8> {
    let mut zip = zip::ZipArchive::new(Cursor::new(REPORT)).expect("a zip");
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..zip.len() {
        let mut part = zip.by_index(i).expect("a part");
        let found = part.name().expect("a name").into_owned();
        let mut bytes = Vec::new();
        part.read_to_end(&mut bytes).expect("read");
        if found == name {
            bytes = change(String::from_utf8(bytes).expect("utf-8")).into_bytes();
        }
        out.start_file(found, zip::write::SimpleFileOptions::default())
            .expect("started");
        out.write_all(&bytes).expect("written");
    }
    out.finish().expect("done").into_inner()
}

#[test]
fn a_cdata_block_is_refused_not_rewritten_as_its_markup() {
    let file = with_part(BODY, |xml| {
        xml.replacen(
            "<w:t>falls with batching</w:t>",
            "<w:t><![CDATA[falls with batching]]></w:t>",
            1,
        )
    });
    assert_ne!(body(&file), body(REPORT));
    let refused = tracked(&file, &proposal("batching", "queueing"), DATE).expect_err("refused");
    assert!(refused.contains("CDATA"), "{refused}");
}

#[test]
fn a_change_id_word_could_not_read_is_not_written() {
    let file = with_part(BODY, |xml| {
        xml.replacen(
            "<w:body>",
            "<w:body><w:bookmarkStart w:id=\"2147483647\" w:name=\"x\"/>",
            1,
        )
    });
    let refused = tracked(&file, &proposal("batching", "queueing"), DATE).expect_err("refused");
    assert!(refused.contains("change ids"), "{refused}");
}

#[test]
fn a_content_control_filled_from_data_is_not_edited() {
    let bound = "<w:p><w:sdt><w:sdtPr><w:dataBinding w:xpath=\"/a\"/></w:sdtPr><w:sdtContent><w:r><w:t>bound words</w:t></w:r></w:sdtContent></w:sdt></w:p>";
    let file = with_part(BODY, |xml| xml.replacen("<w:body>", &format!("<w:body>{bound}"), 1));
    let refused = tracked(&file, &proposal("bound words", "other words"), DATE).expect_err("refused");
    assert!(refused.contains("content control"), "{refused}");
}

#[test]
fn a_change_is_placed_on_the_page_by_its_deleted_and_new_words() {
    for (old, new, shown) in [
        ("sixteen", "thirty-two", "sixteenthirty-two"),
        ("closes the ", "", "closes the"),
    ] {
        let last = last_id(REPORT).expect("ids");
        let next = tracked(REPORT, &proposal(old, new), DATE).expect("tracked");
        let place = shown_at(&next, last + 1..last_id(&next).expect("ids") + 1).expect("placed");
        assert!(place.contains(shown), "{place}");
    }
}

/// A body part holding `blocks` before what `REPORT` has.
fn with_blocks(blocks: &str) -> Vec<u8> {
    with_part(BODY, |xml| xml.replacen("<w:body>", &format!("<w:body>{blocks}"), 1))
}

#[test]
fn a_body_is_read_up_to_its_size_and_depth_limits() {
    let padded = |bytes: usize| with_blocks(&format!("<!--{}-->", " ".repeat(bytes)));
    assert!(open(&padded(2 * 1024 * 1024)).is_ok());
    assert!(open(&padded(16 * 1024 * 1024)).is_err());
    let nested = |n: usize| tree(&format!("{}{}", "<a>".repeat(n), "</a>".repeat(n)));
    assert!(nested(DEEPEST).is_ok());
    assert!(nested(DEEPEST + 1).is_err());
}

/// What a run shows besides text stands in its paragraph as the character it is, or as an object.
#[test]
fn a_paragraph_reads_as_word_shows_it() {
    let run = |inner: &str| format!("<w:r>{inner}</w:r>");
    let text = |t: &str| run(&format!("<w:t>{t}</w:t>"));
    let content = [
        text("a"),
        run("<w:tab/><w:cr/><w:br/><w:br w:type=\"textWrapping\"/><w:noBreakHyphen/><w:softHyphen/>"),
        run("<w:lastRenderedPageBreak/>"),
        text("b"),
        run("<w:br w:type=\"page\"/>"),
        run("<w:fldChar w:fldCharType=\"begin\"/>"),
        run("<w:instrText>PAGE</w:instrText>"),
        run("<w:fldChar w:fldCharType=\"end\"/>"),
        "<m:oMath/><m:oMathPara/>".to_owned(),
        format!("<w:fldSimple>{}</w:fldSimple>", text("c")),
        format!("<w:ins w:id=\"1\">{}</w:ins>", text("new")),
        format!("<w:del w:id=\"2\">{}</w:del>", run("<w:delText>old</w:delText>")),
    ]
    .concat();
    let xml = format!("<w:document xmlns:w=\"{MAIN}\"><w:body><w:p>{content}</w:p></w:body></w:document>");
    let read = |side| paragraphs(&xml, side).expect("read").remove(0);
    let o = OBJECT;
    let front = format!("a\t\n\n\n\u{2011}\u{ad}b{o}{o}{o}c");
    let accepted = read(Side::Accepted);
    assert_eq!(accepted.text, format!("{front}new"));
    assert_eq!(read(Side::Rejected).text, format!("{front}old"));
    // The instruction of a field and the text of a simple one are not edited.
    let field = |p: &Paragraph| p.runs.iter().filter(|(_, run)| run.lock == Some(Lock::Field)).count();
    assert_eq!(field(&accepted), 4);
}

#[test]
fn only_a_content_control_filled_from_data_is_locked_and_only_what_it_holds() {
    let sdt = |pr: &str, words: &str| {
        format!(
            "<w:sdt><w:sdtPr>{pr}</w:sdtPr><w:sdtContent><w:p><w:r><w:t>{words}</w:t></w:r></w:p></w:sdtContent></w:sdt>"
        )
    };
    let file = with_blocks(&format!(
        "{}{}<w:p><w:r><w:t>free words</w:t></w:r></w:p>",
        sdt("<w15:dataBinding w:xpath=\"/a\"/>", "bound words"),
        sdt("<w:alias w:val=\"x\"/>", "plain control"),
    ));
    let refused = tracked(&file, &proposal("bound words", "other words"), DATE).expect_err("bound");
    assert!(refused.contains("content control"), "{refused}");
    for free in ["plain control", "free words"] {
        tracked(&file, &proposal(free, "other"), DATE).expect(free);
    }
}

#[test]
fn only_whole_words_are_kept_around_a_change() {
    let of = |old: &str, new: &str| {
        let chars = |s: &str| s.chars().collect::<Vec<_>>();
        kept(&chars(old), &chars(new))
    };
    assert_eq!(of("a cat sat", "a bat sat"), (2, 4));
    assert_eq!(of("the big cat", "the cat"), (4, 3));
    assert_eq!(of("a xcat", "a ycat"), (2, 0));
    assert_eq!(of("one", "one two"), (3, 0));
    assert_eq!(of("two", "one two"), (0, 3));
}

/// A document whose body is `body`.
fn document(body: &str) -> Vec<u8> {
    let xml = format!("<w:document xmlns:w=\"{MAIN}\"><w:body>{body}</w:body></w:document>");
    with_part(BODY, move |_| xml.clone())
}

fn run(inner: &str) -> String {
    format!("<w:r>{inner}</w:r>")
}

fn words(text: &str) -> String {
    run(&format!("<w:t xml:space=\"preserve\">{text}</w:t>"))
}

/// A run that may not be rewritten.
fn field(text: &str) -> String {
    format!("<w:fldSimple>{}</w:fldSimple>", words(text))
}

/// The one paragraph holding `content` with `old` changed to `new`: its XML, and what it then reads as.
fn changed(content: &str, old: &str, new: &str) -> (String, String) {
    let file = document(&format!("<w:p>{content}</w:p>"));
    let next = tracked(&file, &proposal(old, new), DATE).unwrap_or_else(|e| panic!("{old} -> {new}: {e}"));
    (body(&next), text(&next).expect("read").concat())
}

#[test]
fn a_change_lands_where_it_was_asked_for() {
    for (content, old, new, reads) in [
        (words("one two"), "one two", "one big two", "one big two"),
        (words("one two"), "one", "the one", "the one two"),
        (words("one two"), "two", "two more", "one two more"),
        (words("one two three"), "two ", "", "one three"),
        // Text after a tab in its own run.
        (run("<w:t>ab</w:t><w:tab/><w:t>cd ef</w:t>"), "cd", "xy", "ab\txy ef"),
        // A tab inside, before and after what is changed.
        (run("<w:t>ab </w:t><w:tab/><w:t> cd</w:t>"), "ab", "xy", "xy \t cd"),
        (run("<w:t>ab </w:t><w:tab/><w:t> cd</w:t>"), "cd", "xy", "ab \t xy"),
        (run("<w:t>ab </w:t><w:tab/><w:t> cd</w:t>"), "ab \t cd", "xy", "xy"),
        (words("ab cd"), "ab cd", "ab\tcd", "ab\tcd"),
        // Right between two runs that may not be rewritten.
        (
            [field("A "), words("word"), field(" B")].concat(),
            "word",
            "term",
            "A term B",
        ),
        (
            [field("A "), words("word"), field(" B")].concat(),
            "word",
            "word more",
            "A word more B",
        ),
    ] {
        assert_eq!(changed(&content, old, new).1, reads, "{old} -> {new}");
    }
}

#[test]
fn an_insertion_takes_the_look_of_the_words_before_it_and_a_deletion_inserts_nothing() {
    let bold = run("<w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">bold </w:t>");
    let (xml, reads) = changed(&[bold, words("plain")].concat(), "bold ", "bold new ");
    assert_eq!(reads, "bold new plain");
    assert!(
        xml.contains("<w:rPr><w:b/></w:rPr><w:t xml:space=\"preserve\">new </w:t>"),
        "{xml}"
    );

    // A run with no text of its own at the start lends nothing.
    let empty = run("<w:rPr><w:i/></w:rPr><w:lastRenderedPageBreak/>");
    let (xml, reads) = changed(&[empty, words("one")].concat(), "one", "the one");
    assert_eq!(reads, "the one");
    assert!(
        !xml.split("<w:ins ")
            .nth(1)
            .expect("inserted")
            .split("</w:ins>")
            .next()
            .expect("ins")
            .contains("<w:i/>")
    );

    let (xml, _) = changed(&words("one two three"), "two ", "");
    assert!(xml.contains("<w:del ") && !xml.contains("<w:ins "), "{xml}");

    let (xml, _) = changed(&run("<w:t>last word</w:t><w:lastRenderedPageBreak/>"), "word", "term");
    assert_eq!(xml.matches("<w:lastRenderedPageBreak/>").count(), 1, "{xml}");
}

#[test]
fn what_a_change_may_not_reach_is_refused() {
    let refused = |content: String, old: &str, new: &str| {
        let file = document(&format!("<w:p>{content}</w:p>"));
        tracked(&file, &proposal(old, new), DATE).expect_err(old)
    };
    let said = refused([words("a "), "<m:oMath/>".into(), words(" b")].concat(), "a  b", "x");
    assert!(said.contains("equation"), "{said}");
    assert!(refused(words("ab"), "ab", "a\u{1}b").contains("control"));
    // A change takes two ids of each run it touches.
    let limit = u64::from(i32::MAX.unsigned_abs());
    let three = [words("ab"), words("cd"), words("ef")].concat();
    for (highest, fits) in [(limit - 6, true), (limit - 5, false)] {
        let content = format!("<w:bookmarkStart w:id=\"{highest}\"/>{three}");
        let file = document(&format!("<w:p>{content}</w:p>"));
        let done = tracked(&file, &proposal("abcdef", "x"), DATE);
        assert_eq!(done.is_ok(), fits, "{highest}: {:?}", done.err());
    }
    assert!(tree("<!DOCTYPE a><a/>").is_err());
}

#[test]
fn only_what_a_bound_control_holds_is_locked_in_its_paragraph() {
    let bound = format!(
        "<w:sdt><w:sdtPr><w:dataBinding/></w:sdtPr><w:sdtContent>{}</w:sdtContent></w:sdt>",
        words("bound ")
    );
    assert_eq!(
        changed(&[bound, words("free")].concat(), "free", "loose").1,
        "bound loose"
    );
}

#[test]
fn a_result_that_is_not_the_one_change_is_not_written() {
    let xml = |text: &str| body(&document(&format!("<w:p>{}</w:p>", words(text))));
    let proposal = proposal("one", "two");
    assert!(verify(&xml("one"), &xml("one"), &proposal).is_err());
}

#[test]
fn a_mark_of_byte_order_stays_and_only_a_plain_document_passes() {
    let file = with_part(BODY, |xml| format!("\u{feff}{xml}"));
    let next = tracked(&file, &proposal("batching", "queueing"), DATE).expect("tracked");
    assert!(body(&next).starts_with('\u{feff}'));
    assert_eq!(check(REPORT), Ok(()));
    assert!(check(b"junk").is_err());
    for foreign in ["mimetype", "content.xml", "word/vbaProject.bin"] {
        let mut zip = zip::ZipWriter::new_append(Cursor::new(REPORT.to_vec())).expect("a zip");
        zip.start_file(foreign, zip::write::SimpleFileOptions::default())
            .expect("started");
        let file = zip.finish().expect("done").into_inner();
        assert!(check(&file).is_err(), "{foreign}");
    }
    let sized = |bytes: usize| {
        with_part(BODY, move |xml| {
            let filler = " ".repeat(bytes - xml.len() - "<!---->".len());
            format!("{xml}<!--{filler}-->")
        })
    };
    let limit = usize::try_from(BODY_BYTES).expect("fits");
    assert!(open(&sized(limit)).is_ok());
    assert!(open(&sized(limit + 1)).is_err());
}

/// A page is searched for the change with four whole words on each side, up to what the page shows that the text lacks.
#[test]
fn the_words_around_a_change_are_four_each_side_and_stop_at_an_object() {
    let of = |text: &str, change: &str| {
        let chars: Vec<char> = text.chars().collect();
        let from = text[..text.find(change).expect("there")].chars().count();
        around(&chars, from, from + change.chars().count())
    };
    assert_eq!(of("a b c d  e  f g XX h  i j k  l m", "XX"), "d  e  f g XX h  i j k");
    assert_eq!(of("a\u{fffc}b c XX d e\u{fffc}f", "XX"), "b c XX d e");
    assert_eq!(of("a\u{fffc}b\u{fffc}c XX d\u{fffc}e\u{fffc}f", "XX"), "c XX d");
    assert_eq!(of("XX a b", "XX"), "XX a b");
    assert_eq!(of("a b XX", "XX"), "a b XX");
    assert_eq!(of("1 2 3 4 5 one,two 6 7 8 9 10", ","), "3 4 5 one,two 6 7 8");
}

#[test]
fn a_word_cut_by_a_change_is_not_kept_in_part() {
    let of = |old: &str, new: &str| {
        let chars = |s: &str| s.chars().collect::<Vec<_>>();
        kept(&chars(old), &chars(new))
    };
    assert_eq!(of("cats", "cars"), (0, 0));
    assert_eq!(of("one", "ones"), (0, 0));
    assert_eq!(of("one", "xone"), (0, 0));
}
