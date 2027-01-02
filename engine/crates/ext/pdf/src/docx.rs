//! A Word document's text, and a change written into it as a tracked change (documents written together). Only the
//! runs of `word/document.xml` that hold the changed words are rewritten; every other byte of it, and every other part of
//! the file, stays as it is. quick-xml finds where each element starts and ends; the bytes are spliced, not re-serialised.

#![expect(
    clippy::string_slice,
    reason = "every cut is at a tag boundary quick-xml reported or at a char boundary"
)]

use std::fmt::Write as _;
use std::io::{Cursor, Read as _, Write as _};
use std::ops::Range;

use quick_xml::events::Event;
use spidair_tui::panel::edit::Proposal;

/// Who a tracked change is by.
pub(crate) const AUTHOR: &str = "spidair agent";

const BODY: &str = "word/document.xml";
const MAIN: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
/// The largest `word/document.xml` that is read.
const BODY_BYTES: u64 = 16 * 1024 * 1024;
/// How deep elements may nest.
const DEEPEST: usize = 200;
/// Stands in a paragraph's text for what is not text (a drawing, a field's machinery, an equation).
const OBJECT: char = '\u{fffc}';

/// One element: where it starts, where its content lies, where it ends.
#[derive(Debug, Default)]
struct Node {
    name: String,
    start: usize,
    inner: usize,
    close: usize,
    end: usize,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    fn attribute<'a>(&self, xml: &'a str, name: &str) -> Option<&'a str> {
        let tag = &xml[self.start..self.inner];
        let at = tag.find(&format!(" {name}=\""))? + name.len() + 3;
        tag[at..].split('"').next()
    }
}

/// The element tree of `xml`.
fn tree(xml: &str) -> Result<Node, String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let mut open = vec![Node::default()];
    let mut before = 0;
    loop {
        let event = reader.read_event().map_err(|e| format!("its XML does not read: {e}"))?;
        let after = usize::try_from(reader.buffer_position()).map_err(|_| "too large")?;
        match event {
            Event::Start(tag) => {
                if open.len() > DEEPEST {
                    return Err("its XML nests too deep".into());
                }
                open.push(Node {
                    name: tag.name().as_ref().to_owned(),
                    start: before,
                    inner: after,
                    ..Node::default()
                });
            }
            Event::Empty(tag) => {
                let node = Node {
                    name: tag.name().as_ref().to_owned(),
                    start: before,
                    inner: after,
                    close: after,
                    end: after,
                    children: Vec::new(),
                };
                open.last_mut().ok_or("its XML does not read")?.children.push(node);
            }
            Event::End(_) => {
                let mut node = open.pop().ok_or("its XML does not read")?;
                node.close = before;
                node.end = after;
                open.last_mut().ok_or("its XML does not read")?.children.push(node);
            }
            Event::DocType(_) => return Err("its XML has a DOCTYPE".into()),
            // The text between the tags is read as written: a CDATA block would be rewritten as its own markup.
            Event::CData(_) => return Err("its XML has a CDATA block, which is not edited here".into()),
            Event::Eof => break,
            _ => {}
        }
        before = after;
    }
    match (open.pop(), open.is_empty()) {
        (Some(root), true) => Ok(root),
        _ => Err("its XML is cut short".into()),
    }
}

/// One thing in a run: a piece of text, or an element that counts as one character (none for a zero-width one).
#[derive(Debug)]
enum Piece {
    Text(String),
    Element { shows: Option<char>, raw: String },
}

impl Piece {
    fn len(&self) -> usize {
        match self {
            Self::Text(text) => text.chars().count(),
            Self::Element { shows, .. } => usize::from(shows.is_some()),
        }
    }
}

/// Why a run may not be rewritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lock {
    Field,
    Tracked,
    Object,
    /// A content control Word fills from its data part.
    Bound,
}

#[derive(Debug)]
struct Run {
    start: usize,
    end: usize,
    /// Its start tag and its properties, as they are.
    open: String,
    look: String,
    pieces: Vec<Piece>,
    lock: Option<Lock>,
}

impl Run {
    fn len(&self) -> usize {
        self.pieces.iter().map(Piece::len).sum()
    }
}

/// One paragraph: its text as it reads, and the runs that hold it. A character outside every run is an equation.
#[derive(Debug, Default)]
struct Paragraph {
    text: String,
    /// Each run with the character it starts at.
    runs: Vec<(usize, Run)>,
    /// From which character to which the changes of the walk's ids lie.
    marked: Option<(usize, usize)>,
}

/// Which side of the tracked changes a text is read as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    /// With insertions, without deletions: what Word shows as the result.
    Accepted,
    /// Without insertions, with deletions: the text before the changes.
    Rejected,
    /// With both: what a page with the changes marked shows.
    Both,
}

struct Walk<'a> {
    xml: &'a str,
    side: Side,
    /// How many fields are open; one may span paragraphs (a table of contents).
    fields: usize,
    /// How many data-bound content controls are open.
    bound: usize,
    /// The change ids whose place is noted in [`Paragraph::marked`].
    ids: Range<u64>,
    done: Vec<Paragraph>,
}

/// Whether `node` is a content control whose text Word takes from a data part.
fn data_bound(node: &Node) -> bool {
    let bound = |c: &Node| c.name == "w:dataBinding" || c.name == "w15:dataBinding";
    node.name == "w:sdt" && node.child("w:sdtPr").is_some_and(|pr| pr.children.iter().any(bound))
}

impl Walk<'_> {
    fn blocks(&mut self, node: &Node) {
        for child in &node.children {
            if child.name == "w:p" {
                let mut paragraph = Paragraph::default();
                self.inline(child, &mut paragraph, None);
                self.done.push(paragraph);
            } else {
                let bound = usize::from(data_bound(child));
                self.bound += bound;
                self.blocks(child);
                self.bound -= bound;
            }
        }
    }

    fn inline(&mut self, node: &Node, paragraph: &mut Paragraph, lock: Option<Lock>) {
        for child in &node.children {
            match child.name.as_str() {
                "w:r" => self.run(child, paragraph, lock),
                "w:hyperlink" | "w:smartTag" | "w:sdt" | "w:sdtContent" | "w:customXml" | "w:dir" | "w:bdo" => {
                    let bound = usize::from(data_bound(child));
                    self.bound += bound;
                    self.inline(child, paragraph, lock);
                    self.bound -= bound;
                }
                "w:fldSimple" => self.inline(child, paragraph, Some(Lock::Field)),
                "w:ins" | "w:moveTo" if self.side != Side::Rejected => self.change(child, paragraph, lock),
                "w:del" | "w:moveFrom" if self.side != Side::Accepted => self.change(child, paragraph, lock),
                "m:oMath" | "m:oMathPara" => paragraph.text.push(OBJECT),
                _ => {}
            }
        }
    }

    /// The runs of a tracked change.
    fn change(&mut self, node: &Node, paragraph: &mut Paragraph, lock: Option<Lock>) {
        let id = node.attribute(self.xml, "w:id").and_then(|id| id.parse().ok());
        let from = paragraph.text.chars().count();
        self.inline(node, paragraph, lock.or(Some(Lock::Tracked)));
        if id.is_some_and(|id| self.ids.contains(&id)) {
            let to = paragraph.text.chars().count();
            let first = paragraph.marked.map_or(from, |(first, _)| first);
            paragraph.marked = Some((first, to));
        }
    }

    fn field(&mut self, part: Option<&str>) {
        match part {
            Some("begin") => self.fields += 1,
            Some("end") => self.fields = self.fields.saturating_sub(1),
            _ => {}
        }
    }

    fn run(&mut self, node: &Node, paragraph: &mut Paragraph, lock: Option<Lock>) {
        let xml = self.xml;
        let mut run = Run {
            start: node.start,
            end: node.end,
            open: xml[node.start..node.inner].to_owned(),
            look: String::new(),
            pieces: Vec::new(),
            lock: lock
                .or((self.fields > 0).then_some(Lock::Field))
                .or((self.bound > 0).then_some(Lock::Bound)),
        };
        for child in &node.children {
            let raw = || xml[child.start..child.end].to_owned();
            let element = |shows| Piece::Element { shows, raw: raw() };
            let piece = match child.name.as_str() {
                "w:rPr" => {
                    run.look = raw();
                    continue;
                }
                "w:t" | "w:delText" => {
                    let inner = &xml[child.inner..child.close];
                    let text = quick_xml::escape::unescape(inner).unwrap_or_else(|_| inner.into());
                    Piece::Text(text.replace('\r', ""))
                }
                "w:tab" => element(Some('\t')),
                "w:cr" => element(Some('\n')),
                "w:br" if matches!(child.attribute(xml, "w:type"), None | Some("textWrapping")) => element(Some('\n')),
                "w:noBreakHyphen" => element(Some('\u{2011}')),
                "w:softHyphen" => element(Some('\u{ad}')),
                "w:lastRenderedPageBreak" => element(None),
                "w:fldChar" => {
                    self.field(child.attribute(xml, "w:fldCharType"));
                    run.lock = Some(Lock::Field);
                    continue;
                }
                "w:instrText" => {
                    run.lock = Some(Lock::Field);
                    continue;
                }
                _ => {
                    run.lock = run.lock.or(Some(Lock::Object));
                    element(Some(OBJECT))
                }
            };
            run.pieces.push(piece);
        }
        let at = paragraph.text.chars().count();
        for piece in &run.pieces {
            match piece {
                Piece::Text(text) => paragraph.text.push_str(text),
                Piece::Element { shows, .. } => paragraph.text.extend(shows),
            }
        }
        paragraph.runs.push((at, run));
    }
}

fn paragraphs(xml: &str, side: Side) -> Result<Vec<Paragraph>, String> {
    walked(xml, side, 0..0)
}

fn walked(xml: &str, side: Side, ids: Range<u64>) -> Result<Vec<Paragraph>, String> {
    let root = tree(xml)?;
    let document = root.child("w:document").ok_or("it is not a Word document")?;
    if document.attribute(xml, "xmlns:w") != Some(MAIN) {
        return Err("its XML is of a kind that is not edited here (strict Open XML?)".into());
    }
    let mut walk = Walk {
        xml,
        side,
        fields: 0,
        bound: 0,
        ids,
        done: Vec::new(),
    };
    walk.blocks(document);
    Ok(walk.done)
}

/// A character as it is compared: the model writes straight quotes and plain spaces where Word has others.
fn folded(c: char) -> char {
    match c {
        '\u{a0}' => ' ',
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201c}' | '\u{201d}' => '"',
        '\u{2011}' => '-',
        c => c,
    }
}

/// Where a proposal's change lies: in which paragraph, from which character of its text to which, and what goes there.
struct Span {
    paragraph: usize,
    from: usize,
    to: usize,
    insert: String,
}

/// The words that differ: how many characters of `old` are kept in front and behind.
fn kept(old: &[char], new: &[char]) -> (usize, usize) {
    let edge = |c: Option<&char>| c.is_none_or(|c| c.is_whitespace());
    let shortest = old.len().min(new.len());
    let mut front = (0..shortest).take_while(|&i| old[i] == new[i]).count();
    // A part is kept whole words only.
    while front > 0 && !(edge(Some(&old[front - 1])) || (edge(old.get(front)) && edge(new.get(front)))) {
        front -= 1;
    }
    let mut back = (0..shortest - front)
        .take_while(|&i| old[old.len() - 1 - i] == new[new.len() - 1 - i])
        .count();
    let ahead = |text: &[char], back: usize| (text.len() - back).checked_sub(1).and_then(|i| text.get(i).copied());
    while back > 0
        && !(old[old.len() - back].is_whitespace()
            || (edge(ahead(old, back).as_ref()) && edge(ahead(new, back).as_ref())))
    {
        back -= 1;
    }
    (front, back)
}

/// The one place of `proposal`'s old text, which the model quotes without the objects in a paragraph.
fn span(paragraphs: &[Paragraph], proposal: &Proposal) -> Result<Span, String> {
    let needle: String = proposal.old.chars().map(folded).collect();
    let mut found = Vec::new();
    for (paragraph, text) in paragraphs.iter().enumerate() {
        // Where each character of the text without objects stands in the whole one.
        let (at, plain): (Vec<usize>, String) = text
            .text
            .chars()
            .enumerate()
            .filter(|(_, c)| *c != OBJECT)
            .map(|(i, c)| (i, folded(c)))
            .unzip();
        for (byte, _) in plain.match_indices(&needle) {
            found.push((paragraph, plain[..byte].chars().count(), at.clone()));
        }
    }
    let [(paragraph, start, at)] = found.as_slice() else {
        return Err("old must be in one paragraph of the document, exactly once: give more of it".into());
    };
    let old: Vec<char> = proposal.old.chars().collect();
    let new: Vec<char> = proposal.new.chars().collect();
    let (front, back) = kept(&old, &new);
    let (first, past) = (start + front, start + old.len() - back);
    let (from, to) = if first < past {
        (at[first], at[past - 1] + 1)
    } else {
        // An addition stands right after the character before it.
        let point = first.checked_sub(1).map_or(0, |i| at[i] + 1);
        (point, point)
    };
    Ok(Span {
        paragraph: *paragraph,
        from,
        to,
        insert: new[front..new.len() - back].iter().collect(),
    })
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Text as a run holds it; `tag` is `w:t` or `w:delText`.
fn text_xml(text: &str, tag: &str) -> String {
    let parts: Vec<String> = text
        .split('\t')
        .map(|part| match part {
            "" => String::new(),
            part => format!("<{tag} xml:space=\"preserve\">{}</{tag}>", escaped(part)),
        })
        .collect();
    parts.join("<w:tab/>")
}

/// The content of `run` from character `from` to `to`, its text written with `tag`. A zero-width element goes with the
/// part that starts on it.
fn slice(run: &Run, from: usize, to: usize, tag: &str) -> String {
    let mut out = String::new();
    let mut at = 0;
    for piece in &run.pieces {
        let end = at + piece.len();
        match piece {
            Piece::Text(text) => {
                let (a, b) = (from.max(at), to.min(end));
                if a < b {
                    let part: String = text.chars().skip(a - at).take(b - a).collect();
                    out.push_str(&text_xml(&part, tag));
                }
            }
            Piece::Element { raw, .. } => {
                if at >= from && at < to {
                    out.push_str(raw);
                }
            }
        }
        at = end;
    }
    out
}

fn run_xml(run: &Run, content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    let open = match run.open.strip_suffix("/>") {
        Some(tag) => format!("{tag}>"),
        None => run.open.clone(),
    };
    format!("{open}{}{content}</w:r>", run.look)
}

fn editable(run: &Run) -> Result<(), String> {
    Err(match run.lock {
        None => return Ok(()),
        Some(Lock::Field) => "it touches a field or a table of contents, which is not edited here",
        Some(Lock::Tracked) => "it touches a change already tracked there: accept or reject that in Word first",
        Some(Lock::Object) => "it touches a drawing, a note or another object, which is not edited here",
        Some(Lock::Bound) => "it touches a content control filled from the file's data, which is not edited here",
    }
    .into())
}

/// The highest `w:id` in use.
fn highest_id(xml: &str) -> u64 {
    xml.split(" w:id=\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next()?.parse().ok())
        .max()
        .unwrap_or(0)
}

/// `xml` with `proposal` as a tracked change dated `date`.
fn tracked_xml(xml: &str, proposal: &Proposal, date: &str) -> Result<String, String> {
    if proposal.old.contains('\n') || proposal.new.contains('\n') {
        return Err("one paragraph at a time: old and new hold no line break".into());
    }
    // The characters a source proposal draws as a dot: a Word page cannot show them, so they are refused.
    let hidden = |c| {
        matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206f}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}'
        )
    };
    if proposal.new.chars().any(|c| (c.is_control() && c != '\t') || hidden(c)) {
        return Err("new holds a control or an invisible character".into());
    }
    let before = paragraphs(xml, Side::Accepted)?;
    let Span {
        paragraph,
        from,
        to,
        insert,
    } = span(&before, proposal)?;
    let paragraph = &before[paragraph];
    let holds = |at: usize, run: &Run| {
        let end = at + run.len();
        if from < to {
            at < to && end > from
        } else if from == 0 {
            at == 0 && end > 0
        } else {
            at < from && end >= from
        }
    };
    let touched: Vec<&(usize, Run)> = paragraph.runs.iter().filter(|(at, run)| holds(*at, run)).collect();
    let covered: usize = touched
        .iter()
        .map(|(at, run)| to.min(at + run.len()).saturating_sub(from.max(*at)))
        .sum();
    if touched.is_empty() || covered != to - from {
        return Err("it touches an equation or another object, which is not edited here".into());
    }
    for (_, run) in &touched {
        editable(run)?;
    }
    let mut id = highest_id(xml);
    // Word's ids are signed 32-bit numbers, and a change takes two per run at most.
    let room = 2 * touched.len() as u64;
    if id.saturating_add(room) > u64::from(i32::MAX.unsigned_abs()) {
        return Err("its change ids are used up: Word could not read another".into());
    }
    let mut mark = |tag: &str, content: String| {
        id += 1;
        format!("<w:{tag} w:id=\"{id}\" w:author=\"{AUTHOR}\" w:date=\"{date}\">{content}</w:{tag}>")
    };
    let mut pieces = Vec::new();
    for (i, (at, run)) in touched.iter().enumerate() {
        let len = run.len();
        // The run's own range of the change; an insertion alone splits the run at one point.
        let a = from.saturating_sub(*at).min(len);
        let b = to.saturating_sub(*at).min(len);
        // A zero-width element at the very end belongs to the last part.
        let past = len + 1;
        let mut out = run_xml(run, &slice(run, 0, a, "w:t"));
        if b > a {
            out.push_str(&mark("del", run_xml(run, &slice(run, a, b, "w:delText"))));
        }
        if i + 1 == touched.len() && !insert.is_empty() {
            // In the look of the first words it replaces.
            let look = &touched[0].1;
            out.push_str(&mark("ins", run_xml(look, &text_xml(&insert, "w:t"))));
        }
        out.push_str(&run_xml(run, &slice(run, b, past, "w:t")));
        pieces.push((run.start, run.end, out));
    }
    let mut next = xml.to_owned();
    for (start, end, out) in pieces.into_iter().rev() {
        next.replace_range(start..end, &out);
    }
    Ok(next)
}

/// Refuses a result that would lose text: read as accepted it is the old text with the one change, and every paragraph
/// read as before the changes is what it was.
fn verify(was: &str, next: &str, proposal: &Proposal) -> Result<(), String> {
    let texts = |xml: &str, side| -> Result<Vec<String>, String> {
        Ok(paragraphs(xml, side)?.into_iter().map(|p| p.text).collect())
    };
    let wrong = || "the change did not come out as asked: nothing is written".to_owned();
    if texts(was, Side::Rejected)? != texts(next, Side::Rejected)? {
        return Err(wrong());
    }
    let before = paragraphs(was, Side::Accepted)?;
    let place = span(&before, proposal)?;
    let mut expected: Vec<String> = before.into_iter().map(|p| p.text).collect();
    let text: Vec<char> = expected[place.paragraph].chars().collect();
    expected[place.paragraph] = text[..place.from]
        .iter()
        .copied()
        .chain(place.insert.chars())
        .chain(text[place.to..].iter().copied())
        .collect();
    (texts(next, Side::Accepted)? == expected)
        .then_some(())
        .ok_or_else(wrong)
}

/// The words of context on each side of a change that place it on a page.
const AROUND: usize = 4;

/// `text` from `from` to `to` with [`AROUND`] whole words before and after.
fn around(text: &[char], from: usize, to: usize) -> String {
    // The words stop at an object: the page shows it (a footnote's number, say) and this text does not have it.
    let lead = text[..from].iter().rposition(|&c| c == OBJECT).map_or(0, |at| at + 1);
    let tail = text[to..]
        .iter()
        .position(|&c| c == OBJECT)
        .map_or(text.len(), |at| to + at);
    let (text, from, to) = (&text[lead..tail], from - lead, to - lead);
    // A change that starts or ends inside a word (punctuation) takes the word: it is the first of those counted.
    let mut first = from;
    for _ in 0..AROUND {
        while first > 0 && text[first - 1].is_whitespace() {
            first -= 1;
        }
        while first > 0 && !text[first - 1].is_whitespace() {
            first -= 1;
        }
    }
    let mut last = to;
    for _ in 0..AROUND {
        while text.get(last).is_some_and(|c| c.is_whitespace()) {
            last += 1;
        }
        while text.get(last).is_some_and(|c| !c.is_whitespace()) {
            last += 1;
        }
    }
    text[first..last].iter().collect()
}

/// What a page of `file` shows at the changes whose ids are in `ids`: the words deleted and inserted with a few around
/// them. `None` when there is no such change.
pub(crate) fn shown_at(file: &[u8], ids: Range<u64>) -> Option<String> {
    let (_, xml) = open(file).ok()?;
    let found = walked(xml.trim_start_matches('\u{feff}'), Side::Both, ids).ok()?;
    found.into_iter().find_map(|paragraph| {
        let (from, to) = paragraph.marked?;
        let text: Vec<char> = paragraph.text.chars().collect();
        Some(around(&text, from, to))
    })
}

/// The highest change id of `file`.
pub(crate) fn last_id(file: &[u8]) -> Result<u64, String> {
    Ok(highest_id(&open(file)?.1))
}

/// Refuses what is not a Word document before `LibreOffice`, which goes by content, gets it: another format under the
/// name, or a package that carries macros.
pub(crate) fn check(file: &[u8]) -> Result<(), String> {
    let (zip, xml) = open(file)?;
    let foreign = |name: &str| {
        matches!(name, "mimetype" | "content.xml") || name.to_ascii_lowercase().ends_with("vbaproject.bin")
    };
    if zip.file_names().any(|name| name.is_ok_and(|name| foreign(&name))) {
        return Err("it is not a plain .docx: it holds macros or another format".into());
    }
    let root = tree(xml.trim_start_matches('\u{feff}'))?;
    root.child("w:document")
        .map(drop)
        .ok_or_else(|| "it is not a Word document".into())
}

type Archive<'a> = zip::ZipArchive<Cursor<&'a [u8]>>;

fn open(file: &[u8]) -> Result<(Archive<'_>, String), String> {
    let not = |e: zip::result::ZipError| format!("it is not a .docx file: {e}");
    let mut zip = zip::ZipArchive::new(Cursor::new(file)).map_err(not)?;
    let mut xml = String::new();
    let part = zip.by_name(BODY).map_err(not)?;
    part.take(BODY_BYTES + 1)
        .read_to_string(&mut xml)
        .map_err(|e| format!("its text does not read: {e}"))?;
    if xml.len() as u64 > BODY_BYTES {
        return Err("its text is too large".into());
    }
    Ok((zip, xml))
}

/// The paragraphs of the `.docx` `file` as they read now, the empty ones left out.
pub(crate) fn text(file: &[u8]) -> Result<Vec<String>, String> {
    let (_, xml) = open(file)?;
    let found = paragraphs(xml.trim_start_matches('\u{feff}'), Side::Accepted)?;
    Ok(found
        .into_iter()
        .map(|p| p.text.replace(OBJECT, ""))
        .filter(|text| !text.trim().is_empty())
        .collect())
}

/// The `.docx` `file` with `proposal` written in as a tracked change by [`AUTHOR`], dated `date`.
pub(crate) fn tracked(file: &[u8], proposal: &Proposal, date: &str) -> Result<Vec<u8>, String> {
    let (mut zip, xml) = open(file)?;
    if zip
        .file_names()
        .any(|name| name.is_ok_and(|name| name.starts_with("_xmlsignatures/")))
    {
        return Err("it is signed: a change would break the signature".into());
    }
    let plain = xml.trim_start_matches('\u{feff}');
    let mut next = tracked_xml(plain, proposal, date)?;
    verify(plain, &next, proposal)?;
    if plain.len() < xml.len() {
        let mut marked = String::from('\u{feff}');
        let _ = marked.write_str(&next);
        next = marked;
    }
    let written = |e: zip::result::ZipError| format!("not written: {e}");
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..zip.len() {
        let part = zip.by_index_raw(i).map_err(written)?;
        if part.name().map_err(written)? == BODY {
            let how = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            out.start_file(BODY, how).map_err(written)?;
            out.write_all(next.as_bytes())
                .map_err(|e| format!("not written: {e}"))?;
        } else {
            out.raw_copy_file(part).map_err(written)?;
        }
    }
    Ok(out.finish().map_err(written)?.into_inner())
}

#[cfg(test)]
#[path = "docx_tests.rs"]
pub(crate) mod tests;
