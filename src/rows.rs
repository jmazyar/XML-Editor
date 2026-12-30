//! Reads the rows that are on screen, and finds the table to show first.

use crate::check::is_name;
use crate::index::Index;
use crate::letters::{self, Letters};
use crate::scan::{Kind, Scanner, Token};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::{ControlFlow, Range};
use std::path::Path;
use std::sync::Arc;

/// The most that is read of one segment. Only a row that is larger than this by
/// itself is shown in part.
const LONGEST: u64 = 256 * 1024;
/// How much of the start of a file is searched for its table.
const START: u64 = 4 * 1024 * 1024;
/// How many segments are kept in memory.
const KEPT: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// Read as UTF-8, but only written with plain letters.
    Ascii,
    Windows1252,
    /// Read as Windows-1252, as browsers do. What only that has is not written.
    Latin1,
    /// Another one with one byte for a letter, by what its upper half means.
    Other(&'static Letters),
    /// The same for one that is read as its relative of Windows.
    Iso(&'static Letters),
}

impl Encoding {
    /// Whether it is read as UTF-8.
    pub(crate) fn is_utf8(self) -> bool {
        matches!(self, Self::Utf8 | Self::Ascii)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    /// An element with this many child elements.
    Nested { offset: u64, children: u64 },
    /// This many elements of the same name.
    List(u64),
}

/// Where a value is in the file, for changing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Between two tags. May be empty.
    Text { start: u64, end: u64 },
    /// Between the quotation marks of an attribute.
    Attribute { start: u64, end: u64 },
    /// An element without content, `<a/>`, whose `/>` is here.
    Empty { at: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// `name` for an element, `@name` for an attribute of the row,
    /// `name/@attribute` for one of an element in it, or `#text`.
    pub column: String,
    pub value: Value,
    /// None if the value can't be changed as a whole.
    pub slot: Option<Slot>,
    /// It has references that only a DTD explains, which are shown as they are.
    pub references: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub offset: u64,
    pub name: String,
    pub cells: Vec<Cell>,
    /// The row is too large to be read whole.
    pub partial: bool,
    /// Just after its name, where an attribute can be added.
    pub name_end: u64,
    /// The start of its closing tag, where an element can be added.
    pub content_end: Option<u64>,
    /// Just after its closing tag, unless it is partial.
    pub close: Option<u64>,
    /// The same, with the space up to what follows. Known for most partial rows
    /// too, so that they can be deleted.
    pub end: Option<u64>,
    /// Where its own text is, or can be added.
    pub text: Option<Slot>,
}

/// An element whose children can be shown as a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub offset: u64,
    pub name: String,
}

/// What the start of a file tells about it.
#[derive(Debug)]
pub struct Start {
    pub encoding: Encoding,
    /// From the root element to the one that looks like the main table.
    pub path: Vec<Place>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Whether a file is in UTF-16, which has to be converted before it is opened.
pub fn is_utf16(path: &Path) -> bool {
    let mut head = Vec::new();
    let read = File::open(path).and_then(|file| file.take(4).read_to_end(&mut head));
    read.is_ok() && crate::convert::utf16_order(&head).is_some()
}

/// Reads the start of a file.
pub fn start_of(path: &Path) -> io::Result<Start> {
    let mut bytes = Vec::new();
    File::open(path)?.take(START).read_to_end(&mut bytes)?;
    if matches!(
        bytes.get(..2),
        Some([0xFE, 0xFF] | [0xFF, 0xFE] | [0, b'<'] | [b'<', 0])
    ) {
        return Err(invalid("UTF-16 and UTF-32 files can't be opened as they are."));
    }
    let encoding = encoding_of(&bytes)?;
    let path = main_table(&bytes)
        .into_iter()
        .map(|offset| Place {
            offset,
            name: decode(encoding, name_in(&bytes[offset as usize..])),
        })
        .collect::<Vec<_>>();
    if path.is_empty() {
        return Err(invalid("No XML element was found in this file."));
    }
    Ok(Start { encoding, path })
}

pub(crate) fn encoding_of(bytes: &[u8]) -> io::Result<Encoding> {
    let head = &bytes[..bytes.len().min(200)];
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    let head = head.trim_start_matches('\u{feff}');
    let declared = head
        .strip_prefix("<?xml")
        .and_then(|h| h.split("?>").next())
        .and_then(|h| h.split("encoding").nth(1))
        .and_then(|h| h.split(['"', '\'']).nth(1))
        .unwrap_or("utf-8");
    match declared {
        "utf-8" | "utf8" => Ok(Encoding::Utf8),
        "us-ascii" | "ascii" => Ok(Encoding::Ascii),
        "windows-1252" | "cp1252" => Ok(Encoding::Windows1252),
        "iso-8859-1" | "latin1" => Ok(Encoding::Latin1),
        "iso-8859-9" | "latin5" | "iso-8859-11" | "tis-620" => letters::named(declared)
            .map(Encoding::Iso)
            .ok_or_else(|| invalid("This encoding is not supported yet.")),
        other => letters::named(other).map(Encoding::Other).ok_or_else(|| {
            invalid(&format!("The encoding {other} is not supported yet."))
        }),
    }
}

/// Finds the element whose children are most likely the records: the outermost
/// one that repeats a child element. Elements that are still open where `bytes`
/// end go first, because they hold the bulk of a large file.
fn main_table(bytes: &[u8]) -> Vec<u64> {
    struct Open<'a> {
        offset: u64,
        last_child: &'a [u8],
        children: u64,
        repeats: bool,
    }
    let mut open: Vec<Open> = Vec::new();
    let mut root = None;
    // The best element that is closed already: its path and number of children.
    let mut best: Option<(Vec<u64>, u64)> = None;
    let mut scanner = Scanner::new(0);
    let _ = scanner.feed(bytes, |token| {
        match token.kind {
            Kind::Open | Kind::Empty => {
                let name = name_in(&bytes[token.start as usize..]);
                root.get_or_insert(token.start);
                if let Some(parent) = open.last_mut() {
                    parent.repeats |= parent.last_child == name;
                    parent.last_child = name;
                    parent.children += 1;
                }
                if token.kind == Kind::Open {
                    open.push(Open {
                        offset: token.start,
                        last_child: b"",
                        children: 0,
                        repeats: false,
                    });
                }
            }
            Kind::Close => {
                if let Some(closed) = open.last()
                    && closed.repeats
                    && best.as_ref().is_none_or(|(path, children)| {
                        open.len() < path.len()
                            || (open.len() == path.len() && closed.children > *children)
                    })
                {
                    let path = open.iter().map(|o| o.offset).collect();
                    best = Some((path, closed.children));
                }
                open.pop();
            }
            Kind::CData | Kind::Other => {}
        }
        ControlFlow::Continue(())
    });
    if let Some(at) = open.iter().position(|o| o.repeats) {
        return open[..=at].iter().map(|o| o.offset).collect();
    }
    match best {
        Some((path, _)) => path,
        None => root.into_iter().collect(),
    }
}

/// A table of the file: its index, and the rows that were read last.
pub struct Table {
    file: File,
    encoding: Encoding,
    pub index: Index,
    kept: HashMap<usize, (u64, Arc<Vec<Row>>)>,
    clock: u64,
    pub error: Option<String>,
}

impl Table {
    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// The file itself, for reading a part of it as it is.
    pub fn file(&mut self) -> &mut File {
        &mut self.file
    }

    /// Opens the element at `offset`, and starts to look for its rows.
    pub fn open(path: &Path, offset: u64, encoding: Encoding) -> io::Result<Self> {
        Ok(Self {
            file: File::open(path)?,
            encoding,
            index: Index::start(path, offset)?,
            kept: HashMap::new(),
            clock: 0,
            error: None,
        })
    }

    /// The number of the row at a position of the file, if it was read already.
    pub fn row_at(&mut self, offset: u64) -> Option<u64> {
        let first = self.index.segment_at(offset)?.first_row;
        let (rows, _) = self.row(first)?;
        let before = rows.iter().take_while(|r| r.offset <= offset).count();
        Some(first + before.saturating_sub(1) as u64)
    }

    /// Whether a closing tag is the last thing before a position of the file,
    /// apart from space.
    fn ends_with(&mut self, name: &[u8], at: u64) -> bool {
        let len = at.min(64 * 1024);
        let mut bytes = Vec::new();
        let read = self
            .file
            .seek(SeekFrom::Start(at - len))
            .and_then(|_| (&mut self.file).take(len).read_to_end(&mut bytes));
        read.is_ok()
            && bytes
                .trim_ascii_end()
                .strip_suffix(b">")
                .and_then(|tag| tag.trim_ascii_end().strip_suffix(name))
                .is_some_and(|before| before.ends_with(b"</"))
    }

    /// The rows around `row`, and its place among them.
    pub fn row(&mut self, row: u64) -> Option<(Arc<Vec<Row>>, usize)> {
        let segment = self.index.segment(row)?;
        let place = (row - segment.first_row) as usize;
        self.clock += 1;
        if let Some((used, rows)) = self.kept.get_mut(&segment.number) {
            *used = self.clock;
            return (place < rows.len()).then(|| (Arc::clone(rows), place));
        }
        let all = segment.end.saturating_sub(segment.start);
        let mut bytes = Vec::new();
        let read = self
            .file
            .seek(SeekFrom::Start(segment.start))
            .and_then(|_| {
                (&mut self.file)
                    .take(all.min(LONGEST))
                    .read_to_end(&mut bytes)
            });
        if let Err(error) = read {
            self.error = Some(error.to_string());
            return None;
        }
        self.error = None;
        let mut rows = parse(self.encoding, segment.start, &bytes);
        // Only the last row of a segment can be too large to be read whole. It
        // ends where the segment does, if its closing tag is there.
        if all > LONGEST
            && !self.index.cut_off()
            && let Some(row) = rows.last_mut().filter(|row| row.partial)
        {
            let name = name_in(&bytes[(row.offset - segment.start) as usize..]);
            if self.ends_with(name, segment.end) {
                row.end = Some(segment.end);
            }
        }
        let rows = Arc::new(rows);
        if self.kept.len() >= KEPT
            && let Some(oldest) = self
                .kept
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(number, _)| *number)
        {
            self.kept.remove(&oldest);
        }
        self.kept
            .insert(segment.number, (self.clock, Arc::clone(&rows)));
        (place < rows.len()).then_some((rows, place))
    }
}

/// Reads the elements in `bytes`, which start at `base` in the file.
pub fn parse(encoding: Encoding, base: u64, bytes: &[u8]) -> Vec<Row> {
    parse_some(encoding, base, bytes, false)
}

/// Reads the element at the start of `bytes`, and nothing after it.
pub fn element(encoding: Encoding, base: u64, bytes: &[u8]) -> Option<Row> {
    parse_some(encoding, base, bytes, true).pop()
}

/// Reads the elements inside of the one at the start of `bytes`.
pub fn children(encoding: Encoding, base: u64, bytes: &[u8]) -> Vec<Row> {
    let mut start = None;
    let _ = Scanner::new(base).feed(bytes, |token| {
        start = (token.kind == Kind::Open).then_some(token.end);
        ControlFlow::Break(())
    });
    match start {
        Some(start) => parse(encoding, start, &bytes[(start - base) as usize..]),
        None => Vec::new(),
    }
}

fn parse_some(encoding: Encoding, base: u64, bytes: &[u8], only_one: bool) -> Vec<Row> {
    let mut parser = Parser {
        encoding,
        base,
        bytes,
        only_one,
        text_from: 0,
        depth: 0,
        row: None,
        child: None,
        cells: Vec::new(),
        rows: Vec::new(),
    };
    let ended = Scanner::new(base).feed(bytes, |token| parser.token(token));
    if ended.is_continue() {
        let rest = parser.text_from..bytes.len();
        if parser.depth == 0 {
            let start = trimmed(bytes, rest.clone()).start;
            parser.gap(rest);
            // A row whose start tag alone did not fit.
            if let [b'<', first, ..] = bytes[start..]
                && !b"!?/".contains(&first)
            {
                parser.open(start..bytes.len(), false);
                parser.finish_row(None);
            }
        } else {
            // The last row did not fit.
            let text = &bytes[rest.clone()];
            let len = memchr::memchr(b'<', text).unwrap_or(text.len());
            parser.text(rest.start..rest.start + len, true);
            parser.finish_child(None);
            parser.finish_row(None);
        }
    }
    parser.rows
}

/// An element that is being read: a row, or a child of one.
struct Element {
    offset: u64,
    name: String,
    attributes: Vec<Attribute>,
    /// Its start tag, in `bytes`.
    tag: Range<usize>,
    /// Written as `<a/>`.
    empty: bool,
    text: String,
    children: u64,
    /// It has a comment or the like, which must not be lost by a change.
    other: bool,
    /// The pieces of text in it that are not blank.
    pieces: Vec<Range<usize>>,
    /// See [`Cell`].
    references: bool,
}

struct Parser<'a> {
    encoding: Encoding,
    base: u64,
    bytes: &'a [u8],
    /// Stop after the first row.
    only_one: bool,
    /// Where the last token ended.
    text_from: usize,
    depth: u64,
    row: Option<Element>,
    child: Option<Element>,
    /// The cells of `row` so far.
    cells: Vec<Cell>,
    rows: Vec<Row>,
}

impl Parser<'_> {
    fn token(&mut self, token: Token) -> ControlFlow<()> {
        let range: Range<usize> =
            (token.start - self.base) as usize..(token.end - self.base) as usize;
        let before = self.text_from..range.start;
        if self.depth == 0 {
            self.gap(before);
        } else {
            self.text(before, true);
        }
        self.text_from = range.end;
        match token.kind {
            Kind::Open => self.open(range, false),
            Kind::Empty => {
                self.open(range.clone(), true);
                return self.close(range);
            }
            Kind::Close => return self.close(range),
            Kind::CData => self.text(range, false),
            Kind::Other => {
                if let Some(element) = self.innermost() {
                    element.other = true;
                }
            }
        }
        ControlFlow::Continue(())
    }

    /// The row or child whose own content is being read.
    fn innermost(&mut self) -> Option<&mut Element> {
        match self.depth {
            1 => self.row.as_mut(),
            2 => self.child.as_mut(),
            _ => None,
        }
    }

    /// What follows a row, up to the next one.
    fn gap(&mut self, range: Range<usize>) {
        let blank = range.len() - self.bytes[range.clone()].trim_ascii_start().len();
        let end = self.base + (range.start + blank) as u64;
        if let Some(row) = self.rows.last_mut()
            && row.close == Some(self.base + range.start as u64)
        {
            row.end = Some(end);
        }
    }

    /// Text, or a CDATA section if it is not `escaped`.
    fn text(&mut self, range: Range<usize>, escaped: bool) {
        let (bytes, encoding) = (self.bytes, self.encoding);
        let Some(element) = self.innermost() else {
            return;
        };
        if escaped {
            let trimmed = trimmed(bytes, range.clone());
            if !trimmed.is_empty() {
                element.pieces.push(trimmed);
            }
            element.references |= has_own_reference(&bytes[range.clone()]);
            element.text.push_str(&text_in(encoding, &bytes[range]));
        } else {
            element.pieces.push(range.clone());
            let inside = range.start + "<![CDATA[".len()..range.end - "]]>".len();
            element.text.push_str(&decoded(encoding, &bytes[inside]));
        }
    }

    fn open(&mut self, range: Range<usize>, empty: bool) {
        if let Some(parent) = self.innermost() {
            parent.children += 1;
        }
        if self.depth < 2 {
            let tag = &self.bytes[range.clone()];
            let element = Element {
                offset: self.base + range.start as u64,
                name: decode(self.encoding, name_in(tag)),
                attributes: attributes_in(self.encoding, tag),
                tag: range,
                empty,
                text: String::new(),
                children: 0,
                other: false,
                pieces: Vec::new(),
                references: false,
            };
            if self.depth == 0 {
                self.cells = self.attribute_cells(&element, "@");
                self.row = Some(element);
            } else {
                self.child = Some(element);
            }
        }
        self.depth += 1;
    }

    /// `range` is the closing tag, or all of an element without content.
    fn close(&mut self, range: Range<usize>) -> ControlFlow<()> {
        match self.depth {
            // The end of the table itself.
            0 => return ControlFlow::Break(()),
            1 => {
                self.finish_row(Some(range));
                if self.only_one {
                    return ControlFlow::Break(());
                }
            }
            2 => self.finish_child(Some(range)),
            _ => {}
        }
        self.depth -= 1;
        ControlFlow::Continue(())
    }

    fn attribute_cells(&self, element: &Element, prefix: &str) -> Vec<Cell> {
        let at = self.base + element.tag.start as u64;
        let tag = &self.bytes[element.tag.clone()];
        let cells = element.attributes.iter().map(|attribute| Cell {
            column: format!("{prefix}{}", attribute.name),
            value: Value::Text(attribute.value.clone()),
            slot: Some(Slot::Attribute {
                start: at + attribute.range.start as u64,
                end: at + attribute.range.end as u64,
            }),
            references: has_own_reference(&tag[attribute.range.clone()]),
        });
        cells.collect()
    }

    /// Where all of the content of an element is, if it is only text.
    fn content(&self, element: &Element, close: &Range<usize>) -> Option<Slot> {
        if element.children > 0 || element.other {
            return None;
        }
        if element.empty {
            return Some(Slot::Empty {
                at: self.base + element.tag.end as u64 - 2,
            });
        }
        Some(self.text_slot(trimmed(self.bytes, element.tag.end..close.start)))
    }

    fn text_slot(&self, range: Range<usize>) -> Slot {
        Slot::Text {
            start: self.base + range.start as u64,
            end: self.base + range.end as u64,
        }
    }

    fn finish_child(&mut self, close: Option<Range<usize>>) {
        let Some(child) = self.child.take() else {
            return;
        };
        if let Some(cell) = self.cells.iter_mut().find(|c| c.column == child.name) {
            let count = match cell.value {
                Value::List(count) => count + 1,
                _ => 2,
            };
            cell.value = Value::List(count);
            cell.slot = None;
            // The attributes of the first one alone would mislead.
            let of_child = format!("{}/@", child.name);
            self.cells.retain(|c| !c.column.starts_with(&of_child));
            return;
        }
        let attributes = self.attribute_cells(&child, &format!("{}/@", child.name));
        self.cells.extend(attributes);
        let slot = close.and_then(|close| self.content(&child, &close));
        self.cells.push(Cell {
            column: child.name,
            value: if child.children > 0 {
                Value::Nested {
                    offset: child.offset,
                    children: child.children,
                }
            } else {
                Value::Text(child.text.trim().to_owned())
            },
            slot,
            references: child.references,
        });
    }

    fn finish_row(&mut self, close: Option<Range<usize>>) {
        let Some(row) = self.row.take() else {
            return;
        };
        let position = |at: usize| self.base + at as u64;
        let text = close.as_ref().and_then(|close| {
            self.content(&row, close).or_else(|| match &row.pieces[..] {
                // Among other elements, a single piece of text can be changed.
                [piece] => Some(self.text_slot(piece.clone())),
                _ => None,
            })
        });
        let end = close.as_ref().map(|c| position(c.end));
        let mut cells = std::mem::take(&mut self.cells);
        let own = row.text.trim();
        if !own.is_empty() {
            cells.push(Cell {
                column: "#text".into(),
                value: Value::Text(own.to_owned()),
                slot: text,
                references: row.references,
            });
        }
        self.rows.push(Row {
            offset: row.offset,
            name_end: row.offset + 1 + name_in(&self.bytes[row.tag.clone()]).len() as u64,
            name: row.name,
            cells,
            partial: close.is_none(),
            content_end: close
                .as_ref()
                .filter(|_| !row.empty)
                .map(|c| position(c.start)),
            close: end,
            end,
            text,
        });
    }
}

/// `range` without the space at both ends.
pub(crate) fn trimmed(bytes: &[u8], range: Range<usize>) -> Range<usize> {
    let text = bytes[range.clone()].trim_ascii_start();
    if text.is_empty() {
        return range.start..range.start;
    }
    let start = range.end - text.len();
    start..start + text.trim_ascii_end().len()
}

/// The name in a tag that starts at the start of `tag`.
pub(crate) fn name_in(tag: &[u8]) -> &[u8] {
    let name = tag.get(1..).unwrap_or_default();
    let end = name
        .iter()
        .position(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'));
    &name[..end.unwrap_or(name.len())]
}

pub(crate) struct Attribute {
    pub name: String,
    pub value: String,
    /// Where the value is in the tag, without its quotation marks.
    pub range: Range<usize>,
    /// Where its name is in the tag.
    pub named: Range<usize>,
}

/// Where the attributes of a tag are: the name, and the value without its
/// quotation marks.
pub(crate) struct Places<'a> {
    tag: &'a [u8],
    at: usize,
}

pub(crate) fn places_in(tag: &[u8]) -> Places<'_> {
    Places {
        tag,
        at: 1 + name_in(tag).len(),
    }
}

impl Iterator for Places<'_> {
    type Item = (Range<usize>, Range<usize>);

    fn next(&mut self) -> Option<Self::Item> {
        let tag = self.tag;
        let equals = self.at + memchr::memchr(b'=', &tag[self.at..])?;
        let open = equals + memchr::memchr2(b'"', b'\'', &tag[equals..])?;
        let start = open + 1;
        let end = start + memchr::memchr(tag[open], &tag[start..])?;
        let name = trimmed(tag, self.at..equals);
        self.at = end + 1;
        Some((name, start..end))
    }
}

pub(crate) fn attributes_in(encoding: Encoding, tag: &[u8]) -> Vec<Attribute> {
    let all = places_in(tag).map(|(named, range)| Attribute {
        name: decode(encoding, &tag[named.clone()]),
        value: text_in(encoding, &tag[range.clone()]).into_owned(),
        range,
        named,
    });
    all.collect()
}

pub(crate) fn decode(encoding: Encoding, bytes: &[u8]) -> String {
    decoded(encoding, bytes).into_owned()
}

/// The same, without a copy if the bytes are right as they are.
pub(crate) fn decoded(encoding: Encoding, bytes: &[u8]) -> Cow<'_, str> {
    if encoding.is_utf8() || bytes.is_ascii() {
        return String::from_utf8_lossy(bytes);
    }
    Cow::Owned(bytes.iter().map(|&b| letter(encoding, b)).collect())
}

/// The text that is written as `bytes`, with its references replaced.
pub(crate) fn text_in(encoding: Encoding, bytes: &[u8]) -> Cow<'_, str> {
    let text = decoded(encoding, bytes);
    if memchr::memchr(b'&', bytes).is_none() {
        return text;
    }
    Cow::Owned(unescape(&text))
}

/// The bytes of `text`, which is escaped already. Letters that the encoding
/// lacks become references.
pub(crate) fn encode(encoding: Encoding, text: &str) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        _ => {
            let from = match encoding {
                Encoding::Ascii => None,
                Encoding::Latin1 | Encoding::Iso(_) => Some(0xA0),
                _ => Some(0x80),
            };
            let mut out = Vec::with_capacity(text.len());
            for c in text.chars() {
                if c.is_ascii() {
                    out.push(c as u8);
                    continue;
                }
                match from.and_then(|from| (from..=0xFF).find(|&b| letter(encoding, b) == c)) {
                    Some(byte) => out.push(byte),
                    None => out.extend(format!("&#{};", c as u32).into_bytes()),
                }
            }
            out
        }
    }
}

/// What a byte means in an encoding with one byte for a letter.
fn letter(encoding: Encoding, byte: u8) -> char {
    match encoding {
        Encoding::Other(letters) | Encoding::Iso(letters) if byte >= 0x80 => letters[byte as usize - 0x80],
        _ => windows_1252(byte),
    }
}

fn windows_1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž',
        '\u{8f}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ',
        '\u{9d}', 'ž', 'Ÿ',
    ];
    match byte {
        0x80..=0x9F => HIGH[byte as usize - 0x80],
        _ => byte as char,
    }
}

/// Whether a reference with this name is not one that XML itself has.
pub(crate) fn is_own(name: &[u8]) -> bool {
    is_name(name) && !matches!(name, b"amp" | b"lt" | b"gt" | b"quot" | b"apos")
}

/// Whether there is a reference that only a DTD explains.
pub(crate) fn has_own_reference(bytes: &[u8]) -> bool {
    memchr::memchr_iter(b'&', bytes).any(|at| {
        let rest = &bytes[at + 1..];
        memchr::memchr(b';', rest).is_some_and(|end| is_own(&rest[..end]))
    })
}

/// Replaces references, as in `AT&amp;T`. Unknown ones stay as they are.
pub(crate) fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = rest.find(';').and_then(|end| {
            let c = match &rest[1..end] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                name => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix('x') {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => number.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end + 1))
        });
        let (c, used) = known.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[used..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    /// A file that is removed when the test ends.
    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str, content: impl AsRef<[u8]>) -> Self {
            let name = format!("xml-editor-test-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, content).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn names(start: &Start) -> Vec<&str> {
        start.path.iter().map(|p| p.name.as_str()).collect()
    }

    fn table(path: &Path) -> Table {
        let start = start_of(path).unwrap();
        let place = start.path.last().unwrap();
        let table = Table::open(path, place.offset, start.encoding).unwrap();
        let began = Instant::now();
        while !table.index.done() {
            assert!(began.elapsed() < Duration::from_secs(30), "index hangs");
            std::thread::sleep(Duration::from_millis(1));
        }
        table
    }

    fn text(row: &Row, column: &str) -> Option<String> {
        let cell = row.cells.iter().find(|c| c.column == column)?;
        match &cell.value {
            Value::Text(text) => Some(text.clone()),
            _ => None,
        }
    }

    #[test]
    fn reads_cells() {
        let xml = r#"<r id="1" t='a &lt; b'>x<n> A&amp;B &#65;&#x42; &no; </n><p c="EUR">5</p><e/>
            <d><![CDATA[<raw> &amp;]]></d><l>1</l><l>2</l><l>3</l><s><q/><q/></s></r>"#;
        let rows = parse(Encoding::Utf8, 100, xml.as_bytes());
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!((row.offset, row.name.as_str(), row.partial), (100, "r", false));
        let expect = [
            ("@id", "1"),
            ("@t", "a < b"),
            ("#text", "x"),
            ("n", "A&B AB &no;"),
            ("p", "5"),
            ("p/@c", "EUR"),
            ("e", ""),
            ("d", "<raw> &amp;"),
        ];
        for (column, value) in expect {
            assert_eq!(text(row, column).as_deref(), Some(value), "{column}");
        }
        let value = |name: &str| &row.cells.iter().find(|c| c.column == name).unwrap().value;
        assert_eq!(*value("l"), Value::List(3));
        let offset = 100 + xml.find("<s>").unwrap() as u64;
        assert_eq!(*value("s"), Value::Nested { offset, children: 2 });
    }

    #[test]
    fn finds_the_main_table() {
        let xml = "<db><meta><tag/><tag/></meta><rows><row/><row/><row/></rows></db>";
        let file = Temp::new("main", xml);
        assert_eq!(names(&start_of(&file.0).unwrap()), ["db", "rows"]);
        let file = Temp::new("single", "<a><b>1</b><c>2</c></a>");
        assert_eq!(names(&start_of(&file.0).unwrap()), ["a"]);
    }

    #[test]
    fn every_row_is_found_and_right() {
        // Rows of very different sizes, some larger than a checkpoint's distance.
        let mut xml = String::from("<?xml version=\"1.0\"?>\n<rows>\n");
        for i in 0..20_000 {
            let long = if i % 1_000 == 7 { 90_000 } else { i % 50 };
            let filler = "z".repeat(long);
            xml += &format!("<row id=\"{i}\"><v>{}</v><f>{filler}</f></row>\n", i * 3);
        }
        xml += "</rows>\n";
        let file = Temp::new("rows", xml);
        let mut table = table(&file.0);
        assert_eq!(table.index.rows(), 20_000);
        assert!(!table.index.cut_off());
        for i in (0..20_000).rev() {
            let (rows, at) = table.row(i).unwrap();
            assert_eq!(text(&rows[at], "@id").unwrap(), i.to_string());
            assert_eq!(text(&rows[at], "v").unwrap(), (i * 3).to_string());
            let inside = rows[at].offset + 5;
            assert_eq!(table.row_at(inside), Some(i));
        }
        assert!(table.row(20_000).is_none());
    }

    #[test]
    fn a_huge_row_is_shown_in_part() {
        let filler = "z".repeat(1_000_000);
        let xml = format!("<t><r><a>1</a><b>{filler}</b></r><r><a>2</a></r></t>");
        let file = Temp::new("huge", xml);
        let mut table = table(&file.0);
        let (rows, at) = table.row(0).unwrap();
        assert!(rows[at].partial);
        assert_eq!(text(&rows[at], "a").unwrap(), "1");
        // It can be deleted, but not copied.
        let (end, close) = (rows[at].end, rows[at].close);
        let (rows, at) = table.row(1).unwrap();
        assert_eq!((end, close), (Some(rows[at].offset), None));
        assert!(!rows[at].partial);
        assert_eq!(text(&rows[at], "a").unwrap(), "2");
        // Not even its start tag fits.
        let xml = format!("<t><r a='1' b='{filler}'/><r><a>2</a></r></t>");
        let file = Temp::new("huge-tag", xml);
        let (rows, at) = self::table(&file.0).row(0).unwrap();
        assert!(rows[at].partial);
        assert_eq!(rows[at].name, "r");
        assert_eq!(text(&rows[at], "@a").unwrap(), "1");
    }

    #[test]
    fn a_cut_off_file_still_opens() {
        let file = Temp::new("cut", "<t><r><a>1</a></r><r><a>2");
        let mut table = table(&file.0);
        assert!(table.index.cut_off());
        assert_eq!(table.index.rows(), 2);
        let (rows, at) = table.row(1).unwrap();
        assert_eq!(text(&rows[at], "a").unwrap(), "2");
    }

    #[test]
    fn encodings() {
        let latin = b"<?xml version='1.0' encoding='ISO-8859-1'?><t><r a='\xFC'/><r/></t>";
        let file = Temp::new("latin", latin);
        let mut table = table(&file.0);
        let (rows, at) = table.row(0).unwrap();
        assert_eq!(text(&rows[at], "@a").unwrap(), "ü");
        let polish = b"<?xml version='1.0' encoding='ISO-8859-2'?><t><r a='\xA3\xF3d\xBC'/></t>";
        let encoding = start_of(&Temp::new("polish", polish).0).unwrap().encoding;
        assert_eq!(decode(encoding, b"\xA3\xF3d\xBC"), "Łódź");
        assert_eq!(encode(encoding, "Łódź €"), b"\xA3\xF3d\xBC &#8364;");
        let file = Temp::new("utf16", b"\xFF\xFE<\0a\0/\0>\0");
        assert!(start_of(&file.0).is_err());
        let file = Temp::new("text", "no markup here");
        assert!(start_of(&file.0).is_err());
    }
}
