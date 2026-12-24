//! The marks of the open PDF: what is drawn on its pages, the selected one, undo and redo, and what of it is not in the PDF yet.
//!
//! A change is kept in the notes file at once (see [`crate::highlight`]) and goes into the PDF only when the operator saves it.
//! So a mark can be in both, and [`Marks::merge`] puts the two together when a file is opened.

use std::hash::{BuildHasher as _, Hasher as _, RandomState};
use std::sync::Arc;

use spidair_pdf::annot::{Annot, NAME_PREFIX};

/// How many steps back `u` goes.
const UNDO_STEPS: usize = 200;

/// The marks as they were at one moment. They are shared, so a step costs a pointer for each mark.
type List = Vec<Arc<Annot>>;

/// The marks of a document. See the [module docs](self).
#[derive(Debug, Default)]
pub struct Marks {
    list: List,
    /// The marks as they are in the PDF.
    saved: List,
    undo: Vec<List>,
    redo: Vec<List>,
    selected: Option<String>,
    rev: u64,
}

/// A name for a new mark that no other has.
#[must_use]
pub fn new_id() -> String {
    format!("{NAME_PREFIX}{:016x}", RandomState::new().build_hasher().finish())
}

impl Marks {
    /// The marks of a file that was opened: `noted` and `noted_saved` are the notes file's marks and what it last knew to be in
    /// the PDF, `in_pdf` what the PDF has now.
    ///
    /// A mark changed here and not saved keeps the change; one changed by another reader is taken from the PDF; one deleted on
    /// either side is gone. A PDF with none of the marks it had was made again (a new build of a paper): all of them are kept,
    /// to be saved again.
    #[must_use]
    pub fn merge(noted: Vec<Annot>, noted_saved: &[Annot], in_pdf: Vec<Annot>) -> Self {
        let find = |list: &[Annot], id: &str| list.iter().find(|a| a.id == id).cloned();
        let made_again = in_pdf.is_empty();
        let mut list = Vec::new();
        for mark in noted {
            let before = find(noted_saved, &mark.id);
            let changed = before.is_none_or(|before| !before.looks_like(&mark));
            match find(&in_pdf, &mark.id) {
                Some(theirs) if !changed => list.push(theirs),
                None if !changed && !made_again => {}
                _ => list.push(mark),
            }
        }
        for mark in &in_pdf {
            let known = list.iter().any(|a: &Annot| a.id == mark.id) || find(noted_saved, &mark.id).is_some();
            if !known {
                list.push(mark.clone());
            }
        }
        Self {
            list: list.into_iter().map(Arc::new).collect(),
            saved: in_pdf.into_iter().map(Arc::new).collect(),
            ..Self::default()
        }
    }

    /// Puts `read`, the marks of the same file read again, in the place of these. The undo steps and the selection stay
    /// when the marks did not change (a PDF that was only built again). The revision goes on, so what is drawn is cut again.
    pub fn reload(&mut self, mut read: Self) {
        if read.list == self.list {
            read.undo = std::mem::take(&mut self.undo);
            read.redo = std::mem::take(&mut self.redo);
            read.selected = self.selected.take();
        }
        read.rev = self.rev + 1;
        *self = read;
    }

    /// Every mark, in drawing order.
    #[must_use]
    pub fn all(&self) -> &[Arc<Annot>] {
        &self.list
    }

    /// The marks of `page` (from 0), in drawing order.
    pub fn on_page(&self, page: usize) -> impl DoubleEndedIterator<Item = &Arc<Annot>> {
        self.list.iter().filter(move |a| is_on(a, page))
    }

    /// The marks, to write them.
    #[must_use]
    pub fn to_vec(&self) -> Vec<Annot> {
        self.list.iter().map(|a| Annot::clone(a)).collect()
    }

    /// What of them is in the PDF, to write it to the notes.
    #[must_use]
    pub fn saved_to_vec(&self) -> Vec<Annot> {
        self.saved.iter().map(|a| Annot::clone(a)).collect()
    }

    /// Changes whenever the marks do.
    #[must_use]
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// How many marks are new, changed or deleted since the PDF was saved.
    #[must_use]
    pub fn unsaved(&self) -> usize {
        let in_pdf = |mark: &Annot| self.saved.iter().any(|s| s.id == mark.id && s.looks_like(mark));
        let deleted = self.saved.iter().filter(|m| self.get(&m.id).is_none()).count();
        self.list.iter().filter(|m| !in_pdf(m)).count() + deleted
    }

    /// The marks `written` are in the PDF now.
    pub fn set_saved(&mut self, written: Vec<Annot>) {
        self.saved = written.into_iter().map(Arc::new).collect();
    }

    fn get(&self, id: &str) -> Option<&Arc<Annot>> {
        self.list.iter().find(|a| a.id == id)
    }

    /// The selected mark.
    #[must_use]
    pub fn selected(&self) -> Option<&Arc<Annot>> {
        self.get(self.selected.as_deref()?)
    }

    /// Selects the mark `id`, or none.
    pub fn select(&mut self, id: Option<String>) {
        self.selected = id;
    }

    /// Selects the mark after the selected one (or before it) on the pages `pages`, and gives it. `None` when there is none.
    pub fn select_next(&mut self, pages: &[usize], forward: bool) -> Option<Arc<Annot>> {
        let there: Vec<&Arc<Annot>> = self
            .list
            .iter()
            .filter(|a| pages.iter().any(|p| is_on(a, *p)))
            .collect();
        let count = there.len();
        let at = there
            .iter()
            .position(|a| Some(a.id.as_str()) == self.selected.as_deref());
        let next = match (at, forward) {
            _ if count == 0 => return None,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
            (None, true) => 0,
            (None, false) => count - 1,
        };
        let mark = Arc::clone(there[next]);
        self.selected = Some(mark.id.clone());
        Some(mark)
    }

    /// The mark of `page` at `at` (page points), the topmost one, with `reach` points around it.
    #[must_use]
    pub fn hit(&self, page: usize, at: [f32; 2], reach: f32) -> Option<&Arc<Annot>> {
        self.on_page(page).rev().find(|a| a.hit(at, reach))
    }

    /// Adds a mark.
    pub fn add(&mut self, mark: Annot) {
        self.change(|list| list.push(Arc::new(mark)));
    }

    /// Puts `mark` in the place of the one with its name.
    pub fn replace(&mut self, mark: Annot) {
        let at = self.list.iter().position(|old| old.id == mark.id);
        if let Some(at) = at.filter(|at| *self.list[*at] != mark) {
            self.change(|list| list[at] = Arc::new(mark));
        }
    }

    /// Deletes the marks named in `ids`, as one step.
    pub fn delete(&mut self, ids: &[String]) {
        if self.list.iter().any(|a| ids.contains(&a.id)) {
            self.change(|list| list.retain(|a| !ids.contains(&a.id)));
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut List)) {
        self.undo.push(self.list.clone());
        if self.undo.len() > UNDO_STEPS {
            self.undo.remove(0);
        }
        self.redo.clear();
        change(&mut self.list);
        self.rev += 1;
    }

    /// Takes the last change back. `false` when there is none.
    pub fn undo(&mut self) -> bool {
        let Some(before) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.list, before));
        self.rev += 1;
        true
    }

    /// Makes the change that was taken back last again. `false` when there is none.
    pub fn redo(&mut self) -> bool {
        let Some(after) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.list, after));
        self.rev += 1;
        true
    }
}

fn is_on(mark: &Annot, page: usize) -> bool {
    usize::try_from(mark.page).ok() == Some(page)
}

#[cfg(test)]
mod tests {
    use spidair_pdf::annot::Shape;

    use super::*;

    fn mark(id: &str, x: f32) -> Annot {
        Annot {
            id: id.into(),
            page: 0,
            color: [0, 0, 0],
            width: 2.0,
            filled: false,
            shape: Shape::Rect {
                rect: [x, 0.0, x + 10.0, 10.0],
            },
        }
    }

    fn ids(marks: &Marks) -> Vec<&str> {
        marks.all().iter().map(|a| a.id.as_str()).collect()
    }

    #[test]
    fn undo_and_redo_go_through_adds_changes_and_deletes() {
        let mut marks = Marks::default();
        marks.add(mark("a", 0.0));
        marks.add(mark("b", 20.0));
        marks.replace(mark("a", 5.0));
        marks.delete(&["b".into()]);
        assert_eq!(ids(&marks), ["a"]);
        assert!(marks.undo());
        assert_eq!(ids(&marks), ["a", "b"]);
        assert!(marks.undo());
        assert_eq!(*marks.all()[0], mark("a", 0.0), "the move is taken back");
        assert!(marks.redo() && marks.redo());
        assert_eq!(ids(&marks), ["a"]);
        assert!(!marks.redo());
        assert!(marks.undo() && marks.undo() && marks.undo() && marks.undo());
        assert!(!marks.undo(), "nothing was drawn before");
        marks.redo();
        marks.add(mark("c", 0.0));
        assert!(!marks.redo(), "a new mark ends the redo");
    }

    #[test]
    fn a_step_that_changes_nothing_is_not_a_step() {
        let mut marks = Marks::default();
        marks.add(mark("a", 0.0));
        marks.replace(mark("a", 0.0));
        marks.delete(&["other".into()]);
        assert!(marks.undo());
        assert!(!marks.undo());
    }

    #[test]
    fn unsaved_counts_new_changed_and_deleted_marks_and_undo_takes_them_back() {
        let pdf = vec![mark("a", 0.0), mark("b", 20.0)];
        let mut marks = Marks::merge(Vec::new(), &[], pdf);
        assert_eq!(marks.unsaved(), 0);
        marks.add(mark("c", 40.0));
        marks.replace(mark("a", 5.0));
        marks.delete(&["b".into()]);
        assert_eq!(marks.unsaved(), 3);
        marks.undo();
        marks.undo();
        marks.undo();
        assert_eq!(marks.unsaved(), 0);
        marks.delete(&["b".into()]);
        marks.set_saved(marks.to_vec());
        assert_eq!(marks.unsaved(), 0);
    }

    #[test]
    fn opening_a_file_puts_its_marks_and_the_notes_together() {
        let before = [
            mark("moved-there", 0.0),
            mark("moved-here", 0.0),
            mark("deleted-there", 0.0),
            mark("deleted-here", 0.0),
        ];
        let here = vec![
            mark("moved-there", 0.0),
            mark("moved-here", 7.0),
            mark("deleted-there", 0.0),
            mark("new-here", 1.0),
        ];
        let there = vec![
            mark("moved-there", 9.0),
            mark("moved-here", 0.0),
            mark("deleted-here", 0.0),
            mark("new-there", 2.0),
        ];
        let marks = Marks::merge(here, &before, there);
        assert_eq!(ids(&marks), ["moved-there", "moved-here", "new-here", "new-there"]);
        assert_eq!(*marks.all()[0], mark("moved-there", 9.0), "the other reader's move");
        assert_eq!(*marks.all()[1], mark("moved-here", 7.0), "the move made here");
        assert_eq!(marks.unsaved(), 3, "moved here, new here, deleted here");
    }

    #[test]
    fn a_pdf_that_was_built_again_keeps_the_marks_it_had() {
        let had = vec![mark("a", 0.0), mark("b", 0.0)];
        let marks = Marks::merge(had.clone(), &had, Vec::new());
        assert_eq!(ids(&marks), ["a", "b"]);
        assert_eq!(marks.unsaved(), 2);
    }

    #[test]
    fn tab_goes_through_the_marks_of_the_pages_shown() {
        let far = Annot {
            page: 5,
            ..mark("far", 0.0)
        };
        let mut marks = Marks::merge(Vec::new(), &[], vec![mark("a", 0.0), far, mark("b", 0.0)]);
        let step = |marks: &mut Marks, forward| marks.select_next(&[0, 1], forward).map(|m| m.id.clone());
        assert_eq!(step(&mut marks, true).as_deref(), Some("a"));
        assert_eq!(step(&mut marks, true).as_deref(), Some("b"));
        assert_eq!(step(&mut marks, true).as_deref(), Some("a"));
        assert_eq!(step(&mut marks, false).as_deref(), Some("b"));
        assert_eq!(marks.select_next(&[3], true), None);
    }

    #[test]
    fn a_reload_keeps_the_steps_only_of_marks_that_did_not_change_and_counts_on() {
        let mut marks = Marks::default();
        marks.add(mark("a", 0.0));
        marks.select(Some("a".into()));
        let rev = marks.rev();
        let same = marks.to_vec();
        marks.reload(Marks::merge(same, &[], Vec::new()));
        assert!(marks.rev() > rev, "what is drawn is cut again");
        assert!(marks.selected().is_some());
        assert!(marks.undo(), "the step is there");
        assert!(marks.redo());

        let rev = marks.rev();
        marks.reload(Marks::merge(vec![mark("a", 5.0)], &[], Vec::new()));
        assert!(marks.rev() > rev);
        assert!(marks.selected().is_none());
        assert!(!marks.undo(), "an old step would take the other program's change back");
    }

    #[test]
    fn new_names_differ_and_are_this_programs() {
        assert_ne!(new_id(), new_id());
        assert!(new_id().starts_with(NAME_PREFIX));
    }
}
