//! The commit graph of one repository, drawn on its own: the `git-graph-trial` example uses it to show the image column
//! next to the commit text rows in the operator's terminal, without the rest of the agent. The rows and the lanes are the
//! Git tab's ([`graph`]); the picture goes through the Diagrams tab's image path ([`ImageView`]: kitty, sixel or half
//! blocks). A terminal that shows no image gets the text lanes instead.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::branches;
use super::graph::{self, Filter, Node, Query};
use super::graph_image;
use crate::panel::cell::cell_px;
use crate::panel::image::{Caps, Format, ImageMode, ImageView, Plan};

/// The most lanes the picture (or the text lanes) draws; a wider history is cut at this many.
const MAX_LANES: usize = 8;
/// The header row of the trial.
const HEADER: &str = "git graph · j/k scroll · q quits";

/// A repository's graph, laid out once, and the view that draws it.
pub struct GraphTrial {
    nodes: Vec<Node>,
    /// The lanes every picture and text row keeps, from the whole loaded graph (so scrolling does not move them).
    lanes: usize,
    /// The terminal cell in pixels: the picture is fitted to it.
    cell: (u16, u16),
    view: ImageView,
    /// What the picture on screen was drawn for (see [`GraphTrial::draw`]).
    shown: Option<u64>,
}

impl GraphTrial {
    /// Reads the first `commits` commits of the repository at `repo`, all branches, newest first.
    ///
    /// # Errors
    ///
    /// When git fails to list them.
    pub fn open(repo: &Path, commits: usize, caps: Caps) -> Result<Self, String> {
        let remotes: Vec<String> = branches::read(repo)
            .unwrap_or_default()
            .remotes
            .iter()
            .map(|remote| remote.name.clone())
            .collect();
        let query = Query {
            filter: Filter::All,
            count: commits,
            skip: 0,
            lit: None,
        };
        let nodes = graph::layout(&graph::read(repo, &query, &remotes)?);
        let lanes = graph_image::lane_count(&nodes).min(MAX_LANES);
        Ok(Self {
            nodes,
            lanes,
            cell: cell_px(),
            view: ImageView::with_caps(ImageMode::Auto, caps),
            shown: None,
        })
    }

    /// How many commits the trial loaded.
    #[must_use]
    pub fn commits(&self) -> usize {
        self.nodes.len()
    }

    /// The first row a scroll position shows is `scroll`; the last one is `commits() - 1`.
    #[must_use]
    pub fn max_scroll(&self) -> usize {
        self.nodes.len().saturating_sub(1)
    }

    /// Draws the header on the area's first row and the commits from `scroll` below it: the graph in the lanes at the left
    /// (as the image when the terminal shows images, else as text lanes), the short hash and the subject after them.
    /// The picture is drawn for the rows that are shown; it is re-encoded only when those rows change.
    pub fn draw(&mut self, area: Rect, scroll: usize, buf: &mut Buffer) {
        if area.height < 2 || area.width == 0 {
            return;
        }
        buf.set_stringn(area.x, area.y, HEADER, usize::from(area.width), Style::default());
        let rows = usize::from(area.height - 1);
        let start = scroll.min(self.nodes.len());
        let end = (start + rows).min(self.nodes.len());
        let shown = &self.nodes[start..end];
        let plan = self.view.plan();
        let image = matches!(plan, Plan::Kitty | Plan::Sixel | Plan::HalfBlock);
        // The picture has one column per lane; the text lanes have two cells per lane, as the Git tab draws them.
        let lane_cells = if image { self.lanes } else { self.lanes * 2 };
        let lane_cells_u16 = u16::try_from(lane_cells).unwrap_or(u16::MAX);
        for (index, node) in shown.iter().enumerate() {
            let y = area.y + 1 + u16::try_from(index).unwrap_or(0);
            if !image {
                draw_text_lanes(node, self.lanes, area.x, y, buf);
            }
            let text_x = area.x.saturating_add(lane_cells_u16).saturating_add(1);
            let width = usize::from(area.right().saturating_sub(text_x));
            let line = format!("{} {}", node.commit.short, node.commit.subject);
            buf.set_stringn(text_x, y, &line, width, Style::default());
        }
        if !image || shown.is_empty() {
            return;
        }
        let picture_area = Rect::new(
            area.x,
            area.y + 1,
            lane_cells_u16,
            u16::try_from(shown.len()).unwrap_or(0),
        );
        self.cell = cell_px();
        let key = picture_key(start, shown.len(), self.lanes, self.cell);
        if self.shown != Some(key) {
            let rows: Vec<&Node> = shown.iter().collect();
            let picture = graph_image::render(&rows, self.lanes, u32::from(self.cell.0), 2 * u32::from(self.cell.0));
            // The picture is two cell heights per row's width: the ratio the image path fits cells to, so the rows
            // match. The worker scales it to the terminal's real cell.
            if let Ok(bytes) = graph_image::encode_png(&picture) {
                self.view.set_source(bytes, Format::Png);
                self.shown = Some(key);
            }
        }
        self.view.render(picture_area, buf);
    }

    /// The kitty escapes to write after the frame is flushed (see [`ImageView::take_pending_write`]).
    pub fn take_pending_write(&mut self) -> Option<Vec<u8>> {
        self.view.take_pending_write()
    }

    /// Removes the picture from the terminal, for when the trial quits (see [`ImageView::hide`]).
    pub fn hide(&mut self) {
        self.view.hide();
    }
}

/// What a picture was drawn for: its first row, its rows, its lanes and the cell's pixel size. Two draws with the same key
/// show the same picture.
fn picture_key(start: usize, rows: usize, lanes: usize, cell: (u16, u16)) -> u64 {
    let mut hasher = DefaultHasher::new();
    (start, rows, lanes, cell).hash(&mut hasher);
    hasher.finish()
}

/// A row's text lanes: a dot in its column, a line through the lanes that run past it, two cells per lane.
fn draw_text_lanes(node: &Node, lanes: usize, x: u16, y: u16, buf: &mut Buffer) {
    for lane in 0..lanes {
        let glyph = if lane == node.column {
            "●"
        } else if node.passing.get(lane).copied().unwrap_or(false) {
            "│"
        } else {
            " "
        };
        let cell_x = x.saturating_add(u16::try_from(lane * 2).unwrap_or(u16::MAX));
        buf.set_stringn(cell_x, y, glyph, 1, Style::default());
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use ratatui::buffer::Buffer;

    use super::*;
    use crate::panel::git::graph::{Commit, layout};

    fn commit(hash: &str, parents: &[&str]) -> Commit {
        Commit {
            hash: hash.to_owned(),
            short: hash.to_owned(),
            parents: parents.iter().map(|p| (*p).to_owned()).collect(),
            refs: Vec::new(),
            author: "test".to_owned(),
            when: 0,
            subject: format!("subject {hash}"),
            lit: false,
        }
    }

    /// A trial on a merge of `feat` into `main`, with the given terminal capabilities.
    fn trial(caps: Caps) -> GraphTrial {
        let nodes = layout(&[
            commit("M", &["A", "B"]),
            commit("A", &["R"]),
            commit("B", &["R"]),
            commit("R", &[]),
        ]);
        GraphTrial {
            lanes: graph_image::lane_count(&nodes),
            nodes,
            cell: (10, 20),
            view: ImageView::with_caps(ImageMode::Auto, caps),
            shown: None,
        }
    }

    #[test]
    fn a_terminal_without_images_draws_the_text_lanes_and_no_picture() {
        let mut trial = trial(Caps::default());
        assert_eq!(trial.view.plan(), Plan::Text, "no kitty, no sixel, no colour: text");
        let area = Rect::new(0, 0, 40, 6);
        let mut buf = Buffer::empty(area);
        trial.draw(area, 0, &mut buf);
        // Row 1 is M: its dot sits in lane 0, its second parent's lane runs past nothing above it.
        assert_eq!(buf[(0, 1)].symbol(), "●", "the dot of M in lane 0");
        // Row 2 is A: lane 1 runs past it, so a line stands in lane 1 (cell 2).
        assert_eq!(buf[(2, 2)].symbol(), "│", "B's lane runs past A's row");
        assert!(
            trial.take_pending_write().is_none(),
            "no image is queued without images"
        );
        assert!(trial.shown.is_none(), "no picture is encoded");
    }

    #[test]
    fn with_kitty_the_picture_takes_one_column_per_lane_and_the_text_starts_after_it() {
        let mut trial = trial(Caps {
            kitty: true,
            sixel: false,
            color: true,
            truecolor: true,
        });
        assert_eq!(trial.view.plan(), Plan::Kitty);
        let area = Rect::new(0, 0, 40, 6);
        let mut buf = Buffer::empty(area);
        trial.draw(area, 0, &mut buf);
        // The picture is decoded off the thread: draw until it is placed.
        let deadline = Instant::now() + Duration::from_mins(1);
        let mut written = String::new();
        loop {
            written.push_str(&String::from_utf8_lossy(
                &trial.take_pending_write().unwrap_or_default(),
            ));
            if written.contains("a=p,") {
                break;
            }
            assert!(Instant::now() < deadline, "the picture was not placed");
            std::thread::sleep(Duration::from_millis(2));
            trial.draw(area, 0, &mut buf);
        }
        assert!(written.contains(",c=2,r=4,"), "two columns for two lanes: {written:?}");
        assert_eq!(trial.lanes, 2, "the merge takes two lanes");
        assert_eq!(buf[(2, 1)].symbol(), " ", "one space after the two lane cells");
        assert_eq!(buf[(3, 1)].symbol(), "M", "the short hash of M starts at column 3");
        assert_eq!(
            buf[(0, 1)].symbol(),
            " ",
            "the picture cells are left blank for the image"
        );
    }
}
