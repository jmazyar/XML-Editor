//! Keeps the changes to a file apart from it, until they are saved.
//!
//! Every change replaces a small range of the original file, so the file itself
//! stays as it is, and its index stays right. What is in the file and what was
//! changed only come together on screen, and when the file is written.

use crate::rows::{Cell, Encoding, Row, Slot, Value, encode, is_own, parse};
use crate::save::copy;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::sync::Arc;

/// Where a change is. What is added at a place goes before what is replaced
/// there.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    at: u64,
    replaces: bool,
    /// The column, for values that are added.
    column: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    Value {
        end: u64,
        bytes: Vec<u8>,
        text: String,
    },
    /// A row, with the space after it.
    Deleted { end: u64 },
    Added(Added),
}

/// Rows that were added after a row of the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Added {
    /// The position of the table they are in, and the number of the row before.
    pub table: u64,
    pub after: u64,
    /// The space between two rows.
    gap: Vec<u8>,
    /// Shared with the steps for undoing.
    pub rows: Vec<Arc<Vec<u8>>>,
}

/// What was at a place before, or after, a step.
struct Step {
    key: Key,
    change: Option<Change>,
}

#[derive(Default)]
pub struct Edits {
    changes: BTreeMap<Key, Change>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// Counts up with every change, for noticing them.
    pub revision: u64,
}

pub type Refused = &'static str;

const NOT_SIMPLE: Refused = "This value has more than text in it. Open it as a table to edit it.";
const PARTIAL: Refused = "This row is too large to be changed as a whole.";

/// A change to a range of bytes.
struct Patch {
    key: Key,
    end: u64,
    bytes: Vec<u8>,
}

/// How to give a value to a cell. `cell` is None if the row lacks the column.
fn patch(
    encoding: Encoding,
    row: &Row,
    cell: Option<&Cell>,
    column: &str,
    text: &str,
) -> Result<Patch, Refused> {
    let replace = |start: u64, end: u64, markup: String| Patch {
        key: Key {
            at: start,
            replaces: true,
            column: String::new(),
        },
        end,
        bytes: encode(encoding, &markup),
    };
    let add = |at: u64, markup: String| Patch {
        key: Key {
            at,
            replaces: false,
            column: column.to_owned(),
        },
        end: at,
        bytes: encode(encoding, &markup),
    };
    let slot = match cell {
        Some(cell) => Some(cell.slot.ok_or(NOT_SIMPLE)?),
        None if column == "#text" => Some(row.text.ok_or(NOT_SIMPLE)?),
        None => None,
    };
    let old = text_of(cell.filter(|cell| cell.references)).unwrap_or("");
    let written = |attribute| escape_like(text, attribute, old);
    match slot {
        Some(Slot::Text { start, end }) => Ok(replace(start, end, written(false))),
        Some(Slot::Attribute { start, end }) => Ok(replace(start, end, written(true))),
        Some(Slot::Empty { at }) => {
            let name = if column == "#text" { &row.name } else { column };
            let markup = if text.is_empty() {
                "/>".to_owned()
            } else {
                format!(">{}</{name}>", escape(text, false))
            };
            Ok(replace(at, at + 2, markup))
        }
        None if row.partial => Err(PARTIAL),
        None => {
            if let Some(name) = column.strip_prefix('@') {
                let markup = format!(" {name}=\"{}\"", escape(text, true));
                Ok(add(row.name_end, markup))
            } else if column.contains("/@") {
                Err("This row does not have that element, or not with this attribute.")
            } else if let Some(at) = row.content_end {
                let markup = format!("<{column}>{}</{column}>", escape(text, false));
                Ok(add(at, markup))
            } else {
                Err("This row has no content to add an element to.")
            }
        }
    }
}

pub(crate) fn escape(text: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attribute => out.push_str("&quot;"),
            '\'' if attribute => out.push_str("&apos;"),
            // Plain ones would be read back as spaces.
            '\n' if attribute => out.push_str("&#10;"),
            '\t' if attribute => out.push_str("&#9;"),
            // A line end of Windows, which XML reads as a plain one.
            '\r' if !attribute && chars.peek() == Some(&'\n') => out.push(c),
            '\r' => out.push_str("&#13;"),
            '\n' | '\t' => out.push(c),
            // XML has no place for these.
            '\0'..='\x1F' | '\u{FFFE}' | '\u{FFFF}' => {}
            _ => out.push(c),
        }
    }
    out
}

/// The same, but references in `old` that only a DTD explains stay references.
pub(crate) fn escape_like(text: &str, attribute: bool, old: &str) -> String {
    let mut out = escape(text, attribute);
    for part in old.split('&').skip(1) {
        if let Some((name, _)) = part.split_once(';')
            && is_own(name.as_bytes())
        {
            out = out.replace(&format!("&amp;{name};"), &format!("&{name};"));
        }
    }
    out
}

fn text_of(cell: Option<&Cell>) -> Option<&str> {
    match cell.map(|c| &c.value) {
        Some(Value::Text(text)) => Some(text),
        _ => None,
    }
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    fn set(&mut self, key: Key, change: Option<Change>) {
        if self.changes.get(&key) == change.as_ref() {
            return;
        }
        let before = self.put(key.clone(), change);
        self.undo.push(Step {
            key,
            change: before,
        });
        self.redo.clear();
    }

    fn put(&mut self, key: Key, change: Option<Change>) -> Option<Change> {
        self.revision += 1;
        match change {
            Some(change) => self.changes.insert(key, change),
            None => self.changes.remove(&key),
        }
    }

    pub fn undo(&mut self) {
        if let Some(Step { key, change }) = self.undo.pop() {
            let after = self.put(key.clone(), change);
            self.redo.push(Step { key, change: after });
        }
    }

    pub fn redo(&mut self) {
        if let Some(Step { key, change }) = self.redo.pop() {
            let before = self.put(key.clone(), change);
            self.undo.push(Step {
                key,
                change: before,
            });
        }
    }

    /// The new value of a cell of the file, if it was changed.
    pub fn value(&self, row: &Row, cell: Option<&Cell>, column: &str) -> Option<&str> {
        if self.changes.is_empty() {
            return None;
        }
        let slot = match cell {
            Some(cell) => Some(cell.slot?),
            None if column == "#text" => Some(row.text?),
            None => None,
        };
        let (at, replaces) = match slot {
            Some(Slot::Text { start, .. } | Slot::Attribute { start, .. }) => (start, true),
            Some(Slot::Empty { at }) => (at, true),
            None if column.starts_with('@') => (row.name_end, false),
            None => (row.content_end?, false),
        };
        let column = if replaces { "" } else { column };
        let key = Key {
            at,
            replaces,
            column: column.to_owned(),
        };
        match self.changes.get(&key) {
            Some(Change::Value { text, .. }) => Some(text),
            _ => None,
        }
    }

    /// Changes a cell of a row of the file.
    pub fn set_value(
        &mut self,
        encoding: Encoding,
        row: &Row,
        cell: Option<&Cell>,
        column: &str,
        text: &str,
    ) -> Result<(), Refused> {
        let Patch { key, end, bytes } = patch(encoding, row, cell, column, text)?;
        // As it was in the file, or empty where there was nothing.
        let same = text_of(cell).unwrap_or("") == text;
        let change = (!same).then(|| Change::Value {
            end,
            bytes,
            text: text.to_owned(),
        });
        self.set(key, change);
        Ok(())
    }

    /// Whether [`Self::set_value`] can change a cell.
    pub fn check(row: &Row, cell: Option<&Cell>, column: &str) -> Result<(), Refused> {
        patch(Encoding::Utf8, row, cell, column, "x").map(|_| ())
    }

    fn row_key(row: &Row) -> Key {
        Key {
            at: row.offset,
            replaces: true,
            column: String::new(),
        }
    }

    pub fn is_deleted(&self, row: &Row) -> bool {
        !self.changes.is_empty()
            && matches!(
                self.changes.get(&Self::row_key(row)),
                Some(Change::Deleted { .. })
            )
    }

    /// Deletes a row of the file, or brings it back.
    pub fn toggle_deleted(&mut self, row: &Row) -> Result<(), Refused> {
        let end = row.end.ok_or(PARTIAL)?;
        let change = (!self.is_deleted(row)).then_some(Change::Deleted { end });
        self.set(Self::row_key(row), change);
        Ok(())
    }

    /// Where rows were added to a table, in order.
    pub fn added(&self, table: u64) -> Vec<(Key, &Added)> {
        let all = self.changes.iter().filter_map(|(key, change)| match change {
            Change::Added(added) if added.table == table => Some((key.clone(), added)),
            _ => None,
        });
        all.collect()
    }

    /// Adds a row after row `number` of the file. `file` is the original.
    pub fn add_row(
        &mut self,
        file: &mut File,
        table: u64,
        number: u64,
        row: &Row,
        xml: Vec<u8>,
    ) -> io::Result<()> {
        let refused = || io::Error::other(PARTIAL);
        let at = row.end.ok_or_else(refused)?;
        let key = Key {
            at,
            replaces: false,
            column: String::new(),
        };
        let mut added = match self.changes.get(&key) {
            Some(Change::Added(added)) => added.clone(),
            _ => {
                let mut gap = b"\n".to_vec();
                // Of a very large row, only the end of the space is known.
                if let Some(close) = row.close {
                    gap = vec![0; (at - close) as usize];
                    file.seek(SeekFrom::Start(close))?;
                    file.read_exact(&mut gap)?;
                }
                Added {
                    table,
                    after: number,
                    gap,
                    rows: Vec::new(),
                }
            }
        };
        added.rows.insert(0, Arc::new(xml));
        self.set(key, Some(Change::Added(added)));
        Ok(())
    }

    /// Changes the list of added rows at `key`.
    fn change_added(&mut self, key: &Key, change: impl FnOnce(&mut Vec<Arc<Vec<u8>>>)) {
        let Some(Change::Added(added)) = self.changes.get(key) else {
            return;
        };
        let mut added = added.clone();
        change(&mut added.rows);
        let change = (!added.rows.is_empty()).then_some(Change::Added(added));
        self.set(key.clone(), change);
    }

    pub fn added_row(&self, key: &Key, number: usize) -> Option<Vec<u8>> {
        match self.changes.get(key) {
            Some(Change::Added(added)) => added.rows.get(number).map(|row| row.to_vec()),
            _ => None,
        }
    }

    /// Adds a row after an added one.
    pub fn copy_added(&mut self, key: &Key, number: usize, xml: Vec<u8>) {
        self.change_added(key, |rows| {
            rows.insert((number + 1).min(rows.len()), Arc::new(xml));
        });
    }

    pub fn remove_added(&mut self, key: &Key, number: usize) {
        self.change_added(key, |rows| {
            if number < rows.len() {
                rows.remove(number);
            }
        });
    }

    /// Changes a cell of an added row.
    pub fn set_added_value(
        &mut self,
        encoding: Encoding,
        (key, number): (&Key, usize),
        column: &str,
        text: &str,
    ) -> Result<(), Refused> {
        let Some(Change::Added(added)) = self.changes.get(key) else {
            return Ok(());
        };
        // It may be gone after an undo.
        let row = added.rows.get(number);
        let Some(row) = row.and_then(|xml| parse(encoding, 0, xml).pop()) else {
            return Err("This row is not there any more.");
        };
        let cell = row.cells.iter().find(|c| c.column == column);
        if text_of(cell).unwrap_or("") == text {
            return Ok(());
        }
        let patch = patch(encoding, &row, cell, column, text)?;
        self.change_added(key, |rows| {
            let range = patch.key.at as usize..patch.end as usize;
            drop(Arc::make_mut(&mut rows[number]).splice(range, patch.bytes));
        });
        Ok(())
    }

    /// A part of the file with its changes, such as one row for a copy of it.
    pub fn read(&self, file: &mut File, from: u64, to: u64) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        // What was added right at `from` belongs to the row before.
        let changes = self
            .effective(from, to)
            .filter(|&(at, _, change)| at > from || !matches!(change, Change::Added(_)));
        apply(changes, file, from..to, &mut out, &mut |_| true)?;
        Ok(out)
    }

    /// The changes that count, in order. Those in deleted rows do not.
    fn effective(&self, from: u64, to: u64) -> impl Iterator<Item = (u64, u64, &Change)> {
        let mut passed = from;
        let first = Key {
            at: from,
            replaces: false,
            column: String::new(),
        };
        let inside = self.changes.range(first..);
        let inside = inside.take_while(move |(key, _)| key.at < to);
        inside.filter_map(move |(key, change)| {
            if key.at < passed {
                return None;
            }
            let end = match change {
                Change::Value { end, .. } | Change::Deleted { end } => *end,
                Change::Added(_) => key.at,
            };
            passed = end;
            Some((key.at, end, change))
        })
    }

    /// Writes the file, which is `len` long, with its changes. `progress` gets
    /// the position in the file, and stops the work by returning false. Returns
    /// how much was written.
    pub fn write(
        &self,
        file: &mut File,
        len: u64,
        out: &mut dyn Write,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<u64> {
        // In a file that is cut off, rows may be added at its very end.
        apply(self.effective(0, u64::MAX), file, 0..len, out, progress)
    }

    /// Where a position of the file is after saving, or None if it is deleted.
    pub fn moved(&self, position: u64) -> Option<u64> {
        let mut moved = position;
        for (start, end, change) in self.effective(0, u64::MAX) {
            if start > position {
                break;
            }
            // An element that starts here moves behind what is added here.
            let added = match change {
                Change::Value { bytes, .. } => bytes.len(),
                Change::Deleted { .. } if position < end => return None,
                Change::Deleted { .. } => 0,
                Change::Added(added) => added.rows.iter().map(|r| r.len() + added.gap.len()).sum(),
            };
            if end <= position {
                moved = moved + added as u64 - (end - start);
            }
        }
        Some(moved)
    }
}

/// Writes a part of the file with `changes`, which are in order.
fn apply<'a>(
    changes: impl Iterator<Item = (u64, u64, &'a Change)>,
    file: &mut File,
    part: Range<u64>,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<u64> {
    let mut written = 0;
    let mut at = part.start;
    for (start, end, change) in changes {
        written += copy(file, at..start, out, progress)?;
        let mut add = |bytes: &[u8]| {
            written += bytes.len() as u64;
            out.write_all(bytes)
        };
        match change {
            Change::Value { bytes, .. } => add(bytes)?,
            Change::Deleted { .. } => {}
            Change::Added(added) => {
                for row in &added.rows {
                    add(row)?;
                    add(&added.gap)?;
                }
            }
        }
        at = end;
    }
    written += copy(file, at..part.end, out, progress)?;
    Ok(written)
}

impl Clone for Edits {
    /// Without the steps for undoing: only a copy to save needs this.
    fn clone(&self) -> Self {
        Self {
            changes: self.changes.clone(),
            revision: self.revision,
            ..Self::default()
        }
    }
}

/// A row of its own, from `xml`, with a value in a column. `row` is what
/// [`parse`] read from `xml`.
pub(crate) fn with_value(
    encoding: Encoding,
    xml: &[u8],
    row: &Row,
    column: &str,
    text: &str,
) -> Result<Vec<u8>, Refused> {
    let cell = row.cells.iter().find(|c| c.column == column);
    let is_element = !column.contains('@') && column != "#text";
    let (range, bytes) = if cell.is_none() && is_element && row.content_end.is_none() {
        // `<row/>` gets a content, and a closing tag.
        let markup = format!("><{column}>{}</{column}></{}>", escape(text, false), row.name);
        (xml.len() - 2..xml.len(), encode(encoding, &markup))
    } else {
        let patch = patch(encoding, row, cell, column, text)?;
        (patch.key.at as usize..patch.end as usize, patch.bytes)
    };
    Ok([&xml[..range.start], &bytes, &xml[range.end..]].concat())
}

/// An empty row, with the name of `like`.
pub fn empty_row(encoding: Encoding, like: &Row) -> Vec<u8> {
    encode(encoding, &format!("<{0}></{0}>", like.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<t>\n  <r id=\"1\"><a> x </a><b/></r>\n  <r id=\"2\"><a>y</a></r>\n  \
                       <r id=\"3\"/>\n</t>\n";

    /// A copy of `XML` on disk, its rows, and no changes yet.
    struct Setup {
        path: std::path::PathBuf,
        file: File,
        rows: Vec<Row>,
        edits: Edits,
    }

    impl Setup {
        fn new(name: &str) -> Self {
            let name = format!("xml-editor-edits-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, XML).unwrap();
            let start = XML.find("<r").unwrap();
            Self {
                file: File::open(&path).unwrap(),
                path,
                rows: parse(Encoding::Utf8, start as u64, &XML.as_bytes()[start..]),
                edits: Edits::default(),
            }
        }

        fn set(&mut self, row: usize, column: &str, text: &str) -> Result<(), Refused> {
            let row = &self.rows[row];
            let cell = row.cells.iter().find(|c| c.column == column);
            self.edits
                .set_value(Encoding::Utf8, row, cell, column, text)?;
            let shown = self.edits.value(row, cell, column);
            assert_eq!(shown.or(text_of(cell)).unwrap_or(""), text);
            Ok(())
        }

        fn add(&mut self, row: usize, xml: &str) {
            let (number, row) = (row as u64, &self.rows[row]);
            self.edits
                .add_row(&mut self.file, 0, number, row, xml.into())
                .unwrap();
        }

        fn result(&mut self) -> String {
            let mut out = Vec::new();
            let len = XML.len() as u64;
            let written = self
                .edits
                .write(&mut self.file, len, &mut out, &mut |_| true)
                .unwrap();
            assert_eq!(written, out.len() as u64);
            String::from_utf8(out).unwrap()
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    fn values() {
        let mut s = Setup::new("values");
        assert_eq!(s.result(), XML);
        s.set(0, "a", "1 < 2").unwrap();
        s.set(0, "b", "new").unwrap();
        s.set(1, "@id", "\"two\"").unwrap();
        s.set(1, "c", "added").unwrap();
        s.set(1, "@z", "1").unwrap();
        s.set(2, "#text", "t").unwrap();
        assert_eq!(
            s.result(),
            "<t>\n  <r id=\"1\"><a> 1 &lt; 2 </a><b>new</b></r>\n  \
             <r z=\"1\" id=\"&quot;two&quot;\"><a>y</a><c>added</c></r>\n  <r id=\"3\">t</r>\n</t>\n"
        );
        // Typing the old values again leaves no change.
        s.set(0, "a", "x").unwrap();
        s.set(0, "b", "").unwrap();
        s.set(1, "@id", "2").unwrap();
        s.set(1, "c", "").unwrap();
        s.set(1, "@z", "").unwrap();
        s.set(2, "#text", "").unwrap();
        assert!(s.edits.is_empty());
    }

    #[test]
    fn refuses_what_would_lose_something() {
        let mut s = Setup::new("refuses");
        assert!(s.set(0, "#text", "x").is_err());
        assert!(s.set(2, "a", "x").is_err());
        assert!(s.set(1, "b/@x", "x").is_err());
        let row = &parse(Encoding::Utf8, 0, b"<r><a>1<!-- c --></a><b><c/></b></r>")[0];
        assert!(row.cells.iter().all(|c| c.slot.is_none()));
    }

    #[test]
    fn rows() {
        let mut s = Setup::new("rows");
        s.set(1, "a", "lost with its row").unwrap();
        s.edits.toggle_deleted(&s.rows[1]).unwrap();
        assert!(s.edits.is_deleted(&s.rows[1]));
        s.add(0, "<r>n</r>");
        s.add(1, "<r>m</r>");
        assert_eq!(
            s.result(),
            "<t>\n  <r id=\"1\"><a> x </a><b/></r>\n  <r>n</r>\n  <r>m</r>\n  <r id=\"3\"/>\n</t>\n"
        );
        let key = s.edits.added(0)[0].0.clone();
        s.edits
            .set_added_value(Encoding::Utf8, (&key, 0), "#text", "k")
            .unwrap();
        s.edits
            .set_added_value(Encoding::Utf8, (&key, 0), "@id", "9")
            .unwrap();
        assert!(s.result().contains("<r id=\"9\">k</r>\n  <r>m</r>"));
        s.edits.remove_added(&key, 0);
        assert_eq!(s.edits.added(0).len(), 1);
        while s.edits.can_undo() {
            s.edits.undo();
        }
        assert_eq!(s.result(), XML);
        while s.edits.can_redo() {
            s.edits.redo();
        }
        assert!(!s.result().contains("<r>n</r>") && s.result().contains("<r>m</r>"));
    }

    #[test]
    fn positions_after_saving() {
        let mut s = Setup::new("moved");
        s.set(0, "a", "longer").unwrap();
        s.add(0, "<r/>");
        s.edits.toggle_deleted(&s.rows[1]).unwrap();
        let after = s.result();
        assert_eq!(s.edits.moved(0), Some(0));
        assert_eq!(s.edits.moved(s.rows[1].offset), None);
        let third = s.edits.moved(s.rows[2].offset).unwrap() as usize;
        assert!(after[third..].starts_with("<r id=\"3\"/>"));
    }

    #[test]
    fn a_copy_of_a_row_has_its_changes() {
        let mut s = Setup::new("copy");
        s.set(0, "a", "new").unwrap();
        s.add(0, "<r/>");
        let (from, to) = (s.rows[0].offset, s.rows[0].close.unwrap());
        let copy = s.edits.read(&mut s.file, from, to).unwrap();
        assert_eq!(copy, b"<r id=\"1\"><a> new </a><b/></r>");
    }

    #[test]
    fn a_copy_leaves_out_what_was_added_before() {
        let mut s = Setup::new("copy-after");
        s.add(0, "<r/>");
        let (from, to) = (s.rows[1].offset, s.rows[1].close.unwrap());
        let copy = s.edits.read(&mut s.file, from, to).unwrap();
        assert_eq!(copy, b"<r id=\"2\"><a>y</a></r>");
    }

    #[test]
    fn a_row_at_the_end_of_a_cut_off_file() {
        let mut s = Setup::new("cut-off");
        let end = XML.find("\n</t>").unwrap();
        std::fs::write(&s.path, &XML[..end]).unwrap();
        let start = XML.find("<r").unwrap();
        s.rows = parse(Encoding::Utf8, start as u64, &XML.as_bytes()[start..end]);
        s.add(2, "<r>n</r>");
        let mut out = Vec::new();
        s.edits
            .write(&mut s.file, end as u64, &mut out, &mut |_| true)
            .unwrap();
        assert!(out.ends_with(b"<r id=\"3\"/><r>n</r>"));
    }

    #[test]
    fn references_of_a_dtd_stay() {
        let new = |xml: &str, column: &str, text: &str| {
            let row = &parse(Encoding::Utf8, 0, xml.as_bytes())[0];
            let new = with_value(Encoding::Utf8, xml.as_bytes(), row, column, text).unwrap();
            String::from_utf8(new).unwrap()
        };
        let xml = "<r b='&x;'><a>Jos&eacute; &amp; A</a></r>";
        assert_eq!(new(xml, "a", "Jos&eacute; & B"), xml.replace(" A<", " B<"));
        assert_eq!(new(xml, "@b", "&x;y"), xml.replace("&x;", "&x;y"));
        // This one is text.
        let xml = "<r><a>&amp;nbsp;</a></r>";
        assert_eq!(new(xml, "a", "&nbsp;1"), "<r><a>&amp;nbsp;1</a></r>");
    }

    #[test]
    fn line_ends() {
        assert_eq!(escape("a\r\nb\rc", false), "a\r\nb&#13;c");
        assert_eq!(escape("a\r\nb", true), "a&#13;&#10;b");
    }

    #[test]
    fn letters_that_an_encoding_lacks() {
        assert_eq!(encode(Encoding::Windows1252, "ü€Ω"), b"\xFC\x80&#937;");
        // Its place in ISO-8859-1 has another meaning.
        assert_eq!(encode(Encoding::Latin1, "ü€"), b"\xFC&#8364;");
        assert_eq!(encode(Encoding::Ascii, "aü"), b"a&#252;");
    }
}
