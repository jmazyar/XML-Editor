//! Shows the rows of a table, and lets the user change them. Only the rows in
//! sight are read and drawn.

use crate::compare_view::{ADDED, CHANGED, REMOVED};
use crate::field;
use crate::nested::{self, Marks, Nested, Spot, Target};
use crate::scroll::{self, BAR, Scroll, grouped, row_after_keys};
use eframe::egui;
use egui::text::{LayoutJob, TextWrapping};
use egui::{
    Align2, Color32, CursorIcon, Event, FontId, Key, Painter, Rect, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use std::collections::HashMap;
use std::sync::Arc;
use xml_core::edits::{Edits, Key as EditKey, empty_row};
use xml_core::rows::{Cell, Encoding, Place, Row, Table, Value, parse};

pub const ROW: f32 = 22.0;
const HEADER: f32 = 26.0;
/// The space beside the text of a cell.
pub const PAD: f32 = 6.0;
/// The longest text that is laid out for a cell.
const SHOWN: usize = 400;
/// Files with random names would add columns without end.
const COLUMNS: usize = 1000;

struct Column {
    name: String,
    width: f32,
    /// Its width before an inner table made it wider.
    before: Option<f32>,
}

/// Where a row is on screen.
#[derive(Clone, Copy)]
struct Spread {
    number: u64,
    top: f32,
    height: f32,
}

/// What a row on screen is, apart from its content.
#[derive(Clone)]
enum Source {
    /// A row of the file, by its number there.
    File(u64),
    /// A row that was added, by its place among those added together.
    Added(EditKey, usize),
}

/// A row that is on screen.
#[derive(Clone)]
struct Seen {
    /// Its number on screen, which counts added rows as well.
    number: u64,
    source: Source,
    rows: Arc<Vec<Row>>,
    at: usize,
}

impl Seen {
    fn row(&self) -> &Row {
        &self.rows[self.at]
    }

    fn cell(&self, column: &str) -> Option<&Cell> {
        self.row().cells.iter().find(|c| c.column == column)
    }

    /// A changed value, or None if it is as in the file.
    fn changed<'a>(&self, edits: &'a Edits, column: &str) -> Option<&'a str> {
        match self.source {
            Source::File(_) => edits.value(self.row(), self.cell(column), column),
            // Added rows are read with their changes.
            Source::Added(..) => None,
        }
    }

    fn deleted(&self, edits: &Edits) -> bool {
        matches!(self.source, Source::File(_)) && edits.is_deleted(self.row())
    }

    /// Whether it is in the file, and whole, so that its elements can be found.
    fn has_place(&self) -> bool {
        matches!(self.source, Source::File(_)) && self.row().close.is_some()
    }

    /// The text of a cell, unless it has elements.
    fn text(&self, edits: &Edits, column: &str) -> Option<String> {
        if let Some(text) = self.changed(edits, column) {
            return Some(text.to_owned());
        }
        match self.cell(column).map(|c| &c.value) {
            None => Some(String::new()),
            Some(Value::Text(text)) => Some(text.clone()),
            Some(_) => None,
        }
    }
}

/// Rows added after row `after` of the file.
struct Added {
    after: u64,
    key: EditKey,
    rows: Vec<Arc<Vec<Row>>>,
}

/// A value: in a column of the grid, or in an inner table.
#[derive(Clone)]
enum At {
    Cell(Seen, usize),
    Inner(Arc<Target>),
}

/// A value that is being typed.
struct Editing {
    at: At,
    text: String,
    /// In a window of its own, for long text.
    large: bool,
    /// It has the keyboard already.
    focused: bool,
}

/// What the menus ask for. Applies to the selected row.
#[derive(Clone, Copy, PartialEq)]
pub enum Command {
    Edit,
    EditLarge,
    InsertRow,
    DuplicateRow,
    /// Or brings a deleted one back.
    DeleteRow,
}

/// What a table is shown with.
pub struct Setting<'a> {
    pub table: &'a mut Table,
    pub edits: &'a mut Edits,
    /// The position of the table in the file.
    pub offset: u64,
    /// Whether the elements inside of rows are shown in place.
    pub nested: bool,
    /// Whether the keys are meant for the table.
    pub keys: bool,
}

/// The width of a new column whose longest text has so many letters.
fn width_for(letters: usize) -> f32 {
    (letters as f32 * 8.0 + 2.0 * PAD).clamp(60.0, 320.0)
}

pub struct Grid {
    columns: Vec<Column>,
    by_name: HashMap<String, usize>,
    /// How many of the columns keep their width.
    settled: usize,
    pub scroll: Scroll,
    left: f32,
    nested: Nested,
    /// The parts of inner tables on screen.
    marks: Marks,
    /// The selected value in an inner table of the selected cell.
    inside: Option<Arc<Target>>,
    /// How many rows were in sight, if some are higher than others.
    in_sight: f64,
    /// The selected row and column.
    pub selected: (u64, usize),
    added: Vec<Added>,
    /// The revision of the changes that `added` is from.
    revision: Option<u64>,
    editing: Option<Editing>,
    pub command: Option<Command>,
    /// Why something could not be done.
    pub notice: Option<String>,
    /// Where to go back to, once the table is read that far again.
    kept: Option<(f64, u64)>,
    /// A position of the file to go to, once the table is read that far.
    pub find: Option<u64>,
    /// The column to select there.
    pub find_column: Option<String>,
}

impl Default for Grid {
    fn default() -> Self {
        Self {
            columns: vec![Column {
                name: "Element".into(),
                width: 110.0,
                before: None,
            }],
            by_name: HashMap::new(),
            settled: 0,
            scroll: Scroll::default(),
            left: 0.0,
            nested: Nested::default(),
            marks: Marks::default(),
            inside: None,
            in_sight: 0.0,
            selected: (0, 0),
            added: Vec::new(),
            revision: None,
            editing: None,
            command: None,
            notice: None,
            kept: None,
            find: None,
            find_column: None,
        }
    }
}

pub fn shorten(text: &str) -> String {
    let mut short: String = text.chars().take(SHOWN).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    // Line breaks and tabs would leave the row.
    short.replace(['\n', '\r', '\t'], " ")
}

/// Text in one line, cut off at `width`.
pub fn text(painter: &Painter, rect: Rect, text: String, color: Color32) {
    let mut job = LayoutJob::simple_singleline(text, FontId::proportional(13.0), color);
    job.wrap = TextWrapping::truncate_at_width((rect.width() - 2.0 * PAD).max(0.0));
    let galley = painter.layout_job(job);
    let y = rect.center().y - galley.size().y / 2.0;
    painter.galley(pos2(rect.left() + PAD, y), galley, color);
}

impl Grid {
    pub fn is_editing(&self) -> bool {
        self.editing.is_some()
    }

    /// Keeps the place in the table while it is read again.
    pub fn keep_place(&mut self) {
        self.kept = Some((self.scroll.top, self.selected.0));
        self.nested.forget();
        self.inside = None;
        self.revision = None;
    }

    /// Takes over the value that is being typed, if any.
    pub fn commit(&mut self, edits: &mut Edits, encoding: Encoding) {
        if let Some(editing) = self.editing.take() {
            self.set(edits, encoding, &editing.at, &editing.text);
        }
    }

    /// Goes to a row, with some rows above it.
    pub fn go_to(&mut self, row: u64) {
        self.inside = None;
        self.selected.0 = row;
        // The table keeps this in range.
        self.scroll.top = row.saturating_sub(5) as f64;
    }

    /// The selected value, which is in the row `seen`.
    fn at(&self, seen: &Seen) -> At {
        match &self.inside {
            Some(target) => At::Inner(Arc::clone(target)),
            None => At::Cell(seen.clone(), self.selected.1),
        }
    }

    fn set(&mut self, edits: &mut Edits, encoding: Encoding, at: &At, text: &str) {
        let (seen, column) = match at {
            At::Cell(seen, column) => (seen, *column),
            At::Inner(target) => {
                let result = target.set(edits, encoding, text);
                self.notice = result.err().map(str::to_owned);
                return;
            }
        };
        let name = &self.columns[column].name;
        let result = if column == 0 {
            Err("To rename all rows, use Tools → Rename.")
        } else if seen.deleted(edits) {
            Err("This row is deleted. Bring it back to edit it.")
        } else {
            match &seen.source {
                Source::File(_) => {
                    edits.set_value(encoding, seen.row(), seen.cell(name), name, text)
                }
                Source::Added(key, place) => {
                    edits.set_added_value(encoding, (key, *place), name, text)
                }
            }
        };
        self.notice = result.err().map(str::to_owned);
    }

    /// Lets the user type in a cell, in place of its value or after it.
    fn edit(&mut self, edits: &Edits, at: At, typed: Option<String>, large: bool) {
        let (refused, old) = match &at {
            At::Inner(target) => (target.check(edits).err(), Some(target.text(edits))),
            At::Cell(seen, column) => {
                let name = &self.columns[*column].name;
                let refused = if *column == 0 {
                    Some("To rename all rows, use Tools → Rename.")
                } else if seen.deleted(edits) {
                    Some("This row is deleted. Bring it back to edit it.")
                } else {
                    Edits::check(seen.row(), seen.cell(name), name).err()
                };
                (refused, seen.text(edits, name))
            }
        };
        self.notice = refused.map(str::to_owned);
        if refused.is_some() {
            return;
        }
        let text = typed.or(old).unwrap_or_default();
        self.editing = Some(Editing {
            at,
            large: large || text.contains('\n') || text.chars().count() > SHOWN,
            text,
            focused: false,
        });
    }

    fn run(&mut self, command: Command, setting: &mut Setting, seen: &Seen) {
        let encoding = setting.table.encoding();
        let edits = &mut *setting.edits;
        let row = seen.row();
        let result: std::io::Result<bool> = match (command, &seen.source) {
            (Command::Edit | Command::EditLarge, _) => {
                let large = command == Command::EditLarge;
                self.edit(edits, self.at(seen), None, large);
                return;
            }
            (Command::DeleteRow, Source::File(_)) => edits
                .toggle_deleted(row)
                .map(|()| false)
                .map_err(std::io::Error::other),
            (Command::DeleteRow, Source::Added(key, place)) => {
                edits.remove_added(key, *place);
                Ok(false)
            }
            (Command::DuplicateRow, _) if seen.deleted(edits) => Err(std::io::Error::other(
                "This row is deleted. Bring it back to copy it.",
            )),
            (_, Source::File(number)) => {
                let file = setting.table.file();
                let xml = match (command, row.close) {
                    (Command::DuplicateRow, Some(close)) => edits.read(file, row.offset, close),
                    (Command::DuplicateRow, None) => {
                        Err(std::io::Error::other("This row is too large to be copied."))
                    }
                    _ => Ok(empty_row(encoding, row)),
                };
                xml.and_then(|xml| edits.add_row(file, setting.offset, *number, row, xml))
                    .map(|()| true)
            }
            (_, Source::Added(key, place)) => {
                let xml = match command {
                    Command::DuplicateRow => edits.added_row(key, *place),
                    _ => None,
                };
                let xml = xml.unwrap_or_else(|| empty_row(encoding, row));
                edits.copy_added(key, *place, xml);
                Ok(true)
            }
        };
        match result {
            Ok(added) => {
                self.notice = None;
                self.inside = None;
                // On to the new row.
                self.selected.0 += u64::from(added);
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
    }

    /// Reads the added rows, if they changed.
    fn read_added(&mut self, setting: &Setting) {
        if self.revision == Some(setting.edits.revision) {
            return;
        }
        self.revision = Some(setting.edits.revision);
        self.nested.refresh();
        let encoding = setting.table.encoding();
        let added = setting.edits.added(setting.offset).into_iter();
        self.added = added
            .map(|(key, added)| Added {
                after: added.after,
                key,
                rows: added
                    .rows
                    .iter()
                    .map(|xml| Arc::new(parse(encoding, 0, xml)))
                    .collect(),
            })
            .collect();
    }

    /// The columns that were seen so far, without that of the element.
    pub fn column_names(&self) -> Vec<String> {
        self.columns[1..].iter().map(|c| c.name.clone()).collect()
    }

    pub fn selected_column(&self) -> Option<String> {
        let column = self.columns.get(self.selected.1);
        column.filter(|_| self.selected.1 > 0).map(|c| c.name.clone())
    }

    /// The number that a row of the file has on screen.
    fn on_screen(&self, row: u64) -> u64 {
        let before = self.added.iter().filter(|a| a.after < row);
        row + before.map(|a| a.rows.len() as u64).sum::<u64>()
    }

    /// The selected row of the file, or the one before if it was added.
    pub fn selected_in_file(&self) -> u64 {
        let mut before = 0;
        for added in &self.added {
            let first = added.after + 1 + before;
            if self.selected.0 < first {
                break;
            }
            if self.selected.0 - first < added.rows.len() as u64 {
                return added.after;
            }
            before += added.rows.len() as u64;
        }
        self.selected.0 - before
    }

    /// The row with a number on screen.
    fn seen(&self, table: &mut Table, number: u64) -> Option<Seen> {
        let mut before = 0;
        for added in &self.added {
            let first = added.after + 1 + before;
            if number < first {
                break;
            }
            let place = (number - first) as usize;
            if let Some(rows) = added.rows.get(place) {
                return (!rows.is_empty()).then(|| Seen {
                    number,
                    source: Source::Added(added.key.clone(), place),
                    rows: Arc::clone(rows),
                    at: 0,
                });
            }
            before += added.rows.len() as u64;
        }
        let in_file = number - before;
        table.row(in_file).map(|(rows, at)| Seen {
            number,
            source: Source::File(in_file),
            rows,
            at,
        })
    }

    /// Adds the columns that `rows` have and no row before them had, wide enough
    /// for the longest value there. `complete` is false while more rows are
    /// about to appear below them.
    fn learn(&mut self, rows: &[Seen], complete: bool) {
        for cell in rows.iter().flat_map(|seen| &seen.row().cells) {
            let column = match self.by_name.get(&cell.column).copied() {
                // Its width may be the user's by now.
                Some(column) if column < self.settled => continue,
                Some(column) => column,
                None if self.columns.len() >= COLUMNS => continue,
                None => {
                    let column = self.columns.len();
                    self.by_name.insert(cell.column.clone(), column);
                    self.columns.push(Column {
                        name: cell.column.clone(),
                        width: width_for(cell.column.chars().count() + 1),
                        before: None,
                    });
                    column
                }
            };
            let letters = match &cell.value {
                Value::Text(text) => text.chars().take(40).count(),
                _ => 12,
            };
            let width = &mut self.columns[column].width;
            *width = width.max(width_for(letters));
        }
        if complete {
            self.settled = self.columns.len();
        }
    }

    /// The element in a cell that can be opened as a table.
    fn place(&self, row: &Row, column: usize) -> Option<Place> {
        let of_row = Place {
            offset: row.offset,
            name: row.name.clone(),
        };
        if column == 0 {
            return Some(of_row);
        }
        let name = &self.columns[column].name;
        let cell = row.cells.iter().find(|c| c.column == *name)?;
        match cell.value {
            Value::Nested { offset, .. } => Some(Place {
                offset,
                name: name.clone(),
            }),
            Value::List(_) => Some(of_row),
            Value::Text(_) => None,
        }
    }

    /// Gives the columns the width they had without inner tables.
    fn narrow(&mut self) {
        for column in &mut self.columns {
            column.width = column.before.take().unwrap_or(column.width);
        }
    }

    fn toggle(&mut self, spot: Spot) {
        self.inside = None;
        self.nested.toggle(spot);
        self.narrow();
    }

    /// The height of a row, with the inner tables that are open in it.
    fn height_of(&mut self, setting: &mut Setting, seen: &Seen) -> f32 {
        if !self.nested.any() || !seen.has_place() {
            return ROW;
        }
        self.learn(std::slice::from_ref(seen), false);
        let encoding = setting.table.encoding();
        let mut height = ROW;
        for cell in &seen.row().cells {
            let file = setting.table.file();
            let open = self.nested.open(file, encoding, setting.edits, seen.row(), cell);
            let Some((inner, new)) = open else {
                continue;
            };
            height = height.max(inner.row_height());
            if new && let Some(&column) = self.by_name.get(&cell.column) {
                let column = &mut self.columns[column];
                let wanted = nested::column_width(&inner).min(1200.0);
                if wanted > column.width {
                    column.before.get_or_insert(column.width);
                    column.width = wanted;
                }
            }
        }
        height
    }

    fn height_at(&mut self, setting: &mut Setting, number: u64) -> f32 {
        match self.seen(setting.table, number) {
            Some(seen) => self.height_of(setting, &seen),
            None => ROW,
        }
    }

    /// The top row, with the part of it that is out of sight, when `row` is at the
    /// bottom of a table of this height.
    fn top_for_last(&mut self, setting: &mut Setting, row: u64, height: f32) -> f64 {
        let mut room = height;
        let mut number = row;
        loop {
            let height = self.height_at(setting, number);
            if height >= room {
                return number as f64 + f64::from((height - room) / height);
            }
            if number == 0 {
                return 0.0;
            }
            room -= height;
            number -= 1;
        }
    }

    /// Scrolls until `row` is in sight.
    fn show_row(&mut self, setting: &mut Setting, row: u64, height: f32) {
        if !self.nested.any() || (row as f64) < self.scroll.top {
            self.scroll.show_row(row, f64::from(height / ROW));
        } else {
            let top = self.top_for_last(setting, row, height).min(row as f64);
            self.scroll.top = self.scroll.top.max(top);
        }
    }

    /// Scrolls down by a distance, or up if it is negative, over rows of
    /// different heights.
    fn roll(&mut self, setting: &mut Setting, distance: f32, rows: u64) {
        let mut rest = f64::from(distance.abs());
        while rest > 0.0 {
            let top = self.scroll.top;
            let number = if distance > 0.0 {
                top.floor()
            } else {
                top.ceil() - 1.0
            };
            if number < 0.0 || number >= rows as f64 {
                break;
            }
            let height = f64::from(self.height_at(setting, number as u64));
            // What is left of this row in that direction.
            let part = if distance > 0.0 {
                number + 1.0 - top
            } else {
                top - number
            };
            let step = part.min(rest / height);
            self.scroll.top += if distance > 0.0 { step } else { -step };
            if step < part {
                break;
            }
            // Exactly at the edge, whatever was rounded.
            self.scroll.top = self.scroll.top.round();
            rest -= part * height;
        }
    }

    /// Returns the element that was opened, if any.
    pub fn show(&mut self, ui: &mut Ui, mut setting: Setting) -> Option<Place> {
        self.read_added(&setting);
        if self.nested.set_all(setting.nested) {
            self.inside = None;
            self.narrow();
        }
        let all = ui.available_rect_before_wrap();
        let id = ui.scope_id().with("table");
        let added: usize = self.added.iter().map(|a| a.rows.len()).sum();
        // Asked first: rows may still be added until it is true.
        let done = setting.table.index.done();
        let in_file = setting.table.index.rows();
        let rows = if in_file == 0 { 0 } else { in_file + added as u64 };
        let digits = grouped(rows.max(1)).len().max(4);
        let gutter = digits as f32 * 7.5 + 2.0 * PAD;
        let body = Rect::from_min_max(
            pos2(all.left() + gutter, all.top() + HEADER),
            pos2(all.right() - BAR, all.bottom() - BAR),
        );
        if body.width() < 20.0 || body.height() < ROW {
            return None;
        }
        let in_view = f64::from(body.height() / ROW);
        let keys = setting.keys && self.editing.is_none();

        if let Some((top, selected)) = self.kept
            && (setting.table.index.done() || rows as f64 > top.max(selected as f64) + in_view)
        {
            self.kept = None;
            self.scroll.top = top;
            self.selected.0 = selected;
        }

        if let Some(offset) = self.find {
            if let Some(row) = setting.table.row_at(offset) {
                self.find = None;
                self.go_to(self.on_screen(row));
            } else if setting.table.index.done() {
                self.find = None;
            }
        }

        let response = ui.interact(body, id, Sense::click());
        // A box that was pressed, where it was drawn last.
        let pressed = response.interact_pointer_pos().and_then(|at| {
            let pressed = self.marks.boxes.iter().find(|(rect, _)| rect.contains(at));
            pressed.map(|(_, spot)| spot.clone())
        });
        if response.clicked()
            && let Some(spot) = &pressed
        {
            self.toggle(spot.clone());
        }
        if !self.nested.any() {
            self.scroll.wheel(ui, &response, ROW);
        } else if response.contains_pointer() {
            let distance = -ui.input(|i| i.smooth_scroll_delta().y);
            self.roll(&mut setting, distance, rows);
        }
        if response.contains_pointer() {
            self.left -= ui.input(|i| i.smooth_scroll_delta().x);
        }
        // Within an inner table first.
        let mut moved = false;
        if keys && let Some(inside) = self.inside.clone() {
            let (x, y, escape) = ui.input(|i| {
                let times = |key| i.num_presses(key) as i32;
                (
                    times(Key::ArrowRight) - times(Key::ArrowLeft),
                    times(Key::ArrowDown) - times(Key::ArrowUp),
                    i.key_pressed(Key::Escape),
                )
            });
            if escape {
                self.inside = None;
            } else if (x, y) != (0, 0) {
                moved = self.step(&mut setting, &inside, (x, y), body, rows);
                if !moved {
                    // Up and to the left, the cell around it comes first.
                    self.inside = None;
                    moved = x < 0 || y < 0;
                }
            }
        }
        if keys && rows > 0 && !moved {
            let page = if self.nested.any() { self.in_sight } else { in_view };
            let row = row_after_keys(ui, self.selected.0, rows, page);
            let (right, left) =
                ui.input(|i| (i.num_presses(Key::ArrowRight), i.num_presses(Key::ArrowLeft)));
            self.select(&mut setting, row, right, left, body);
        }
        // How many rows are in sight at the end of the table.
        let in_view = if self.nested.any() && done && rows > 0 {
            rows as f64 - self.top_for_last(&mut setting, rows - 1, body.height())
        } else {
            in_view
        };
        self.scroll.limit(rows, in_view);

        let first = self.scroll.top as u64;
        let most = (body.height() / ROW).ceil() as u64;
        let last = (first + most + 1).min(rows);
        let mut seen: Vec<Seen> = (first..last)
            .filter_map(|n| self.seen(setting.table, n))
            .collect();
        self.learn(&seen, done || last < rows);
        let mut spread: Vec<Spread> = Vec::with_capacity(seen.len());
        for seen in &seen {
            let height = self.height_of(&mut setting, seen);
            let top = match spread.last() {
                Some(before) => before.top + before.height,
                None => {
                    let above = (self.scroll.top - seen.number as f64) * f64::from(height);
                    body.top() - above as f32
                }
            };
            if top >= body.bottom() {
                break;
            }
            spread.push(Spread {
                number: seen.number,
                top,
                height,
            });
        }
        seen.truncate(spread.len());
        let whole = |s: &&Spread| s.top >= body.top() && s.top + s.height <= body.bottom();
        self.in_sight = spread.iter().filter(whole).count() as f64;
        if self.find.is_none()
            && let Some(name) = self.find_column.take()
            && let Some(&column) = self.by_name.get(&name)
        {
            self.selected.1 = column;
            self.show_column(column, body.width());
        }

        let width: f32 = self.columns.iter().map(|c| c.width).sum();
        self.left = self.left.min(width - body.width()).max(0.0);
        // The left edge of every column.
        let mut edge = body.left() - self.left;
        let mut edges = Vec::with_capacity(self.columns.len());
        for column in &self.columns {
            edges.push(edge);
            edge += column.width;
        }

        // Clicks.
        let under = response
            .interact_pointer_pos()
            .or_else(|| response.hover_pos())
            .and_then(|at| {
                let row = spread.iter().find(|s| at.y < s.top + s.height)?;
                let column = edges.iter().rposition(|&x| x <= at.x)?;
                (at.x < edge).then_some((row.number, column))
            });
        if let Some(under) = under
            && (response.secondary_clicked() || response.clicked() && pressed.is_none())
        {
            self.commit(setting.edits, setting.table.encoding());
            self.selected = under;
            self.inside = response.interact_pointer_pos().and_then(|at| {
                let mut cells = self.marks.cells.iter();
                let mark = cells.find(|m| m.around == under && m.rect.contains(at))?;
                Some(Arc::clone(&mark.target))
            });
        }

        // The selected cell.
        let mut open = None;
        let mut command = self.command.take();
        let selected = seen.iter().find(|s| s.number == self.selected.0).cloned();
        // A menu may ask for a row that was scrolled out of sight.
        let selected = match selected {
            None if command.is_some() && self.selected.0 < rows => {
                self.show_row(&mut setting, self.selected.0, body.height());
                self.seen(setting.table, self.selected.0)
            }
            selected => selected,
        };
        if let Some(seen) = &selected {
            let column = self.selected.1;
            let name = self.columns[column].name.clone();
            let inside = self.inside.clone();
            let place = match inside {
                Some(_) => None,
                None => self.place(seen.row(), column),
            };
            let shown = if let Some(target) = &inside {
                target.text(setting.edits)
            } else if column == 0 {
                seen.row().name.clone()
            } else {
                seen.text(setting.edits, &name).unwrap_or_default()
            };
            let enter = keys && ui.input(|i| i.key_pressed(Key::Enter));
            let twice = response.double_clicked() && pressed.is_none();
            if (twice && under == Some(self.selected)) || enter {
                match &place {
                    Some(place) => open = Some(place.clone()),
                    None => command = Some(Command::Edit),
                }
            }
            // Space opens or closes elements in place.
            if keys
                && inside.is_none()
                && seen.has_place()
                && let Some(cell) = seen.cell(&name)
                && nested::count_of(&cell.value).is_some()
            {
                let is_space = |event: &Event| matches!(event, Event::Text(text) if text == " ");
                let space = ui.input_mut(|i| {
                    let space = i.events.iter().any(is_space);
                    i.events.retain(|event| !is_space(event));
                    space
                });
                if space {
                    self.toggle((seen.row().offset, name.clone()));
                    ui.ctx().request_repaint();
                }
            }
            if keys {
                self.keys(ui, &mut setting, seen, &shown, &mut command);
            }
            let deleted = seen.deleted(setting.edits);
            response.context_menu(|ui| {
                let item = |ui: &mut Ui, enabled: bool, text: &str| {
                    let clicked = ui.add_enabled(enabled, egui::Button::new(text)).clicked();
                    if clicked {
                        ui.close();
                    }
                    clicked
                };
                if item(ui, true, "Copy value") {
                    ui.ctx().copy_text(shown.clone());
                }
                if item(ui, place.is_some(), "Open as table") {
                    open = place.clone();
                }
                ui.separator();
                if item(ui, place.is_none() && !deleted, "Edit value") {
                    command = Some(Command::Edit);
                }
                if item(ui, place.is_none() && !deleted, "Edit value in a window…") {
                    command = Some(Command::EditLarge);
                }
                ui.separator();
                if item(ui, true, "Insert row below") {
                    command = Some(Command::InsertRow);
                }
                if item(ui, !deleted, "Duplicate row") {
                    command = Some(Command::DuplicateRow);
                }
                let word = if deleted { "Bring row back" } else { "Delete row" };
                if item(ui, true, word) {
                    command = Some(Command::DeleteRow);
                }
            });
            if let Some(command) = command {
                self.run(command, &mut setting, seen);
                ui.ctx().request_repaint();
            }
            if open.is_some() && matches!(seen.source, Source::Added(..)) {
                open = None;
                self.notice = Some("Save the file first to open an element of a new row.".into());
            }
        }

        self.marks = self.paint_rows(ui, &setting, (&seen, &spread), (all, body), &edges);
        if let Some(inside) = &self.inside {
            if let Some(mark) = self.marks.find(inside) {
                let stroke = ui.visuals().selection.stroke;
                ui.painter_at(body)
                    .rect_stroke(mark.rect, 0.0, stroke, StrokeKind::Inside);
                // As it was read last.
                self.inside = Some(Arc::clone(&mark.target));
            }
        } else if let Some(&x) = edges.get(self.selected.1)
            && let Some(row) = spread.iter().find(|s| s.number == self.selected.0)
        {
            let size = vec2(self.columns[self.selected.1].width, row.height);
            let cell = Rect::from_min_size(pos2(x, row.top), size);
            let stroke = ui.visuals().selection.stroke;
            ui.painter_at(body)
                .rect_stroke(cell, 0.0, stroke, StrokeKind::Inside);
        }
        self.show_editor(ui, &mut setting, body, (rows, &spread), &edges);

        // Column names, with an edge to drag.
        let visuals = ui.visuals().clone();
        let line = line_of(ui);
        let header = Rect::from_min_max(all.min, pos2(all.right(), body.top()));
        ui.painter()
            .rect_filled(header, 0.0, visuals.widgets.noninteractive.bg_fill);
        ui.painter().hline(header.x_range(), header.bottom(), line);
        let head = Rect::from_min_max(pos2(body.left(), all.top()), pos2(body.right(), body.top()));
        let painter = ui.painter_at(head);
        for (n, &x) in edges.iter().enumerate() {
            let column = &mut self.columns[n];
            let rect = Rect::from_min_size(pos2(x, head.top()), vec2(column.width, HEADER));
            if rect.right() < head.left() || rect.left() > head.right() {
                continue;
            }
            text(&painter, rect, column.name.clone(), visuals.strong_text_color());
            painter.vline(rect.right(), head.y_range(), line);
            let grip = Rect::from_min_max(
                pos2(rect.right() - 4.0, head.top()),
                pos2(rect.right() + 4.0, head.bottom()),
            )
            .intersect(head);
            if grip.is_positive() {
                let drag = ui
                    .interact(grip, id.with(("column", n)), Sense::drag())
                    .on_hover_cursor(CursorIcon::ResizeHorizontal);
                if drag.dragged() {
                    column.width = (column.width + drag.drag_delta().x).clamp(30.0, 2000.0);
                    column.before = None;
                }
            }
        }

        // Scroll bars.
        let track = Rect::from_min_max(
            pos2(body.right(), body.top()),
            pos2(all.right(), body.bottom()),
        );
        self.scroll.bar(ui, track, rows, in_view);
        let track = Rect::from_min_max(
            pos2(body.left(), body.bottom()),
            pos2(body.right(), all.bottom()),
        );
        if width > body.width() {
            let part = track.width() / width;
            let drag = ui.interact(track, id.with("columns scroll bar"), Sense::drag());
            self.left += drag.drag_delta().x / part;
            self.left = self.left.clamp(0.0, width - body.width());
            let handle = Rect::from_min_max(
                pos2(track.left() + self.left * part, track.top() + 2.0),
                pos2(
                    track.left() + (self.left + body.width()) * part,
                    track.bottom() - 2.0,
                ),
            );
            scroll::paint(ui, track, handle, &drag);
        }
        open
    }

    /// Moves the selection to `row`, and by some columns.
    fn select(&mut self, setting: &mut Setting, row: u64, right: usize, left: usize, body: Rect) {
        let column = (self.selected.1 + right).min(self.columns.len() - 1);
        let column = column.saturating_sub(left);
        if (row, column) != self.selected {
            self.inside = None;
            self.selected = (row, column);
            self.notice = None;
            self.show_row(setting, row, body.height());
            self.show_column(column, body.width());
        }
    }

    /// Goes from a value in an inner table to the one beside it. Returns false
    /// if there is none.
    fn step(
        &mut self,
        setting: &mut Setting,
        from: &Target,
        direction: (i32, i32),
        body: Rect,
        rows: u64,
    ) -> bool {
        let Some(mark) = self.marks.beside(from, direction) else {
            return false;
        };
        let rect = mark.rect;
        self.inside = Some(Arc::clone(&mark.target));
        self.notice = None;
        // Keeps the value after it in sight, for the next step.
        let below = rect.bottom() + rect.height() - body.bottom();
        let above = body.top() - rect.top() + rect.height();
        if below > 0.0 && direction.1 > 0 {
            self.roll(setting, below, rows);
        } else if above > 0.0 && direction.1 < 0 {
            self.roll(setting, -above, rows);
        }
        true
    }

    /// Keys that act on the selected cell.
    fn keys(
        &mut self,
        ui: &Ui,
        setting: &mut Setting,
        seen: &Seen,
        shown: &str,
        command: &mut Option<Command>,
    ) {
        let at = self.at(seen);
        let encoding = setting.table.encoding();
        for event in ui.input(|i| i.events.clone()) {
            match event {
                Event::Copy => ui.ctx().copy_text(shown.to_owned()),
                Event::Cut => {
                    ui.ctx().copy_text(shown.to_owned());
                    self.set(setting.edits, encoding, &at, "");
                }
                Event::Paste(text) => {
                    // Copied cells and lines often end with a line break.
                    let text = text.trim_end_matches(['\r', '\n']).replace("\r\n", "\n");
                    self.set(setting.edits, encoding, &at, &text);
                }
                // Typing starts a new value.
                Event::Text(typed) => match &mut self.editing {
                    Some(editing) => editing.text.push_str(&typed),
                    None => self.edit(setting.edits, at.clone(), Some(typed), false),
                },
                Event::Key {
                    key: Key::Delete,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if modifiers.command {
                        *command = Some(Command::DeleteRow);
                    } else {
                        self.set(setting.edits, encoding, &at, "");
                    }
                }
                Event::Key {
                    key: Key::F2,
                    pressed: true,
                    ..
                } => *command = Some(Command::Edit),
                _ => {}
            }
        }
    }

    fn paint_rows(
        &self,
        ui: &Ui,
        setting: &Setting,
        (seen, spread): (&[Seen], &[Spread]),
        (all, body): (Rect, Rect),
        edges: &[f32],
    ) -> Marks {
        let mut marks = Marks::default();
        let edits = &*setting.edits;
        let visuals = ui.visuals();
        let painter = ui.painter_at(body);
        let margin = ui.painter_at(Rect::from_min_max(
            pos2(all.left(), body.top()),
            pos2(body.left(), body.bottom()),
        ));
        for (seen, spread) in seen.iter().zip(spread) {
            let row = seen.row();
            let (y, bottom) = (spread.top, spread.top + spread.height);
            let across = Rect::from_min_max(pos2(body.left(), y), pos2(body.right(), bottom));
            let added = matches!(seen.source, Source::Added(..));
            let deleted = seen.deleted(edits);
            if deleted {
                painter.rect_filled(across, 0.0, REMOVED.gamma_multiply(0.18));
            } else if added {
                painter.rect_filled(across, 0.0, ADDED.gamma_multiply(0.18));
            } else if seen.number % 2 == 1 {
                painter.rect_filled(across, 0.0, visuals.faint_bg_color);
            }
            if seen.number == self.selected.0 {
                painter.rect_filled(across, 0.0, visuals.selection.bg_fill.gamma_multiply(0.35));
            }
            margin.text(
                pos2(body.left() - PAD, y + ROW / 2.0),
                Align2::RIGHT_CENTER,
                grouped(seen.number + 1),
                FontId::proportional(12.0),
                visuals.weak_text_color(),
            );
            let rect_of = |column: usize| {
                Rect::from_min_size(pos2(edges[column], y), vec2(self.columns[column].width, ROW))
            };
            let in_sight =
                |rect: &Rect| rect.right() > body.left() && rect.left() < body.right();
            let mark = if row.partial { " (in part)" } else { "" };
            let name = format!("{}{mark}", row.name);
            text(&painter, rect_of(0), name, visuals.weak_text_color());
            for (n, column) in self.columns.iter().enumerate().skip(1) {
                let rect = rect_of(n);
                if !in_sight(&rect) {
                    continue;
                }
                if let Some(value) = seen.changed(edits, &column.name) {
                    painter.rect_filled(rect, 0.0, CHANGED.gamma_multiply(0.25));
                    text(&painter, rect, shorten(value), visuals.text_color());
                    continue;
                }
                let Some(cell) = seen.cell(&column.name) else {
                    continue;
                };
                if let Value::Text(value) = &cell.value {
                    text(&painter, rect, shorten(value), visuals.text_color());
                } else if let Some(label) = nested::count_of(&cell.value) {
                    let inner = self.nested.get(row, cell).filter(|_| seen.has_place());
                    let spot = seen.has_place().then(|| (row.offset, cell.column.clone()));
                    let open = inner.is_some();
                    nested::paint_box(
                        &painter,
                        visuals,
                        rect,
                        &label,
                        open,
                        spot.as_ref(),
                        &mut marks,
                    );
                    if let Some(inner) = inner {
                        let mut room = rect;
                        room.max.y = bottom;
                        let painter = painter.with_clip_rect(room.intersect(body));
                        marks.around = (seen.number, n);
                        inner.paint(&painter, visuals, nested::start_in(rect), &mut marks);
                    }
                }
            }
            if spread.height > ROW {
                painter.hline(body.x_range(), bottom, line_of(ui));
            }
            if deleted {
                painter.hline(body.x_range(), y + ROW / 2.0, Stroke::new(1.0, REMOVED));
            }
        }
        for (x, column) in edges.iter().zip(&self.columns) {
            painter.vline(x + column.width, body.y_range(), line_of(ui));
        }
        marks
    }

    /// The text field over a cell, or the window for long text.
    fn show_editor(
        &mut self,
        ui: &mut Ui,
        setting: &mut Setting,
        body: Rect,
        (rows, spread): (u64, &[Spread]),
        edges: &[f32],
    ) {
        let encoding = setting.table.encoding();
        let Some(editing) = &mut self.editing else {
            return;
        };
        if editing.large {
            let title = match &editing.at {
                At::Cell(_, column) => self.columns[*column].name.clone(),
                At::Inner(target) => target.column.clone(),
            };
            let shown = egui::Modal::new(egui::Id::unique("edit value")).show(ui.ctx(), |ui| {
                ui.set_width(560.0);
                ui.heading(title);
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(360.0)
                    .show(ui, |ui| {
                        let edit = egui::TextEdit::multiline(&mut editing.text)
                            .desired_width(f32::INFINITY)
                            .desired_rows(12);
                        let edit = field::show(ui, edit);
                        if !editing.focused {
                            edit.request_focus();
                            editing.focused = true;
                        }
                    });
                ui.add_space(6.0);
                ui.horizontal(|ui| (ui.button("OK").clicked(), ui.button("Cancel").clicked()))
                    .inner
            });
            let (ok, cancel) = shown.inner;
            // A click beside the window takes the text over, as in a cell. The
            // first one only closes the menu of the text, if it is open.
            let beside = shown.backdrop_response.clicked();
            if ok || beside && !shown.any_popup_open {
                self.commit(setting.edits, encoding);
            } else if cancel || !beside && shown.should_close() {
                self.editing = None;
            }
            return;
        }
        let rect = match &editing.at {
            At::Cell(seen, column) => {
                let row = spread.iter().find(|s| s.number == seen.number);
                let size = vec2(self.columns[*column].width.max(120.0), ROW);
                row.map(|row| Rect::from_min_size(pos2(edges[*column], row.top), size))
            }
            At::Inner(target) => self.marks.find(target).map(|mark| {
                let size = vec2(mark.rect.width().max(120.0), mark.rect.height());
                Rect::from_min_size(mark.rect.min, size)
            }),
        };
        if rect.is_none() && !editing.focused {
            // A row was scrolled to just now, and is shown the next time.
            editing.large = matches!(editing.at, At::Inner(_));
            ui.ctx().request_repaint();
            return;
        }
        let rect = rect.unwrap_or(Rect::NOTHING);
        if !body.intersects(rect) {
            // It was scrolled away.
            self.commit(setting.edits, encoding);
            return;
        }
        let edit = egui::TextEdit::singleline(&mut editing.text)
            .id(egui::Id::unique("edit cell"))
            .font(FontId::proportional(13.0))
            .margin(egui::Margin::symmetric(PAD as i8, 2));
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        inner.set_clip_rect(body.intersect(ui.clip_rect()));
        let field = inner.add_sized(rect.size(), |ui: &mut Ui| field::show(ui, edit));
        if !editing.focused {
            field.request_focus();
            editing.focused = true;
            return;
        }
        if field.lost_focus() {
            let (escape, enter, tab, shift) = ui.input(|i| {
                (
                    i.key_pressed(Key::Escape),
                    i.key_pressed(Key::Enter),
                    i.key_pressed(Key::Tab),
                    i.modifiers.shift,
                )
            });
            if escape {
                self.editing = None;
                return;
            }
            self.commit(setting.edits, encoding);
            if let Some(inside) = self.inside.clone() {
                let sideways = i32::from(tab) * if shift { -1 } else { 1 };
                let direction = (sideways, i32::from(enter));
                if direction != (0, 0) {
                    let notice = self.notice.take();
                    self.step(setting, &inside, direction, body, rows);
                    self.notice = notice;
                }
                if tab {
                    ui.memory_mut(|m| m.stop_text_input());
                }
                return;
            }
            // Enter goes on to the next row, and Tab to the next column.
            let row = (self.selected.0 + u64::from(enter)).min(rows.saturating_sub(1));
            let (right, left) = (usize::from(tab && !shift), usize::from(tab && shift));
            let notice = self.notice.take();
            self.select(setting, row, right, left, body);
            self.notice = notice;
            if tab {
                // egui moved on to another widget, which must not keep the keys.
                ui.memory_mut(|m| m.stop_text_input());
            }
        }
    }

    fn show_column(&mut self, column: usize, in_view: f32) {
        let start: f32 = self.columns[..column].iter().map(|c| c.width).sum();
        let end = start + self.columns[column].width;
        if start < self.left {
            self.left = start;
        } else if end > self.left + in_view {
            self.left = (end - in_view).min(start);
        }
    }
}

fn line_of(ui: &Ui) -> Stroke {
    let visuals = ui.visuals();
    let color = visuals.faint_bg_color;
    Stroke::new(1.0, color.lerp_to_gamma(visuals.text_color(), 0.12))
}
