//! The frame: where painted text goes, and what happens when it will not fit.
//!
//! # One frame, asked for once
//!
//! A terminal is not a source of truth, so nothing here asks one. The width comes in as an [`Ask`], the rows come
//! in as [`Repaint`]s, and the [`Frame`] that comes out is the whole answer — deterministic, so that the same
//! definition, the same state and the same ask produce the same characters. There is no event loop, no keyboard
//! and no focus that survives the call, which is what [`Region::Experience`](crate::memory::Region::Experience)
//! being `Rebuilt` promised: presentation state is derived, and a frame is what the derivation looks like once.
//!
//! # [`ViewKind`] decides the shape, which is the point
//!
//! A `list` is a table: one line per row, one column per binding. A `detail` or a `form` is a card: one field per
//! line, for one row. Before this file the kind was declared, checked, compiled and then never read — every view
//! was rendered by sweeping its unit and joining the cells with commas, so a form and a table were the same
//! sentence. Keeping the two shapes apart is the difference between showing a user a row and showing them a state.
//!
//! # Identity, never position
//!
//! A table prints the [`ObjId`] of every row it draws, so a reader can tell which of two lookalike rows moved.
//! `select` is validated against the rows *shown*, not against the unit's members: after a write that reached one
//! row, pointing at index 7 is a mistake about this frame, and saying `UAR071` beats redrawing a different row
//! under the same number.
//!
//! # ASCII, on purpose
//!
//! The marker is `>`, the cut is `~`, the edit marker is `*`. A box-drawing character would make a frame differ
//! between a UTF-8 terminal and a redirected file, and every expected string in a test would then depend on where
//! the test was run rather than on what the runtime decided.

use crate::definition::ir::{ApplicationIr, ViewKind};
use crate::diagnostic::Loc;
use crate::execution::{Cell, Repaint, Shows};
use crate::experience::error::{Error, Kind};
use crate::experience::paint::{self, Alignment};
use crate::experience::tree::{Node, Tree};
use crate::identity::{ObjId, SymbolId};

/// The width a frame is laid out for when the caller does not say. Seventy-two leaves room for a prompt and a
/// window's border on the smallest terminal anyone still uses, and a frame that needs more is the caller's to ask
/// for rather than the renderer's to guess.
pub const DEFAULT_WIDTH: u16 = 72;

/// The narrowest a view's own column may be squeezed to before the frame is refused instead of unreadable.
const MIN_COLUMN: usize = 4;

/// Between two columns, and after the indents that mark a line as part of the frame rather than its title.
const GAP: &str = "  ";

/// What a cell that had to be cut is suffixed with.
const CUT: char = '~';

/// Everything the caller says about the frame it wants.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ask {
    /// Which shown row the caller is standing on. An index into the rows this frame *shows*, defaulting to the
    /// first, and refused rather than reinterpreted when it names nothing.
    pub select: Option<usize>,
    /// The width the frame must fit.
    pub width: u16,
}

impl Default for Ask {
    /// No row selected, the default width: the ask behind a plain `uar ui`.
    fn default() -> Self {
        Ask {
            select: None,
            width: DEFAULT_WIDTH,
        }
    }
}

impl Ask {
    /// The ask that changes only the width, leaving no row selected.
    pub fn fitting(width: u16) -> Self {
        Ask {
            select: None,
            width,
        }
    }

    fn width(&self) -> usize {
        self.width as usize
    }
}

/// One drawn part of a frame. A variant per shape rather than one variant with a width and a flag, because a
/// caller that turns a frame into JSON has to be able to tell a table from a form without re-deriving it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Line {
    /// A declared heading, indented: the view's own text, not the frame's title.
    Heading(String),
    /// A declared button, in brackets because it answers nothing.
    Action(String),
    /// A list's table: header cells, then one padded cell set per shown row.
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    /// A detail or form's fields, as declared-label and painted-value pairs.
    Fields(Vec<(String, String)>),
    /// Something the frame says about itself, or one whole-table answer that is not a column.
    Note(String),
}

impl Line {
    /// The characters this part occupies. One structured line may be several terminal lines, which is why the
    /// frame renders to a list of strings and not to one.
    fn drawn(&self) -> Vec<String> {
        match self {
            Line::Heading(text) | Line::Action(text) | Line::Note(text) => vec![text.clone()],
            Line::Fields(fields) => {
                // Labels line up because a field's value is read against its own name; the values themselves
                // start at a common column and lean left, because a card's rows are different facts and
                // right-aligning money against a name is not a column of money.
                let widest = fields
                    .iter()
                    .map(|(label, _)| label.chars().count())
                    .max()
                    .unwrap_or(0);
                fields
                    .iter()
                    .map(|(label, value)| {
                        let name = pad(label, widest, Alignment::Left);
                        trim(&format!("{GAP}{name}{GAP}{value}"))
                    })
                    .collect()
            }
            Line::Table { headers, rows } => {
                let mut lines = vec![row(headers)];
                lines.extend(rows.iter().map(|cells| row(cells)));
                lines
            }
        }
    }
}

/// One column the frame resolved to a width. The CLI reports these so a caller can lay out a real grid without
/// re-deriving the arithmetic from the text.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Column {
    pub label: String,
    pub width: usize,
}

/// A report table: columns of text the CLI prints about its own work, laid out by the arithmetic this file already
/// owns.
///
/// An audit's history and a run's repaints are *records* — the same fields repeating down a page — so they read
/// better as columns than as a label re-typed on every line. They are drawn here rather than in `cli` because a
/// second aligner would be a second answer to one question: this file decides the gap between two columns, the `~`
/// that marks a cut cell and which column pays when a page runs out of width, and a report that disagreed with a
/// frame about those things would be the bug.
///
/// A report asks for no width, deliberately. A frame must fit a terminal because it is being looked at; an audit is
/// being read for a fact, and cutting `set purchase-1.placed_at = …` to land inside 72 columns would hide the
/// record the caller came for. `budget` exists for a caller that genuinely has one, such as a frame's own note.
#[derive(Default)]
pub struct Table {
    headers: Vec<String>,
    right: Vec<bool>,
    rows: Vec<Vec<String>>,
}

impl Table {
    /// Columns named by `headers`; `right` says which columns hold values that lean right, as counted numbers do.
    /// A column the caller says nothing about leans left, because forgetting to state is likelier than meaning it.
    pub fn new(headers: &[&str], right: &[bool]) -> Self {
        Table {
            headers: headers.iter().map(|header| header.to_string()).collect(),
            right: (0..headers.len())
                .map(|column| right.get(column).copied().unwrap_or(false))
                .collect(),
            rows: Vec::new(),
        }
    }

    /// One row, one cell per column. A disagreeing count is a caller mistake: it surfaces as a ragged line in the
    /// test that prints the table, which is where such a bug is visible, rather than as a refusal that would say
    /// nothing about the record the caller was trying to report.
    pub fn push(&mut self, cells: &[&str]) {
        debug_assert_eq!(
            cells.len(),
            self.headers.len(),
            "a report row must fill every column"
        );
        self.rows
            .push(cells.iter().map(|cell| cell.to_string()).collect());
    }

    /// The lines, each prefixed with `indent`. Widths are what the content needs; given a `budget` the widest column
    /// gives first — ties to the earlier one, the rule a [`Frame`] follows — and a cell that no longer fits is cut
    /// with `~`, so a squeezed table admits it instead of lying about its content.
    pub fn draw(&self, indent: &str, budget: Option<usize>) -> Vec<String> {
        let mut widths = (0..self.headers.len())
            .map(|column| self.natural(column))
            .collect::<Vec<_>>();
        if let Some(budget) = budget {
            while Self::spent(indent, &widths) > budget {
                let Some(peak) = widths.iter().max().copied() else {
                    break;
                };
                if peak <= 1 {
                    break;
                }
                if let Some(column) = widths.iter().position(|width| *width == peak) {
                    widths[column] -= 1;
                }
            }
        }
        let lean = |column: usize| {
            if self.right.get(column).copied().unwrap_or(false) {
                Alignment::Right
            } else {
                Alignment::Left
            }
        };
        let line = |cells: &[String]| {
            trim(&format!(
                "{indent}{}",
                (0..cells.len())
                    .map(|column| {
                        let width = widths.get(column).copied().unwrap_or(0);
                        pad(&cut(&cells[column], width), width, lean(column))
                    })
                    .collect::<Vec<_>>()
                    .join(GAP)
            ))
        };
        let mut lines = Vec::with_capacity(self.rows.len() + 1);
        lines.push(line(&self.headers));
        lines.extend(self.rows.iter().map(|cells| line(cells)));
        lines
    }

    /// How wide a column would be if it were never asked to share: its header, or its widest cell.
    fn natural(&self, column: usize) -> usize {
        self.headers
            .get(column)
            .map(|header| header.chars().count())
            .unwrap_or(0)
            .max(
                self.rows
                    .iter()
                    .filter_map(|cells| cells.get(column))
                    .map(|cell| cell.chars().count())
                    .max()
                    .unwrap_or(0),
            )
    }

    /// Characters one line of this table occupies: the indent, every column, and the gaps between them.
    fn spent(indent: &str, widths: &[usize]) -> usize {
        indent.chars().count()
            + widths.iter().sum::<usize>()
            + GAP.len() * widths.len().saturating_sub(1)
    }
}

/// What a frame shows, and how wide it made itself doing it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Frame {
    pub view: String,
    pub kind: &'static str,
    /// The unit's identity path, which the tree carries only as a [`SymbolId`].
    pub unit: String,
    lines: Vec<Line>,
    columns: Vec<Column>,
    /// Rows this frame draws.
    pub shown: usize,
    /// Rows the unit holds.
    pub total: usize,
}

/// One column while the frame is still deciding.
struct Draw {
    header: String,
    /// One cell per shown row, in the same order, never missing an entry.
    cells: Vec<String>,
    align: Alignment,
    /// Whether the view owns this width. The row marker and the row identity belong to the frame, and shrinking
    /// them would cost the reader the two things a frame exists to make legible.
    owned: bool,
}

/// The parts a layout produced, before the frame's own notes are appended.
#[derive(Default)]
struct Body {
    lines: Vec<Line>,
    columns: Vec<Column>,
}

impl Frame {
    /// Lay a view's answers out.
    ///
    /// `rows` is the unit's membership, which the frame reports as its total even when the repaints narrow what it
    /// draws; `ir` is asked only for the unit's identity path, because a frame that named a unit its own tree
    /// could not resolve would be a frame that lies about what it is showing.
    pub fn compose(
        ir: &ApplicationIr,
        tree: &Tree,
        repaints: &[Repaint],
        rows: &[ObjId],
        ask: &Ask,
    ) -> Result<Frame, Error> {
        let shown = shown_rows(repaints, rows);
        let index = ask.select.unwrap_or(0);
        if ask.select.is_some() && index >= shown.len() {
            return Err(Error::new(
                Kind::SelectStale,
                Loc::field(["views", tree.name.as_str()]),
                "select",
                format!(
                    "row {index} was selected and this frame shows {} row(s)",
                    shown.len()
                ),
            ));
        }
        let focus = shown.get(index).copied();
        // A card shows a row whether or not the caller named one — the first shown is the only honest default,
        // since a card is one row or nothing. A table's marker says *which* row someone is standing on, and a
        // frame nobody selected has no such row to claim.
        let marked = ask.select.and_then(|at| shown.get(at).copied());
        let card = !matches!(tree.kind, ViewKind::List);
        let mut body = if card {
            card_body(tree, focus, repaints)
        } else {
            list_body(tree, &shown, marked, repaints, ask)?
        };

        let mut lines = Vec::new();
        if card {
            if let Some(obj) = focus {
                // A card shows one row out of many, so it has to say which: the table puts the identity on every
                // line and does not need to repeat itself.
                lines.push(Line::Note(format!("{GAP}row {obj}")));
            }
        }
        lines.append(&mut body.lines);
        if card && focus.is_some() && !tree.editable().is_empty() {
            lines.push(Line::Note(format!("{GAP}* the caller may edit this field")));
        }
        lines.push(if rows.is_empty() {
            Line::Note(format!("{GAP}no row to show"))
        } else if shown.len() != rows.len() {
            Line::Note(format!("{GAP}{} of {} row(s)", shown.len(), rows.len()))
        } else {
            Line::Note(format!("{GAP}{} row(s)", rows.len()))
        });

        Ok(Frame {
            view: tree.name.clone(),
            kind: tree.kind.as_str(),
            unit: ir.symbol_path(tree.unit).to_string(),
            lines,
            columns: body.columns,
            shown: shown.len(),
            total: rows.len(),
        })
    }

    /// The frame's title line: what is being shown, in what shape, of what.
    fn title(&self) -> String {
        format!("view {} ({}) of {}", self.view, self.kind, self.unit)
    }

    /// Every line the frame draws, title first. The one form both a terminal and a diff read.
    pub fn drawn(&self) -> Vec<String> {
        let mut lines = vec![self.title()];
        for line in &self.lines {
            lines.extend(line.drawn());
        }
        lines
    }

    /// The frame as a terminal shows it: lines separated, no trailing blank line to print.
    pub fn text(&self) -> String {
        self.drawn().join("\n")
    }

    /// The structured parts, for a caller that would rather walk them than re-parse the text.
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// The columns the view owns, with the widths the frame settled on.
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// Compare this frame with an earlier one, line by line.
    ///
    /// Positional and not aligned: a frame that gained a row has the same text under a different number, and a
    /// reader of a diff wants to see the shift rather than be told nothing moved because two rows traded places.
    pub fn diff(&self, after: &Frame) -> Diff {
        let before = self.drawn();
        let later = after.drawn();
        let mut diff = Diff::default();
        let shared = before.len().min(later.len());
        for at in 0..shared {
            if before[at] == later[at] {
                diff.same += 1;
            } else {
                diff.changed.push((before[at].clone(), later[at].clone()));
            }
        }
        diff.removed.extend(before[shared..].iter().cloned());
        diff.added.extend(later[shared..].iter().cloned());
        diff
    }
}

/// What changed between two frames of one view.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Diff {
    /// Lines present in both positions with different text.
    pub changed: Vec<(String, String)>,
    /// Lines the later frame has and the earlier one did not.
    pub added: Vec<String>,
    /// Lines the earlier frame had and the later one does not.
    pub removed: Vec<String>,
    /// Lines that were already saying this.
    pub same: usize,
}

impl Diff {
    /// Whether the two frames were indistinguishable.
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.added.is_empty() && self.removed.is_empty()
    }
}

/// Which rows this frame draws, and why a repaint narrows them.
///
/// A repaint shaped per row names the rows its write reached, so the frame draws those and no others: a row no
/// column was asked about again has nothing new to show, and drawing it with holes would read as a state the
/// machine never answered. When nothing in the answer set is shaped per row — a heading, a whole-table set, or an
/// activation that wrote nothing, whose [`Repaint`]s therefore carry no row identities — the frame is the whole
/// unit, which is the only table the caller can have meant.
fn shown_rows(repaints: &[Repaint], rows: &[ObjId]) -> Vec<ObjId> {
    let mut painted: Vec<ObjId> = Vec::new();
    let mut per_row = false;
    for repaint in repaints {
        if let Some(cells) = paint::rows(repaint) {
            per_row = true;
            for obj in cells.iter().map(|(obj, _)| obj) {
                if !painted.contains(obj) {
                    painted.push(*obj);
                }
            }
        }
    }
    if per_row {
        painted.sort();
        return painted;
    }
    let mut all = rows.to_vec();
    all.sort();
    all.dedup();
    all
}

/// The element's answer, if this frame was given one. Searched rather than indexed because a repaint list is a
/// report and not a lookup table, and a tree is a handful of nodes long.
fn answer(repaints: &[Repaint], element: SymbolId) -> Option<&Repaint> {
    repaints.iter().find(|repaint| repaint.element == element)
}

/// A list: heading and button lines around one table of the bindings that answer per row.
fn list_body(
    tree: &Tree,
    shown: &[ObjId],
    marked: Option<ObjId>,
    repaints: &[Repaint],
    ask: &Ask,
) -> Result<Body, Error> {
    let mut body = Body::default();
    let mut pending: Vec<Draw> = Vec::new();
    for node in tree.nodes() {
        if node.invokes() {
            drain(&mut body, tree, &mut pending, shown, marked, ask)?;
            body.lines
                .push(Line::Action(format!("{GAP}[{}]", node.label)));
            continue;
        }
        if !node.presents() {
            drain(&mut body, tree, &mut pending, shown, marked, ask)?;
            body.lines
                .push(Line::Heading(format!("{GAP}{}", node.label)));
            continue;
        }
        match answer(repaints, node.element) {
            // A whole-table answer — one cell for the view, or a label — is one fact about the collection, so it
            // gets a line of its own rather than a column repeating the same sentence on every row.
            Some(repaint) if !matches!(repaint.shows, Shows::Rows(_)) => {
                drain(&mut body, tree, &mut pending, shown, marked, ask)?;
                let said = paint::shows(repaint);
                body.lines
                    .push(Line::Note(format!("{GAP}{}{GAP}{said}", node.label)));
            }
            other => {
                // An element the paint program never reached is still a column the view declared: it is drawn
                // with nothing in it, which is the frame disagreeing with nothing rather than hiding the gap.
                let cells = other.and_then(paint::rows).unwrap_or_default();
                let align = paint::aligns(node, sample(cells));
                let texts = shown
                    .iter()
                    .map(|obj| held(cells, obj).map(paint::cell).unwrap_or_default())
                    .collect();
                pending.push(Draw {
                    header: node.label.clone(),
                    cells: texts,
                    align,
                    owned: true,
                });
            }
        }
    }
    drain(&mut body, tree, &mut pending, shown, marked, ask)?;
    Ok(body)
}

/// Turn the columns gathered so far into a table, sized to fit.
fn drain(
    body: &mut Body,
    tree: &Tree,
    pending: &mut Vec<Draw>,
    shown: &[ObjId],
    marked: Option<ObjId>,
    ask: &Ask,
) -> Result<(), Error> {
    if pending.is_empty() {
        return Ok(());
    }
    let mut draws = vec![Draw {
        header: String::new(),
        cells: shown
            .iter()
            .map(|obj| if Some(*obj) == marked { ">" } else { " " }.to_string())
            .collect(),
        align: Alignment::Left,
        owned: false,
    }];
    let identities: Vec<String> = shown.iter().map(ObjId::to_string).collect();
    draws.push(Draw {
        header: "row".to_string(),
        cells: identities,
        align: Alignment::Left,
        owned: false,
    });
    draws.append(pending);

    let widths = fit(&draws, tree, ask)?;
    body.columns.extend(
        draws
            .iter()
            .zip(&widths)
            .filter(|(draw, _)| draw.owned)
            .map(|(draw, width)| Column {
                label: draw.header.clone(),
                width: *width,
            }),
    );
    let headers = draws
        .iter()
        .zip(&widths)
        .map(|(draw, width)| pad(&cut(&draw.header, *width), *width, draw.align))
        .collect();
    let rows = (0..shown.len())
        .map(|at| {
            draws
                .iter()
                .zip(&widths)
                .map(|(draw, width)| pad(&cut(&draw.cells[at], *width), *width, draw.align))
                .collect()
        })
        .collect();
    body.lines.push(Line::Table { headers, rows });
    Ok(())
}

/// The widest each column may be, shrinking the fattest one character at a time until the frame fits.
///
/// The widest column is the one paying for a narrow terminal, and a tie goes to the earlier one in tree order, so
/// two asks of the same width produce the same frame. Structural columns are skipped: a frame that cut `#3:0` down
/// to its budget would no longer say which row it had drawn, which is the fact the whole column exists to carry.
fn fit(draws: &[Draw], tree: &Tree, ask: &Ask) -> Result<Vec<usize>, Error> {
    let mut widths: Vec<usize> = draws.iter().map(Draw::natural).collect();
    let wanted = ask.width();
    loop {
        let gaps = GAP.len() * draws.len().saturating_sub(1);
        if widths.iter().sum::<usize>() + gaps <= wanted {
            break;
        }
        let mut widest: Option<usize> = None;
        for (at, draw) in draws.iter().enumerate() {
            if !draw.owned || widths[at] <= MIN_COLUMN {
                continue;
            }
            if widest.is_none_or(|held| widths[at] > widths[held]) {
                widest = Some(at);
            }
        }
        match widest {
            None => {
                // The whole line is what does not fit, and the frame's own columns are most of it: reporting only
                // the view's would produce a number *smaller* than the width asked for next to a refusal, which
                // reads as the renderer disagreeing with itself.
                return Err(Error::new(
                    Kind::TooWide,
                    Loc::field(["views", tree.name.as_str()]),
                    "width",
                    format!(
                        "{} view column(s) and the frame's marker and row columns need {} characters, and \
                         only {} were asked for",
                        draws.iter().filter(|draw| draw.owned).count(),
                        widths.iter().sum::<usize>() + gaps,
                        ask.width
                    ),
                ));
            }
            Some(at) => widths[at] -= 1,
        }
    }
    Ok(widths)
}

/// A detail or a form: one row, one field per line, the editable ones marked.
fn card_body(tree: &Tree, focus: Option<ObjId>, repaints: &[Repaint]) -> Body {
    let mut body = Body::default();
    let mut fields: Vec<(String, String)> = Vec::new();
    for node in tree.nodes() {
        if node.invokes() {
            flush(&mut body, &mut fields);
            body.lines
                .push(Line::Action(format!("{GAP}[{}]", node.label)));
            continue;
        }
        if !node.presents() {
            flush(&mut body, &mut fields);
            body.lines
                .push(Line::Heading(format!("{GAP}{}", node.label)));
            continue;
        }
        // With no row to show there is no value to label, and inventing blank fields would make an empty store
        // look like an unfilled form. The declarations still print; the closing note says why nothing else does.
        let Some(obj) = focus else { continue };
        match answer(repaints, node.element) {
            Some(repaint) if !matches!(repaint.shows, Shows::Rows(_)) => {
                flush(&mut body, &mut fields);
                let said = paint::shows(repaint);
                body.lines
                    .push(Line::Note(format!("{GAP}{}{GAP}{said}", node.label)));
            }
            other => {
                let cells = other.and_then(paint::rows).unwrap_or_default();
                let value = held(cells, &obj).map(paint::cell).unwrap_or_default();
                fields.push((label(node), value));
            }
        }
    }
    flush(&mut body, &mut fields);
    body
}

/// A field's name, marked when the caller may change what stands under it.
fn label(node: &Node) -> String {
    if node.writable {
        format!("{}*", node.label)
    } else {
        node.label.clone()
    }
}

fn flush(body: &mut Body, fields: &mut Vec<(String, String)>) {
    if !fields.is_empty() {
        body.lines.push(Line::Fields(std::mem::take(fields)));
    }
}

/// The value one cell stands for, and nothing else: an unanswered row is blank, because [`paint::cell`] has
/// already spent the word `nothing` on a cell the state does not hold, and one word must not mean two things.
fn held<'a>(cells: &'a [(ObjId, Cell)], obj: &ObjId) -> Option<&'a Cell> {
    cells
        .iter()
        .find(|(here, _)| here == obj)
        .map(|(_, cell)| cell)
}

/// The first value a repaint answers, which is the one whose declared type says how the column leans. An empty
/// repaint has no sample, and [`Cell::Empty`] leans left like any unsaid thing.
fn sample(cells: &[(ObjId, Cell)]) -> &Cell {
    cells.first().map_or(&Cell::Empty, |(_, cell)| cell)
}

/// How wide a column would be if it were never asked to share.
impl Draw {
    fn natural(&self) -> usize {
        self.header.chars().count().max(
            self.cells
                .iter()
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0),
        )
    }
}

/// Cut text to `width` characters, spending one of them on the mark that says text is missing. Multi-byte text is
/// counted in characters, so a cut cannot land inside one and panic on the way to a terminal.
fn cut(text: &str, width: usize) -> String {
    if width == 0 || text.chars().count() <= width {
        return text.to_string();
    }
    let mut kept: String = text.chars().take(width - 1).collect();
    kept.push(CUT);
    kept
}

fn pad(text: &str, width: usize, align: Alignment) -> String {
    let spaces = " ".repeat(width.saturating_sub(text.chars().count()));
    match align {
        Alignment::Left => format!("{text}{spaces}"),
        Alignment::Right => format!("{spaces}{text}"),
    }
}

fn row(cells: &[String]) -> String {
    trim(&cells.join(GAP))
}

/// A drawn line: columns joined, and the padding after the last one dropped, so that a frame redirected to a file
/// and a frame printed to a terminal hold the same bytes.
fn trim(line: &str) -> String {
    line.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::{Diagnostics, code};
    use crate::value::Value;

    /// One unit, a list that shows all of it and a form that edits part of it: the two shapes a
    /// [`ViewKind`] declares, from one definition.
    const SURFACE: &str = r#"{
        "format":"uar/1","app":{"name":"shop","version":"0.1.0"},
        "units":[{"name":"widget","properties":[
            {"name":"code","type":"text(32)","required":true},
            {"name":"price","type":{"type":"decimal","scale":2},"required":true},
            {"name":"count","type":"int","required":true},
            {"name":"note","type":"text(80)","required":true}]}],
        "views":[
            {"name":"board","unit":"widget","kind":"list","elements":[
                {"kind":"heading","name":"title","label":"Stock on hand"},
                {"kind":"table","name":"grid","bind":"widget"},
                {"kind":"status","name":"code","bind":"code"},
                {"kind":"status","name":"money","bind":"price"},
                {"kind":"status","name":"count","bind":"count"},
                {"kind":"status","name":"remark","bind":"note"},
                {"kind":"button","name":"push","label":"Push"}]},
            {"name":"tag","unit":"widget","kind":"form","elements":[
                {"kind":"field","name":"mark","bind":"code"},
                {"kind":"field","name":"cost","bind":"price","writable":true},
                {"kind":"field","name":"tale","bind":"note"},
                {"kind":"button","name":"save","label":"Save"}]}]}"#;

    fn ir() -> ApplicationIr {
        let mut notes = Diagnostics::new();
        crate::compiler::lower::build(SURFACE, &mut notes).expect("fixture lowers")
    }

    /// A view as a tree, with the definition it came from, which the frame needs for the unit's path.
    fn view(name: &str) -> (ApplicationIr, Tree) {
        let ir = ir();
        let id = ir.view_by_name(name).expect(name).id;
        let tree = Tree::build(&ir, id).expect("a declared view builds a tree");
        (ir, tree)
    }

    fn element(tree: &Tree, label: &str) -> SymbolId {
        tree.nodes()
            .iter()
            .find(|node| node.label == label)
            .unwrap_or_else(|| panic!("'{label}' is not one of the view's elements"))
            .element
    }

    fn row_of(tree: &Tree, seq: u64) -> ObjId {
        ObjId::new(tree.unit, seq)
    }

    /// A binding's answer, one cell per row: the shape a write narrows.
    fn shown(tree: &Tree, label: &str, cells: Vec<(ObjId, Cell)>) -> Repaint {
        Repaint {
            element: element(tree, label),
            shows: Shows::Rows(cells),
        }
    }

    /// A binding's answer about the whole collection: the shape no narrowing applies to.
    fn whole(tree: &Tree, label: &str, cell: Cell) -> Repaint {
        Repaint {
            element: element(tree, label),
            shows: Shows::Single(cell),
        }
    }

    fn text(value: &str) -> Cell {
        Cell::Scalar(Value::text(value))
    }

    /// The counter's per-row answers: a text column, two numeric ones and one remark long enough to be cut.
    fn columns(tree: &Tree, first: ObjId, second: ObjId) -> Vec<Repaint> {
        vec![
            shown(
                tree,
                "code",
                vec![(first, text("MUG-1")), (second, text("CUP-2"))],
            ),
            shown(
                tree,
                "money",
                vec![
                    (first, Cell::Scalar(Value::decimal(1250, 2))),
                    (second, Cell::Scalar(Value::decimal(0, 2))),
                ],
            ),
            shown(
                tree,
                "count",
                vec![
                    (first, Cell::Scalar(Value::Int(12))),
                    (second, Cell::Scalar(Value::Int(0))),
                ],
            ),
            shown(
                tree,
                "remark",
                vec![(first, text("hand-thrown mug")), (second, text("glaze"))],
            ),
        ]
    }

    /// Every binding of the counter view answered, over two rows: the frame the whole unit would be drawn as.
    fn counter(tree: &Tree, first: ObjId, second: ObjId) -> Vec<Repaint> {
        let mut repaints = vec![whole(tree, "grid", Cell::Set(vec![first, second]))];
        repaints.extend(columns(tree, first, second));
        repaints
    }

    #[test]
    fn a_list_view_lays_one_line_per_row() {
        let (ir, tree) = view("board");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        let repaints = counter(&tree, first, second);
        let rows = vec![first, second];
        let frame = Frame::compose(&ir, &tree, &repaints, &rows, &Ask::default())
            .expect("the default width holds this view");

        let drawn = frame.drawn();
        // Five parts, eight lines: a table is one part and draws a header plus one line per row.
        assert_eq!(frame.lines().len(), 5);
        assert_eq!(drawn.len(), 8);
        assert_eq!(frame.text(), drawn.join("\n"));
        assert_eq!(drawn[0], "view board (list) of shop.unit.widget");
        assert_eq!(
            drawn[1], "  Stock on hand",
            "a heading is the label it declared"
        );
        assert_eq!(
            drawn[2], "  grid  2 row(s)",
            "a table bound to the whole unit answers one fact, so it is a line and not a column of twos"
        );
        assert_eq!(
            drawn[3],
            format!("   row{}code   money  count  remark", " ".repeat(18)),
            "the header is the labels, at the widths the frame settled on"
        );
        assert_eq!(
            drawn[4],
            format!("   {first}  MUG-1  12.50     12  hand-thrown mug"),
            "no row is marked, because no row was selected, and money and counts lean right in their own columns"
        );
        assert_eq!(
            drawn[5],
            format!("   {second}  CUP-2   0.00      0  glaze"),
            "an unselected row keeps the same columns and carries no marker"
        );
        assert_eq!(drawn[6], "  [Push]");
        assert_eq!(drawn[7], "  2 row(s)");

        let widths: Vec<(&str, usize)> = frame
            .columns()
            .iter()
            .map(|column| (column.label.as_str(), column.width))
            .collect();
        assert_eq!(
            widths,
            vec![("code", 5), ("money", 5), ("count", 5), ("remark", 15)],
            "a column is as wide as the widest thing it holds, and the frame's own marker and identity \
             columns are not the view's geometry"
        );
        assert_eq!((frame.shown, frame.total), (2, 2));
    }

    #[test]
    fn a_form_view_lays_one_line_per_field() {
        let (ir, tree) = view("tag");
        let only = row_of(&tree, 3);
        let repaints = vec![
            shown(&tree, "mark", vec![(only, text("MUG-1"))]),
            shown(
                &tree,
                "cost",
                vec![(only, Cell::Scalar(Value::decimal(1250, 2)))],
            ),
            shown(&tree, "tale", vec![(only, text("hand-thrown mug"))]),
        ];
        let frame = Frame::compose(&ir, &tree, &repaints, &[only], &Ask::default())
            .expect("a form holds one row");

        assert_eq!(frame.kind, "form");
        assert_eq!(
            frame.text(),
            format!(
                "view tag (form) of shop.unit.widget\n  \
                 row {only}\n  \
                 mark   MUG-1\n  \
                 cost*  12.50\n  \
                 tale   hand-thrown mug\n  \
                 [Save]\n  \
                 * the caller may edit this field\n  \
                 1 row(s)"
            ),
            "a card names the row it draws, labels every field at one column, and marks what may be edited"
        );
        assert!(frame.columns().is_empty(), "a form has fields, not columns");
    }

    #[test]
    fn selecting_names_a_row_of_this_frame() {
        let (ir, tree) = view("tag");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        let repaints = vec![
            shown(
                &tree,
                "mark",
                vec![(first, text("MUG-1")), (second, text("CUP-2"))],
            ),
            shown(
                &tree,
                "cost",
                vec![
                    (first, Cell::Scalar(Value::Int(1250))),
                    (second, Cell::Scalar(Value::Int(300))),
                ],
            ),
        ];
        let rows = vec![first, second];
        let ask = Ask {
            select: Some(1),
            width: DEFAULT_WIDTH,
        };
        let frame = Frame::compose(&ir, &tree, &repaints, &rows, &ask).expect("row 2 is shown");
        let drawn = frame.text();
        assert!(drawn.contains(&format!("row {second}")), "{drawn}");
        assert!(!drawn.contains(&first.to_string()), "{drawn}");
        assert!(drawn.contains("CUP-2"), "{drawn}");
    }

    #[test]
    fn a_cell_wider_than_its_column_is_cut_and_marked() {
        let (ir, tree) = view("board");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        let repaints = counter(&tree, first, second);
        let rows = vec![first, second];
        // Two characters short, and the remark is the widest column the view owns, so the remark pays.
        let frame = Frame::compose(&ir, &tree, &repaints, &rows, &Ask::fitting(58))
            .expect("the frame fits by cutting one column");

        assert_eq!(
            frame
                .columns()
                .iter()
                .map(|column| column.width)
                .collect::<Vec<_>>(),
            vec![5, 5, 5, 13]
        );
        let drawn = frame.drawn();
        assert!(
            drawn[4].ends_with("hand-thrown ~"),
            "the cell lost two characters and one of them to the mark: {}",
            drawn[4]
        );
        assert!(drawn[3].ends_with("remark"), "{}", drawn[3]);
        assert!(
            drawn[5].ends_with("glaze"),
            "a cell that already fits is not touched: {}",
            drawn[5]
        );
        assert!(
            drawn.iter().all(|line| line.chars().count() <= 58),
            "the ask is a promise: {drawn:?}"
        );
    }

    /// Squeezing further, until every column the view owns is at the floor: which column loses a character is a
    /// rule, not a whim, and a frame that chose differently between runs would be unreadable as a diff.
    #[test]
    fn the_widest_column_pays_and_a_tie_goes_to_the_earlier_one() {
        let (ir, tree) = view("board");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        let repaints = counter(&tree, first, second);
        let rows = vec![first, second];
        let widths_at = |width: u16| {
            Frame::compose(&ir, &tree, &repaints, &rows, &Ask::fitting(width))
                .expect("it fits")
                .columns()
                .iter()
                .map(|column| column.width)
                .collect::<Vec<_>>()
        };

        assert_eq!(
            widths_at(58),
            vec![5, 5, 5, 13],
            "the remark is widest, so the remark pays"
        );
        assert_eq!(
            widths_at(48),
            vec![4, 4, 5, 5],
            "once the columns are level the squeeze starts at the front of the tree, not the back"
        );
        let floor =
            Frame::compose(&ir, &tree, &repaints, &rows, &Ask::fitting(46)).expect("46 holds");
        assert_eq!(
            floor
                .columns()
                .iter()
                .map(|column| column.width)
                .collect::<Vec<_>>(),
            vec![4, 4, 4, 4],
            "and no column goes below the floor"
        );
        let drawn = floor.drawn();
        assert!(
            drawn[3].ends_with("mon~  cou~  rem~"),
            "a header is a cell like any other, so it is cut too: {}",
            drawn[3]
        );
        assert!(
            drawn[4].contains("MUG~") && drawn[4].ends_with("han~"),
            "{}",
            drawn[4]
        );
    }

    #[test]
    fn a_frame_that_cannot_fit_is_refused() {
        let (ir, tree) = view("board");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        let repaints = counter(&tree, first, second);
        let rows = vec![first, second];
        // Four columns at the floor of 4, the marker and the row identity: 46 characters, and fewer were asked
        // for. A frame that squeezed further would print unreadable text and call it the application's answer.
        let error = Frame::compose(&ir, &tree, &repaints, &rows, &Ask::fitting(44))
            .expect_err("44 characters cannot hold this view");

        assert_eq!(error.kind, Kind::TooWide);
        assert_eq!(error.diagnostic().code, code::UI_FRAME_TOO_WIDE);
        assert_eq!(error.at, Loc::field(["views", "board"]));
        assert!(error.detail.contains("44"), "{}", error.detail);
        assert!(error.is_caller_fault());
    }

    #[test]
    fn selecting_a_row_the_frame_does_not_show_is_refused() {
        let (ir, tree) = view("board");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        let repaints = counter(&tree, first, second);
        let rows = vec![first, second];
        let ask = Ask {
            select: Some(2),
            width: DEFAULT_WIDTH,
        };
        let error = Frame::compose(&ir, &tree, &repaints, &rows, &ask)
            .expect_err("only rows 0 and 1 are shown");

        assert_eq!(error.kind, Kind::SelectStale);
        assert_eq!(error.diagnostic().code, code::UI_SELECT_STALE);
        assert_eq!(error.site, "select");
        assert!(error.detail.contains("shows 2 row(s)"), "{}", error.detail);
        assert!(error.is_caller_fault());
    }

    #[test]
    fn an_empty_store_is_a_frame_and_not_a_refusal() {
        let (ir, tree) = view("tag");
        let frame = Frame::compose(&ir, &tree, &[], &[], &Ask::default())
            .expect("nothing to show is still a frame");
        let drawn = frame.text();
        assert_eq!(
            drawn, "view tag (form) of shop.unit.widget\n  [Save]\n  no row to show",
            "the declarations survive and the values do not, because there is no row to answer for"
        );
        assert_eq!((frame.shown, frame.total), (0, 0));
    }

    #[test]
    fn a_repaint_narrows_the_rows_a_frame_draws() {
        let (ir, tree) = view("board");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        // The write reached one row: every binding answers that row and no other. The unit still holds two, which
        // is why the whole-table answer above the table still reads 2.
        let repaints = counter(&tree, first, first);
        let rows = vec![first, second];
        let frame = Frame::compose(&ir, &tree, &repaints, &rows, &Ask::default())
            .expect("one row is a frame");

        assert_eq!((frame.shown, frame.total), (1, 2));
        let drawn = frame.drawn();
        assert_eq!(
            drawn[drawn.len() - 1],
            "  1 of 2 row(s)",
            "narrowing is visible without --json"
        );
        assert!(
            drawn.iter().all(|line| !line.contains(&second.to_string())),
            "the row the write never touched is absent, and not present-and-stale: {drawn:?}"
        );
        assert_eq!(
            drawn[2], "  grid  2 row(s)",
            "a whole-table answer is not narrowed by a write, because it was never about one row"
        );
        assert_eq!(
            drawn[4],
            format!("   {first}  MUG-1  12.50     12  hand-thrown mug")
        );
    }

    #[test]
    fn a_selection_marks_one_line_and_no_selection_marks_none() {
        let (ir, tree) = view("board");
        let first = row_of(&tree, 1);
        let second = row_of(&tree, 2);
        let repaints = counter(&tree, first, second);
        let rows = vec![first, second];
        let marked = |select: Option<usize>| {
            let ask = Ask {
                select,
                width: DEFAULT_WIDTH,
            };
            Frame::compose(&ir, &tree, &repaints, &rows, &ask)
                .expect("both rows are shown")
                .drawn()
        };
        // The marker column is the frame's, so it is drawn either way: a table whose columns shifted when a row
        // was selected would be a frame that could not be compared with the one before the selection.
        let chosen = marked(Some(1));
        assert!(
            chosen[4].starts_with("  ") && chosen[5].starts_with("> "),
            "the second row is the selected one: {chosen:?}"
        );
        let plain = marked(None);
        assert!(
            plain.iter().all(|line| !line.starts_with('>')),
            "an unasked frame claims no selection: {plain:?}"
        );
    }

    #[test]
    fn two_frames_differ_by_the_lines_that_moved() {
        let (ir, tree) = view("tag");
        let only = row_of(&tree, 3);
        let priced = |amount: i64| {
            let repaints = vec![
                shown(&tree, "mark", vec![(only, text("MUG-1"))]),
                shown(
                    &tree,
                    "cost",
                    vec![(only, Cell::Scalar(Value::Int(amount)))],
                ),
            ];
            Frame::compose(&ir, &tree, &repaints, &[only], &Ask::default())
        };
        let before = priced(1250).expect("the first frame");
        let after = priced(1375).expect("the second frame");

        let moved = before.diff(&after);
        assert_eq!(moved.changed.len(), 1, "{moved:?}");
        assert_eq!(moved.changed[0].0, "  cost*  1250");
        assert_eq!(moved.changed[0].1, "  cost*  1375");
        assert!(
            moved.added.is_empty() && moved.removed.is_empty(),
            "{moved:?}"
        );
        assert_eq!(moved.same, before.drawn().len() - 1);

        let unchanged = before.diff(&before);
        assert!(unchanged.is_empty());
        assert_eq!(unchanged.same, before.drawn().len());
    }

    #[test]
    fn the_ask_everything_else_defaults_to_is_seventy_two() {
        let ask = Ask::default();
        assert_eq!((ask.select, ask.width), (None, DEFAULT_WIDTH));
        assert_eq!(DEFAULT_WIDTH, 72);
    }

    #[test]
    fn a_report_table_gives_every_column_the_width_its_content_needs() {
        let mut history = Table::new(&["version", "read", "record"], &[true, true, false]);
        history.push(&["v1", "v0", "create plant-1"]);
        history.push(&["v10", "v9", "set plant-1.name = Monstera"]);

        // No budget, so the longest record survives whole: an audit is read for a fact, and a cut fact is a worse
        // report than a wide one. The counted columns lean right, which is what makes the chain readable as
        // arithmetic down a page instead of as text to be scanned word by word.
        assert_eq!(
            history.draw("    ", None),
            vec![
                "    version  read  record",
                "         v1    v0  create plant-1",
                "        v10    v9  set plant-1.name = Monstera",
            ]
        );
    }

    #[test]
    fn a_squeezed_report_table_pays_from_the_widest_and_a_tie_goes_to_the_earlier_one() {
        let mut tied = Table::new(&["a", "b"], &[false, false]);
        tied.push(&["xxxx", "yyyy"]);
        // Four characters each, so twelve with the indent and the gap; ten were asked for and both columns are
        // equally wide, which is the case that must not depend on iteration order.
        assert_eq!(tied.draw("  ", Some(10)), vec!["  a    b", "  xx~  yy~"]);

        // Uneven: only the wide column gives, and it is the cut cell that says so.
        let mut reached = Table::new(&["binding", "value"], &[false, false]);
        reached.push(&["counter.availability", "7"]);
        reached.push(&["counter.total", "25.00"]);
        assert_eq!(
            reached.draw("  ", Some(26)),
            vec![
                "  binding            value",
                "  counter.availabi~  7",
                "  counter.total      25.00",
            ],
            "a cell that already fits is not touched, and one that had to give admits it"
        );
    }

    #[test]
    fn a_table_with_nothing_in_it_still_names_its_columns() {
        // The empty case is what a caller prints when a write reached nothing, and an header-only answer is honest:
        // it says which facts were being listed without inventing a row.
        let quiet = Table::new(&["binding", "value"], &[false, false]);
        assert_eq!(quiet.draw("    ", None), vec!["    binding  value"]);
    }
}
