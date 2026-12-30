//! Shows the elements inside of a row in the row itself, as small tables. Only
//! those of the rows on screen are read.

use crate::grid::{PAD, ROW, shorten, text};
use crate::scroll::grouped;
use eframe::egui;
use egui::{Painter, Pos2, Rect, Stroke, StrokeKind, Visuals, pos2, vec2};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;
use xml_core::edits::{Edits, Key};
use xml_core::rows::{Cell, Encoding, Row, Value, children, element, parse};

/// The height of a line of an inner table.
const LINE: f32 = 20.0;
/// How far an inner table is to the right of its box.
const INDENT: f32 = 18.0;
/// The space below an inner table.
const BELOW: f32 = 5.0;
/// The most rows, columns and levels that are shown in place. The rest can be
/// seen by opening the element as a table.
const MOST_ROWS: usize = 50;
const MOST_COLUMNS: usize = 30;
const MOST_LEVELS: usize = 8;
/// How many inner tables are kept.
const KEPT: usize = 2000;

/// An element or a list of them: the position of its row, and the column.
pub type Spot = (u64, String);

/// The place of an added row among the changes.
type AddedAs = Option<(Key, usize)>;

/// A value in an inner table, which can be changed.
#[derive(Debug)]
pub struct Target {
    row: Arc<Row>,
    pub column: String,
    /// None for a row of the file.
    added: AddedAs,
}

impl Target {
    /// Whether it is the same place, maybe read at another time.
    pub fn is(&self, other: &Self) -> bool {
        self.row.offset == other.row.offset
            && self.column == other.column
            && self.added == other.added
    }

    fn cell(&self) -> Option<&Cell> {
        self.row.cells.iter().find(|c| c.column == self.column)
    }

    pub fn text(&self, edits: &Edits) -> String {
        if self.added.is_none()
            && let Some(text) = edits.value(&self.row, self.cell(), &self.column)
        {
            return text.to_owned();
        }
        match self.cell().map(|c| &c.value) {
            Some(Value::Text(text)) => text.clone(),
            _ => String::new(),
        }
    }

    /// Why it can't be changed, if so.
    pub fn check(&self, edits: &Edits) -> Result<(), &'static str> {
        if self.added.is_none() && edits.is_deleted(&self.row) {
            return Err("This element is deleted. Open its table to bring it back.");
        }
        Edits::check(&self.row, self.cell(), &self.column)
    }

    pub fn set(
        &self,
        edits: &mut Edits,
        encoding: Encoding,
        text: &str,
    ) -> Result<(), &'static str> {
        self.check(edits)?;
        match &self.added {
            Some((key, number)) => {
                edits.set_added_value(encoding, (key, *number), &self.column, text)
            }
            None => edits.set_value(encoding, &self.row, self.cell(), &self.column, text),
        }
    }
}

/// What was drawn, for finding it under the pointer.
#[derive(Default)]
pub struct Marks {
    /// The boxes that open and close something.
    pub boxes: Vec<(Rect, Spot)>,
    pub cells: Vec<Mark>,
    /// The row and the column of the grid that are being drawn.
    pub around: (u64, usize),
}

/// A value of an inner table on screen.
pub struct Mark {
    /// Its whole height, but only the width that is in sight.
    pub rect: Rect,
    pub target: Arc<Target>,
    /// The row and the column of the grid it is in.
    pub around: (u64, usize),
}

impl Marks {
    pub fn find(&self, target: &Target) -> Option<&Mark> {
        self.cells.iter().find(|mark| mark.target.is(target))
    }

    /// The value beside another one in the same cell of the grid: at the right
    /// for a positive `x`, and below for a positive `y`.
    pub fn beside(&self, target: &Target, (x, y): (i32, i32)) -> Option<&Mark> {
        let from = self.find(target)?;
        let (old, middle) = (from.rect, from.rect.center());
        let distance = |mark: &Mark| {
            let new = mark.rect;
            let (room, in_line) = if y != 0 {
                let room = if y > 0 {
                    new.top() - old.bottom()
                } else {
                    old.top() - new.bottom()
                };
                (room, new.x_range().contains(middle.x))
            } else {
                let room = if x > 0 {
                    new.left() - old.right()
                } else {
                    old.left() - new.right()
                };
                (room, new.y_range().contains(middle.y))
            };
            (in_line && room > -1.0).then_some(room)
        };
        self.cells
            .iter()
            .filter(|mark| mark.around == from.around)
            .filter_map(|mark| distance(mark).map(|room| (room, mark)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, mark)| mark)
    }
}

#[derive(Default)]
pub struct Nested {
    /// Everything is open, apart from `turned`. Otherwise only that is.
    all: bool,
    turned: HashSet<Spot>,
    kept: HashMap<Spot, Arc<Inner>>,
}

/// An inner table, laid out.
#[derive(Debug, Default)]
pub struct Inner {
    /// The names of the columns, unless each line starts with its own.
    header: Option<Vec<String>>,
    widths: Vec<f32>,
    lines: Vec<Line>,
    /// Rows that are not shown.
    more: usize,
    pub width: f32,
    height: f32,
}

#[derive(Debug)]
struct Line {
    cells: Vec<Shown>,
    height: f32,
    added: bool,
    deleted: bool,
}

#[derive(Debug)]
enum Shown {
    /// The row has no such value, but it can be added.
    Nothing(Arc<Target>),
    /// Without a target, it is the name of something.
    Text {
        text: String,
        changed: bool,
        target: Option<Arc<Target>>,
    },
    /// Elements, with their number. Without a spot, they can't be opened here.
    Closed(String, Option<Spot>),
    Open(String, Spot, Inner),
}

/// What inner tables are read from.
struct Origin<'a> {
    encoding: Encoding,
    /// The bytes of the whole row, which is at `base` in the file.
    bytes: &'a [u8],
    base: u64,
    edits: &'a Edits,
}

impl Origin<'_> {
    fn at(&self, offset: u64) -> &[u8] {
        let start = offset.saturating_sub(self.base) as usize;
        self.bytes.get(start..).unwrap_or_default()
    }
}

/// The width of a column for so many letters.
fn width_for(letters: usize) -> f32 {
    (letters.min(40) as f32 * 8.0 + 2.0 * PAD).max(36.0)
}

/// How a closed or open element is written, after its box.
pub fn count_of(value: &Value) -> Option<String> {
    match value {
        Value::Text(_) => None,
        Value::Nested { children, .. } => Some(grouped(*children)),
        Value::List(count) => Some(format!("{} ×", grouped(*count))),
    }
}

impl Shown {
    fn width(&self) -> f32 {
        match self {
            Self::Nothing(_) => 0.0,
            Self::Text { text, .. } => width_for(text.chars().count()),
            Self::Closed(label, _) => INDENT + width_for(label.chars().count()),
            Self::Open(label, _, inner) => {
                (INDENT + width_for(label.chars().count())).max(INDENT + inner.width + PAD)
            }
        }
    }

    fn height(&self) -> f32 {
        match self {
            Self::Open(_, _, inner) => LINE + inner.height + BELOW,
            _ => LINE,
        }
    }
}

impl Nested {
    /// Whether any row may be higher than others.
    pub fn any(&self) -> bool {
        self.all || !self.turned.is_empty()
    }

    /// Opens or closes everything. Returns false if it was so already.
    pub fn set_all(&mut self, all: bool) -> bool {
        if self.all == all {
            return false;
        }
        self.all = all;
        self.turned.clear();
        self.kept.clear();
        true
    }

    pub fn toggle(&mut self, spot: Spot) {
        if !self.turned.remove(&spot) {
            self.turned.insert(spot);
        }
        self.kept.clear();
    }

    /// Reads everything again, because values changed.
    pub fn refresh(&mut self) {
        self.kept.clear();
    }

    /// Forgets what was opened, because the positions in the file changed.
    pub fn forget(&mut self) {
        self.turned.clear();
        self.kept.clear();
    }

    fn is_open(&self, spot: &Spot) -> bool {
        self.all != self.turned.contains(spot)
    }

    /// The inner table of a cell, if it is open and was read.
    pub fn get(&self, row: &Row, cell: &Cell) -> Option<&Arc<Inner>> {
        let spot = (row.offset, cell.column.clone());
        self.kept.get(&spot).filter(|_| self.is_open(&spot))
    }

    /// The inner table of a cell of a row of the file, if it is open, and
    /// whether it was read just now.
    pub fn open(
        &mut self,
        file: &mut File,
        encoding: Encoding,
        edits: &Edits,
        row: &Row,
        cell: &Cell,
    ) -> Option<(Arc<Inner>, bool)> {
        if matches!(cell.value, Value::Text(_)) {
            return None;
        }
        let spot = (row.offset, cell.column.clone());
        if !self.is_open(&spot) {
            return None;
        }
        if let Some(inner) = self.kept.get(&spot) {
            return Some((Arc::clone(inner), false));
        }
        let bytes = read(file, row.offset, row.close?).ok()?;
        let from = Origin {
            encoding,
            bytes: &bytes,
            base: row.offset,
            edits,
        };
        let inner = Arc::new(self.build(&from, row, cell, 1)?);
        if self.kept.len() >= KEPT {
            self.kept.clear();
        }
        self.kept.insert(spot, Arc::clone(&inner));
        Some((inner, true))
    }

    fn build(&self, from: &Origin, row: &Row, cell: &Cell, level: usize) -> Option<Inner> {
        let (offset, only) = match cell.value {
            Value::Nested { offset, .. } => (offset, None),
            Value::List(_) => (row.offset, Some(cell.column.as_str())),
            Value::Text(_) => return None,
        };
        let bytes = from.at(offset);
        let mut rows = children(from.encoding, offset, bytes);
        if let Some(name) = only {
            rows.retain(|row| row.name == name);
        }
        let mut rows: Vec<(Arc<Row>, AddedAs)> =
            rows.into_iter().map(|row| (Arc::new(row), None)).collect();
        if only.is_none() {
            let mut added = from.edits.added(offset);
            added.sort_by_key(|(_, added)| added.after);
            // From the last one, so that the numbers before stay right.
            for (key, added) in added.into_iter().rev() {
                let at = rows.len().min(added.after as usize + 1);
                let mut new = Vec::new();
                for (n, xml) in added.rows.iter().enumerate() {
                    for row in parse(from.encoding, 0, xml) {
                        new.push((Arc::new(row), Some((key.clone(), n))));
                    }
                }
                drop(rows.splice(at..at, new));
            }
        }

        let mut names = HashSet::new();
        let unique = rows.iter().all(|(row, _)| names.insert(row.name.as_str()));
        let only_text = |row: &Row| row.cells.iter().all(|c| c.column == "#text");
        let more = rows.len().saturating_sub(MOST_ROWS);
        if rows.iter().all(|(row, _)| only_text(row)) {
            // Values: a name and a text in each line.
            let lines = rows.iter().take(MOST_ROWS).map(|(row, added)| {
                let value = self.show(from, row, added, "#text", level);
                line(from, row, added, vec![name(&row.name), value])
            });
            return Some(Inner::new(None, lines.collect(), more));
        }
        if unique && only.is_none() && rows.iter().all(|(_, added)| added.is_none()) {
            // A record: a line for each of its elements.
            let record = Arc::new(element(from.encoding, offset, bytes)?);
            let columns: Vec<&str> = record
                .cells
                .iter()
                .map(|cell| cell.column.as_str())
                // Those of the record itself are columns of the row.
                .filter(|column| !column.starts_with('@'))
                .collect();
            let lines = columns.iter().take(MOST_ROWS).map(|&column| {
                let value = self.show(from, &record, &None, column, level);
                let cells = vec![name(column), value];
                match rows.iter().find(|(row, _)| row.name == column) {
                    Some((row, _)) => line(from, row, &None, cells),
                    None => Line::new(cells, false, false),
                }
            });
            let more = columns.len().saturating_sub(MOST_ROWS);
            return Some(Inner::new(None, lines.collect(), more));
        }
        // A table.
        let mut columns: Vec<String> = Vec::new();
        for cell in rows.iter().take(MOST_ROWS).flat_map(|(row, _)| &row.cells) {
            if columns.len() < MOST_COLUMNS && !columns.contains(&cell.column) {
                columns.push(cell.column.clone());
            }
        }
        // Elements of different names need theirs.
        let same = rows.iter().all(|(row, _)| row.name == rows[0].0.name);
        let lines = rows.iter().take(MOST_ROWS).map(|(row, added)| {
            let cells = columns
                .iter()
                .map(|column| self.show(from, row, added, column, level));
            let first = (!same).then(|| name(&row.name));
            line(from, row, added, first.into_iter().chain(cells).collect())
        });
        let lines = lines.collect();
        if !same {
            columns.insert(0, "Element".into());
        }
        Some(Inner::new(Some(columns), lines, more))
    }

    fn show(
        &self,
        from: &Origin,
        row: &Arc<Row>,
        added: &AddedAs,
        column: &str,
        level: usize,
    ) -> Shown {
        let cell = row.cells.iter().find(|c| c.column == column);
        let target = || {
            Arc::new(Target {
                row: Arc::clone(row),
                column: column.to_owned(),
                added: added.clone(),
            })
        };
        // Added rows are read with their changes.
        if added.is_none() && let Some(text) = from.edits.value(row, cell, column) {
            return Shown::Text {
                text: shorten(text),
                changed: true,
                target: Some(target()),
            };
        }
        let Some(cell) = cell else {
            return Shown::Nothing(target());
        };
        let Some(label) = count_of(&cell.value) else {
            return match &cell.value {
                Value::Text(text) => Shown::Text {
                    text: shorten(text),
                    changed: false,
                    target: Some(target()),
                },
                _ => Shown::Nothing(target()),
            };
        };
        // An added row has no place in the file yet.
        if added.is_some() || level >= MOST_LEVELS {
            return Shown::Closed(label, None);
        }
        let spot = (row.offset, column.to_owned());
        if self.is_open(&spot)
            && let Some(inner) = self.build(from, row, cell, level + 1)
        {
            return Shown::Open(label, spot, inner);
        }
        Shown::Closed(label, Some(spot))
    }
}

fn read(file: &mut File, start: u64, end: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(start))?;
    file.take(end.saturating_sub(start)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn name(name: &str) -> Shown {
    Shown::Text {
        text: name.to_owned(),
        changed: false,
        target: None,
    }
}

fn line(from: &Origin, row: &Row, added: &AddedAs, cells: Vec<Shown>) -> Line {
    let added = added.is_some();
    Line::new(cells, added, !added && from.edits.is_deleted(row))
}

impl Line {
    fn new(cells: Vec<Shown>, added: bool, deleted: bool) -> Self {
        Self {
            height: cells.iter().map(Shown::height).fold(LINE, f32::max),
            cells,
            added,
            deleted,
        }
    }
}

impl Inner {
    fn new(header: Option<Vec<String>>, lines: Vec<Line>, more: usize) -> Self {
        let columns = header.as_ref().map_or(2, Vec::len);
        let widths: Vec<f32> = (0..columns)
            .map(|n| {
                let name = header.as_ref().map_or(0, |names| names[n].chars().count() + 1);
                let cells = lines.iter().filter_map(|line| line.cells.get(n));
                cells.map(Shown::width).fold(width_for(name), f32::max)
            })
            .collect();
        let extra = usize::from(header.is_some()) + usize::from(more > 0);
        let height = lines.iter().map(|line| line.height).sum::<f32>() + extra as f32 * LINE;
        Self {
            width: widths.iter().sum(),
            height: height.max(LINE),
            header,
            widths,
            lines,
            more,
        }
    }

    /// The height of a row that has it open.
    pub fn row_height(&self) -> f32 {
        ROW + self.height + BELOW
    }

    /// Draws it at the left top corner `at`, and notes in `marks` where
    /// everything is.
    pub fn paint(
        &self,
        painter: &Painter,
        visuals: &Visuals,
        at: Pos2,
        marks: &mut Marks,
    ) {
        let clip = painter.clip_rect();
        let stroke = Stroke::new(1.0, visuals.weak_text_color().gamma_multiply(0.5));
        let all = Rect::from_min_size(at, vec2(self.width, self.height));
        if !clip.intersects(all) {
            return;
        }
        painter.rect_filled(all, 0.0, visuals.extreme_bg_color);
        let mut y = at.y;
        if let Some(names) = &self.header {
            let across = Rect::from_min_size(at, vec2(self.width, LINE));
            painter.rect_filled(across, 0.0, HEAD.gamma_multiply(0.22));
            let mut x = at.x;
            for (name, &width) in names.iter().zip(&self.widths) {
                let rect = Rect::from_min_size(pos2(x, y), vec2(width, LINE));
                text(painter, rect, name.clone(), visuals.strong_text_color());
                x += width;
            }
            y += LINE;
        }
        for line in &self.lines {
            let across = Rect::from_min_size(pos2(at.x, y), vec2(self.width, line.height));
            y += line.height;
            if !clip.intersects(across) {
                continue;
            }
            self.paint_line(painter, visuals, across, line, marks);
            painter.hline(across.x_range(), across.top(), stroke);
        }
        if self.more > 0 {
            let rect = Rect::from_min_size(pos2(at.x, y), vec2(self.width, LINE));
            painter.hline(rect.x_range(), rect.top(), stroke);
            let more = format!("and {} more", grouped(self.more as u64));
            text(painter, rect, more, visuals.weak_text_color());
        }
        let mut x = at.x;
        let end = if self.more > 0 { y } else { all.bottom() };
        for &width in &self.widths[..self.widths.len().saturating_sub(1)] {
            x += width;
            painter.vline(x, at.y..=end, stroke);
        }
        painter.rect_stroke(all, 0.0, stroke, StrokeKind::Inside);
    }

    fn paint_line(
        &self,
        painter: &Painter,
        visuals: &Visuals,
        across: Rect,
        line: &Line,
        marks: &mut Marks,
    ) {
        use crate::compare_view::{ADDED, CHANGED, REMOVED};
        if line.deleted {
            painter.rect_filled(across, 0.0, REMOVED.gamma_multiply(0.18));
        } else if line.added {
            painter.rect_filled(across, 0.0, ADDED.gamma_multiply(0.18));
        }
        let mut x = across.left();
        for (n, (cell, &width)) in line.cells.iter().zip(&self.widths).enumerate() {
            let rect = Rect::from_min_size(pos2(x, across.top()), vec2(width, LINE));
            x += width;
            let target = match cell {
                Shown::Nothing(target) => Some(target),
                Shown::Text { target, .. } => target.as_ref(),
                _ => None,
            };
            let clip = painter.clip_rect();
            if let Some(target) = target
                && clip.intersects(rect)
            {
                marks.cells.push(Mark {
                    rect: Rect::from_x_y_ranges(rect.intersect(clip).x_range(), rect.y_range()),
                    target: Arc::clone(target),
                    around: marks.around,
                });
            }
            match cell {
                Shown::Nothing(_) => {}
                Shown::Text {
                    text: value,
                    changed,
                    ..
                } => {
                    if *changed {
                        painter.rect_filled(rect, 0.0, CHANGED.gamma_multiply(0.25));
                    }
                    // The names at the start of the lines.
                    let color = if n == 0 && self.header.is_none() {
                        visuals.strong_text_color()
                    } else {
                        visuals.text_color()
                    };
                    text(painter, rect, value.clone(), color);
                }
                Shown::Closed(label, spot) => {
                    paint_box(painter, visuals, rect, label, false, spot.as_ref(), marks);
                }
                Shown::Open(label, spot, inner) => {
                    paint_box(painter, visuals, rect, label, true, Some(spot), marks);
                    let at = pos2(rect.left() + INDENT, rect.bottom());
                    inner.paint(painter, visuals, at, marks);
                }
            }
        }
        if line.deleted {
            let y = across.top() + LINE / 2.0;
            painter.hline(across.x_range(), y, Stroke::new(1.0, REMOVED));
        }
    }
}

/// The color of column names, before it is made pale.
const HEAD: egui::Color32 = egui::Color32::from_rgb(0xE0, 0xB4, 0x20);

/// Draws the box with `+` or `-`, and the number of elements after it. `cell` is
/// as high as one line.
pub fn paint_box(
    painter: &Painter,
    visuals: &Visuals,
    cell: Rect,
    label: &str,
    open: bool,
    spot: Option<&Spot>,
    marks: &mut Marks,
) {
    let link = visuals.hyperlink_color;
    let Some(spot) = spot else {
        text(painter, cell, format!("▶ {label}"), link);
        return;
    };
    let center = pos2(cell.left() + PAD + 5.0, cell.center().y);
    let stroke = Stroke::new(1.0, link);
    let square = Rect::from_center_size(center, vec2(11.0, 11.0));
    painter.rect_stroke(square, 1.0, stroke, StrokeKind::Inside);
    painter.hline(center.x - 3.0..=center.x + 3.0, center.y, stroke);
    if !open {
        painter.vline(center.x, center.y - 3.0..=center.y + 3.0, stroke);
    }
    let mut rest = cell;
    rest.min.x += INDENT - 2.0;
    text(painter, rest, label.to_owned(), link);
    // Easier to hit than the square alone.
    let hit = square.expand(4.0).intersect(painter.clip_rect());
    if hit.is_positive() {
        marks.boxes.push((hit, spot.clone()));
    }
}

/// Where the inner table of a cell of the grid starts.
pub fn start_in(cell: Rect) -> Pos2 {
    pos2(cell.left() + INDENT, cell.top() + ROW)
}

/// The width that a column of the grid needs for `inner`.
pub fn column_width(inner: &Inner) -> f32 {
    INDENT + inner.width + PAD
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<c><name><en>Austria</en><own>Österreich</own></name>\
        <states><state code='1'><name>Tyrol</name><cities><city>Innsbruck</city>\
        <city>Kufstein</city></cities></state><state code='2'><name>Vienna</name>\
        <cities><city>Vienna</city></cities></state></states>\
        <tag>a</tag><tag>b</tag></c>";

    fn build(nested: &Nested, edits: &Edits, column: &str) -> Inner {
        let row = element(Encoding::Utf8, 100, XML.as_bytes()).unwrap();
        let cell = row.cells.iter().find(|c| c.column == column).unwrap();
        let from = Origin {
            encoding: Encoding::Utf8,
            bytes: XML.as_bytes(),
            base: 100,
            edits,
        };
        nested.build(&from, &row, cell, 1).unwrap()
    }

    fn texts(line: &Line) -> Vec<String> {
        let cells = line.cells.iter().map(|cell| match cell {
            Shown::Nothing(_) => String::new(),
            Shown::Text { text, .. } => text.clone(),
            Shown::Closed(label, _) => format!("+{label}"),
            Shown::Open(label, ..) => format!("-{label}"),
        });
        cells.collect()
    }

    /// The value in a line of an inner table.
    fn target(inner: &Inner, line: usize, cell: usize) -> Arc<Target> {
        match &inner.lines[line].cells[cell] {
            Shown::Nothing(target) => Arc::clone(target),
            Shown::Text { target, .. } => Arc::clone(target.as_ref().unwrap()),
            other => panic!("{other:?} is no value"),
        }
    }

    #[test]
    fn values_can_be_changed() {
        let (nested, mut edits) = (Nested::default(), Edits::default());
        for (column, line, cell, new) in [
            ("name", 1, 1, "Oostenrijk"),
            ("tag", 1, 1, "c & d"),
            ("states", 0, 1, "Tirol"),
        ] {
            let value = target(&build(&nested, &edits, column), line, cell);
            value.set(&mut edits, Encoding::Utf8, new).unwrap();
            assert_eq!(value.text(&edits), new);
            let inner = build(&nested, &edits, column);
            assert_eq!(texts(&inner.lines[line])[cell], new);
            assert!(target(&inner, line, cell).is(&value));
        }
        for _ in 0..3 {
            edits.undo();
        }
        assert!(edits.is_empty());
    }

    #[test]
    fn records_and_lists() {
        let (nested, edits) = (Nested::default(), Edits::default());
        let name = build(&nested, &edits, "name");
        assert_eq!(name.header, None);
        assert_eq!(texts(&name.lines[1]), ["own", "Österreich"]);
        let tags = build(&nested, &edits, "tag");
        assert_eq!(tags.lines.len(), 2);
        assert_eq!(texts(&tags.lines[1]), ["tag", "b"]);
    }

    #[test]
    fn tables_in_tables() {
        let mut nested = Nested::default();
        let edits = Edits::default();
        let states = build(&nested, &edits, "states");
        assert_eq!(states.header.as_deref().unwrap(), ["@code", "name", "cities"]);
        assert_eq!(texts(&states.lines[0]), ["1", "Tyrol", "+2"]);
        let closed = states.height;
        assert!(nested.set_all(true) && !nested.set_all(true));
        let states = build(&nested, &edits, "states");
        assert!(states.height > closed);
        let Shown::Open(label, spot, cities) = &states.lines[0].cells[2] else {
            panic!("the cities should be open");
        };
        assert_eq!((label.as_str(), cities.lines.len()), ("2", 2));
        assert_eq!(texts(&cities.lines[0]), ["city", "Innsbruck"]);
        // One of them alone can be closed again.
        nested.toggle(spot.clone());
        let states = build(&nested, &edits, "states");
        assert_eq!(texts(&states.lines[0])[2], "+2");
        assert_eq!(texts(&states.lines[1])[2], "-1");
    }
}
