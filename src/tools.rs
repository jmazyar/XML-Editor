//! Changes all rows of a table at once, and writes the result to a new file.
//!
//! The file streams through a tool, together with the changes that were not
//! saved yet. So a tool works on files of any size.

use crate::edits::{Edits, escape_like, with_value};
use crate::export;
use crate::find::{Matcher, leaves_of};
use crate::rows::{
    Encoding, attributes_in, decode, encode, has_own_reference, name_in, parse, start_of,
};
use crate::save::{Saving, Stamp, Temporary, copy};
use crate::scan::{Kind, Scanner};
use crate::sort;
use crate::stream::{Rows, Splitter};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, BufWriter, Read, Write};
use std::ops::{ControlFlow, Range};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Columns are named as in [`crate::rows::Cell`]. Where one is optional, None
/// means all of them.
pub enum Tool {
    Replace {
        find: Matcher,
        with: String,
        column: Option<String>,
    },
    /// Without a column, the rows themselves get the new name.
    Rename {
        column: Option<String>,
        name: String,
    },
    /// Gives a value to the rows that lack the column, or to all.
    Fill {
        column: String,
        text: String,
        overwrite: bool,
    },
    Remove {
        column: String,
    },
    /// Keeps the rows that pass the test, or those that do not.
    Filter {
        column: Option<String>,
        test: Test,
        keep: bool,
    },
    /// Keeps the first of the rows with the same value, or the same content.
    Unique {
        column: Option<String>,
    },
    Sort {
        column: String,
        descending: bool,
    },
    /// Into files of so many rows.
    Split {
        rows: u64,
    },
    /// Adds the rows of the main tables of other files.
    Join {
        files: Vec<PathBuf>,
    },
    Csv {
        separator: char,
    },
    Json,
}

pub enum Test {
    Matches(Matcher),
    Above(f64),
    Below(f64),
    Filled,
}

impl Test {
    fn passes(&self, text: &str) -> bool {
        let number = || text.trim().parse::<f64>().ok();
        match self {
            Self::Matches(matcher) => matcher.is_in(text),
            Self::Above(least) => number().is_some_and(|n| n > *least),
            Self::Below(most) => number().is_some_and(|n| n < *most),
            Self::Filled => !text.trim().is_empty(),
        }
    }
}

/// The table to work on, with the changes that were not saved yet.
pub struct Source {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub edits: Edits,
    /// Its position in the file.
    pub table: u64,
    pub encoding: Encoding,
}

/// Why a name can't be given to an element or attribute.
pub fn check_name(name: &str) -> Result<(), &'static str> {
    let start = |c: char| c.is_alphabetic() || matches!(c, '_' | ':');
    let inside = |c: char| start(c) || c.is_numeric() || matches!(c, '-' | '.');
    if name.starts_with(start) && name.chars().all(inside) {
        Ok(())
    } else {
        Err("A name starts with a letter, and has only letters, digits, and - _ . : in it.")
    }
}

/// The name of a part of a split file. The first one is `target`, such as
/// `file-1.xml`.
pub fn part_path(target: &Path, number: u64) -> PathBuf {
    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
    let stem = stem.strip_suffix("-1").unwrap_or(&stem);
    if number == 1 {
        return target.to_owned();
    }
    let ending = target.extension().unwrap_or_default().to_string_lossy();
    let dot = if ending.is_empty() { "" } else { "." };
    target.with_file_name(format!("{stem}-{number}{dot}{ending}"))
}

impl Source {
    /// Starts to write `target`. The number counts what was changed, removed or
    /// written, depending on the tool.
    pub fn start(self, tool: Tool, target: &Path) -> io::Result<(Saving, Arc<AtomicU64>)> {
        let count = Arc::new(AtomicU64::new(0));
        let (path, stamp) = (self.path.clone(), self.stamp);
        let (counter, to) = (Arc::clone(&count), target.to_owned());
        let saving = Saving::start_with(&path, stamp, target, move |out, progress| {
            let progress = Progress {
                call: RefCell::new(progress),
                highest: Cell::new(0),
            };
            let mut out = Counted { out, written: 0 };
            self.run(tool, &to, &mut out, &progress, &counter)?;
            Ok(out.written)
        })?;
        Ok((saving, count))
    }

    fn run(
        &self,
        tool: Tool,
        target: &Path,
        out: &mut Counted,
        progress: &Progress,
        count: &AtomicU64,
    ) -> io::Result<()> {
        let encoding = self.encoding;
        let half = |at: u64| progress.at(at / 2);
        match tool {
            Tool::Replace { find, with, column } => self.change(out, progress, count, |row| {
                Ok(replace(encoding, row, &find, &with, column.as_deref()))
            }),
            Tool::Rename { column, name } => {
                check_name(&name).map_err(io::Error::other)?;
                self.change(out, progress, count, |row| {
                    rename(encoding, row, column.as_deref(), &name)
                })
            }
            Tool::Fill {
                column,
                text,
                overwrite,
            } => {
                let names = column.trim_start_matches('@').split("/@");
                for name in names.filter(|_| column != "#text") {
                    check_name(name).map_err(io::Error::other)?;
                }
                self.change(out, progress, count, |row| {
                    fill(encoding, row, &column, &text, overwrite)
                })
            }
            Tool::Remove { column } => self.change(out, progress, count, |row| {
                Ok(remove(encoding, row, &column))
            }),
            Tool::Filter { column, test, keep } => self.change(out, progress, count, |row| {
                let passes = match &test {
                    Test::Matches(matcher) if !matcher.may_match(row) => false,
                    test => leaves_of(encoding, row, column.as_deref())
                        .iter()
                        .any(|l| test.passes(&l.text)),
                };
                Ok(if passes == keep { Then::Keep } else { Then::Drop })
            }),
            Tool::Unique { column } => {
                let mut seen = HashSet::new();
                self.change(out, progress, count, |row| {
                    let new = match &column {
                        None => seen.insert(fingerprint(row)),
                        // Rows without a value are not copies of one another.
                        Some(column) => match value_of(encoding, row, column) {
                            text if text.is_empty() => true,
                            text => seen.insert(fingerprint(text.as_bytes())),
                        },
                    };
                    Ok(if new { Then::Keep } else { Then::Drop })
                })
            }
            Tool::Sort { column, descending } => {
                let len = self.stamp.len;
                let merged = |part: f64| progress.at(len / 2 + (len as f64 / 2.0 * part) as u64);
                let mut sorter =
                    sort::Sorter::new(out, target, (encoding, column, descending), &merged, count);
                self.pass(&mut sorter, &half)
            }
            Tool::Split { rows } => {
                let mut parts = Parts::new(out, target, rows.max(1));
                self.pass(&mut parts, &|at| progress.at(at))?;
                count.store(parts.number, Ordering::Relaxed);
                // The first part is only kept if the file is still the same.
                self.stamp.check(&self.path)?;
                parts.keep()
            }
            Tool::Join { files } => self.join(&files, out, progress, count),
            Tool::Csv { separator } => {
                let mut columns = export::Columns::new(encoding);
                self.pass(&mut columns, &half)?;
                let mut csv = export::Csv::new(out, columns, separator, count)?;
                let len = self.stamp.len;
                self.pass(&mut csv, &|at| progress.at(len / 2 + at / 2))
            }
            Tool::Json => {
                let mut json = export::Json::new(out, encoding, count)?;
                self.pass(&mut json, &|at| progress.at(at))?;
                json.finish()
            }
        }
    }

    /// Takes the file apart, as it is with its changes.
    fn pass(&self, rows: &mut dyn Rows, progress: &dyn Fn(u64) -> bool) -> io::Result<()> {
        let deleted = || io::Error::other("This table was deleted.");
        let table = self.edits.moved(self.table).ok_or_else(deleted)?;
        let mut file = File::open(&self.path)?;
        let mut splitter = Splitter::new(0, table, rows);
        let len = self.stamp.len;
        self.edits
            .write(&mut file, len, &mut splitter, &mut |at| progress(at))?;
        splitter.finish()
    }

    /// Copies the file, with every row as `change` decides.
    fn change(
        &self,
        out: &mut Counted,
        progress: &Progress,
        count: &AtomicU64,
        change: impl FnMut(&[u8]) -> io::Result<Then>,
    ) -> io::Result<()> {
        let mut changer = Changer {
            out,
            change,
            count,
            dropped: false,
            number: 0,
        };
        self.pass(&mut changer, &|at| progress.at(at))
    }

    fn join(
        &self,
        files: &[PathBuf],
        out: &mut Counted,
        progress: &Progress,
        count: &AtomicU64,
    ) -> io::Result<()> {
        let mut all = self.stamp.len;
        for file in files {
            all += Stamp::of(file)?.len;
        }
        // The parts of the bar that the files take.
        let share = |at: u64| (at as f64 / all as f64 * self.stamp.len as f64) as u64;
        let mut joiner = Joiner {
            out,
            files,
            path: Vec::new(),
            row_name: Vec::new(),
            encoding: self.encoding,
            gap: Vec::new(),
            between: None,
            first: true,
            before: self.stamp.len,
            progress: &|at| progress.at(share(at)),
            count,
        };
        self.pass(&mut joiner, &|at| progress.at(share(at)))
    }
}

/// Never goes back, though a tool may read a file twice.
struct Progress<'a> {
    call: RefCell<&'a mut dyn FnMut(u64) -> bool>,
    highest: Cell<u64>,
}

impl Progress<'_> {
    /// Returns false if the work should stop.
    fn at(&self, at: u64) -> bool {
        self.highest.set(self.highest.get().max(at));
        (self.call.borrow_mut())(self.highest.get())
    }
}

/// The new file, and how much was written to it.
pub(crate) struct Counted<'a> {
    out: &'a mut dyn Write,
    written: u64,
}

impl Counted<'_> {
    pub fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.written += bytes.len() as u64;
        self.out.write_all(bytes)
    }
}

/// What happens to a row.
enum Then {
    Keep,
    Drop,
    /// The new row, and how much was changed in it.
    Write(Vec<u8>, u64),
}

struct Changer<'a, 'b, F> {
    out: &'a mut Counted<'b>,
    change: F,
    count: &'a AtomicU64,
    /// The space after a row goes with it.
    dropped: bool,
    number: u64,
}

impl<F: FnMut(&[u8]) -> io::Result<Then>> Rows for Changer<'_, '_, F> {
    fn outside(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        if self.dropped {
            bytes = bytes.trim_ascii_start();
            self.dropped = bytes.is_empty();
        }
        self.out.put(bytes)
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        self.number += 1;
        self.dropped = false;
        let then = (self.change)(bytes)
            .map_err(|e| io::Error::other(format!("Row {}: {e}", self.number)))?;
        match then {
            Then::Keep => self.out.put(bytes),
            Then::Drop => {
                self.dropped = true;
                self.count.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Then::Write(new, changes) => {
                self.count.fetch_add(changes, Ordering::Relaxed);
                self.out.put(&new)
            }
        }
    }

    fn end(&mut self) -> io::Result<()> {
        self.dropped = false;
        Ok(())
    }
}

/// 128 bits, so that two different values never look the same in practice.
fn fingerprint(bytes: &[u8]) -> u128 {
    let half = |seed: u8| {
        let mut hasher = DefaultHasher::new();
        seed.hash(&mut hasher);
        bytes.hash(&mut hasher);
        u128::from(hasher.finish())
    };
    half(0) << 64 | half(1)
}

/// The text of a column of a row, or an empty one.
pub(crate) fn value_of(encoding: Encoding, row: &[u8], column: &str) -> String {
    let mut texts = leaves_of(encoding, row, Some(column)).into_iter().map(|l| l.text);
    let mut all = texts.next().unwrap_or_default();
    for text in texts {
        all.push(' ');
        all += &text;
    }
    all
}

/// Puts new bytes in some places of a row. The places are in order.
fn splice(row: &[u8], changes: Vec<(Range<usize>, Vec<u8>)>) -> Then {
    if changes.is_empty() {
        return Then::Keep;
    }
    let (mut out, mut from) = (Vec::with_capacity(row.len()), 0);
    for (range, bytes) in changes {
        out.extend_from_slice(&row[from..range.start]);
        out.extend(bytes);
        from = range.end;
    }
    out.extend_from_slice(&row[from..]);
    Then::Write(out, 1)
}

fn replace(
    encoding: Encoding,
    row: &[u8],
    find: &Matcher,
    with: &str,
    column: Option<&str>,
) -> Then {
    if !find.may_match(row) {
        return Then::Keep;
    }
    let mut changes = Vec::new();
    let mut count = 0;
    for leaf in leaves_of(encoding, row, column) {
        if let Some((text, matches)) = find.replace(&leaf.text, with) {
            let raw = &row[leaf.range.clone()];
            let own = !raw.starts_with(b"<![CDATA[") && has_own_reference(raw);
            let old = if own { leaf.text.as_str() } else { "" };
            let text = escape_like(&text, leaf.is_attribute, old);
            changes.push((leaf.range, encode(encoding, &text)));
            count += matches;
        }
    }
    match splice(row, changes) {
        Then::Write(new, _) => Then::Write(new, count),
        then => then,
    }
}

/// The row itself, or an element directly in it.
struct Element {
    is_row: bool,
    name: String,
    tag: Range<usize>,
    /// The closing tag, unless it is an empty element.
    close: Option<Range<usize>>,
}

impl Element {
    fn end(&self) -> usize {
        self.close.as_ref().map_or(self.tag.end, |c| c.end)
    }
}

fn elements(encoding: Encoding, row: &[u8]) -> Vec<Element> {
    let mut out: Vec<Element> = Vec::new();
    let mut depth = 0;
    let _ = Scanner::new(0).feed(row, |token| {
        let range = token.start as usize..token.end as usize;
        match token.kind {
            Kind::Open | Kind::Empty => {
                if depth < 2 {
                    out.push(Element {
                        is_row: depth == 0,
                        name: decode(encoding, name_in(&row[range.clone()])),
                        tag: range,
                        close: None,
                    });
                }
                depth += i32::from(token.kind == Kind::Open);
            }
            Kind::Close => {
                depth -= 1;
                match depth {
                    0 => out[0].close = Some(range),
                    1 => {
                        if let Some(last) = out.last_mut() {
                            last.close = Some(range);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    });
    out
}

/// Splits `name/@attribute` or `@attribute`. The element is None for the row.
fn attribute_of(column: &str) -> Option<(Option<&str>, &str)> {
    match column.strip_prefix('@') {
        Some(name) => Some((None, name)),
        None => column
            .split_once("/@")
            .map(|(element, name)| (Some(element), name)),
    }
}

/// The tag has the attribute's element, as [`attribute_of`] gave it.
fn has_name(element: &Element, name: Option<&str>) -> bool {
    match name {
        None => element.is_row,
        Some(name) => !element.is_row && element.name == name,
    }
}

fn rename(encoding: Encoding, row: &[u8], column: Option<&str>, name: &str) -> io::Result<Then> {
    let new = encode(encoding, name);
    let mut changes = Vec::new();
    for element in elements(encoding, row) {
        let at = element.tag.start;
        if let Some((of, old)) = column.and_then(attribute_of) {
            if !has_name(&element, of) {
                continue;
            }
            let attributes = attributes_in(encoding, &row[element.tag.clone()]);
            let Some(found) = attributes.iter().find(|a| a.name == old) else {
                continue;
            };
            if old != name && attributes.iter().any(|a| a.name == name) {
                return Err(io::Error::other(format!(
                    "There is an attribute {name} already."
                )));
            }
            changes.push((at + found.named.start..at + found.named.end, new.clone()));
        } else if has_name(&element, column) {
            let len = name_in(&row[element.tag.clone()]).len();
            changes.push((at + 1..at + 1 + len, new.clone()));
            if let Some(close) = element.close {
                changes.push((close.start + 2..close.start + 2 + len, new.clone()));
            }
        }
    }
    // The closing tag of the row was found with its start tag.
    changes.sort_by_key(|(range, _)| range.start);
    Ok(splice(row, changes))
}

fn remove(encoding: Encoding, row: &[u8], column: &str) -> Then {
    let mut changes = Vec::new();
    // With the space before it.
    let before = |at: usize| row[..at].trim_ascii_end().len();
    for element in elements(encoding, row) {
        if let Some((of, name)) = attribute_of(column) {
            if has_name(&element, of) {
                let at = element.tag.start;
                let attributes = attributes_in(encoding, &row[element.tag.clone()]);
                for a in attributes.iter().filter(|a| a.name == name) {
                    changes.push((before(at + a.named.start)..at + a.range.end + 1, vec![]));
                }
            }
        } else if has_name(&element, Some(column)) {
            changes.push((before(element.tag.start)..element.end(), vec![]));
        }
    }
    if column == "#text" {
        let texts = leaves_of(encoding, row, Some(column)).into_iter();
        changes.extend(texts.map(|l| (l.range, vec![])));
    }
    splice(row, changes)
}

fn fill(
    encoding: Encoding,
    bytes: &[u8],
    column: &str,
    text: &str,
    overwrite: bool,
) -> io::Result<Then> {
    let rows = parse(encoding, 0, bytes);
    let Some(row) = rows.first() else {
        return Ok(Then::Keep);
    };
    let cell = row.cells.iter().find(|c| c.column == column);
    // An attribute of an element that the row lacks, or has more than once.
    let nowhere = cell.is_none() && column.contains("/@");
    let whole = cell.is_none_or(|c| c.slot.is_some());
    if nowhere || (cell.is_some() && !overwrite) || !whole {
        return Ok(Then::Keep);
    }
    let new = with_value(encoding, bytes, row, column, text).map_err(io::Error::other)?;
    Ok(if new == bytes {
        Then::Keep
    } else {
        Then::Write(new, 1)
    })
}

/// Writes several files, each with the tags around the table.
struct Parts<'a, 'b> {
    /// The first file.
    out: &'a mut Counted<'b>,
    target: &'a Path,
    /// The others. Only the last one is open.
    open: Option<BufWriter<File>>,
    others: Vec<Temporary>,
    /// How many rows go into a file, and how many the last one has.
    most: u64,
    rows: u64,
    number: u64,
    /// What is before the first row, and after the last one.
    head: Vec<u8>,
    tail: Vec<u8>,
    /// What is between two rows.
    gap: Vec<u8>,
    started: bool,
    ended: bool,
}

impl<'a, 'b> Parts<'a, 'b> {
    fn new(out: &'a mut Counted<'b>, target: &'a Path, most: u64) -> Self {
        Self {
            out,
            target,
            others: Vec::new(),
            open: None,
            most,
            rows: 0,
            number: 1,
            head: Vec::new(),
            tail: Vec::new(),
            gap: Vec::new(),
            started: false,
            ended: false,
        }
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        match &mut self.open {
            Some(file) => file.write_all(bytes),
            None => self.out.put(bytes),
        }
    }

    fn close(&mut self) -> io::Result<()> {
        match self.open.take() {
            Some(file) => file.into_inner().map_err(|e| e.into_error())?.sync_all(),
            None => Ok(()),
        }
    }

    fn next(&mut self) -> io::Result<()> {
        let tail = std::mem::take(&mut self.tail);
        self.put(&tail)?;
        self.tail = tail;
        self.close()?;
        self.number += 1;
        let path = part_path(self.target, self.number);
        let new = OpenOptions::new().write(true).create_new(true).open(&path);
        let file = new.map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
        self.others.push(Temporary(path));
        self.open = Some(BufWriter::with_capacity(1024 * 1024, file));
        let head = std::mem::take(&mut self.head);
        self.put(&head)?;
        self.head = head;
        self.rows = 0;
        Ok(())
    }

    /// Everything went well, so the files stay.
    fn keep(mut self) -> io::Result<()> {
        self.close()?;
        self.others.drain(..).for_each(std::mem::forget);
        Ok(())
    }
}

impl Rows for Parts<'_, '_> {
    fn start(&mut self, path: &[Vec<u8>]) -> io::Result<()> {
        self.tail.push(b'\n');
        for name in path.iter().rev() {
            self.tail.extend([&b"</"[..], name, b">"].concat());
        }
        self.tail.push(b'\n');
        Ok(())
    }

    fn outside(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.ended {
            return self.put(bytes);
        }
        if self.started {
            self.gap.extend_from_slice(bytes);
            return Ok(());
        }
        self.head.extend_from_slice(bytes);
        if self.head.len() > 256 * 1024 * 1024 {
            return Err(io::Error::other("There is too much before the table to repeat it."));
        }
        self.put(bytes)
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        self.started = true;
        let gap = std::mem::take(&mut self.gap);
        if self.rows == self.most {
            self.next()?;
            // A comment before a row goes with it.
            self.put(gap.trim_ascii_start())?;
        } else {
            self.put(&gap)?;
        }
        self.rows += 1;
        self.put(bytes)
    }

    fn end(&mut self) -> io::Result<()> {
        let gap = std::mem::take(&mut self.gap);
        self.ended = true;
        self.put(&gap)
    }
}

struct Joiner<'a, 'b> {
    out: &'a mut Counted<'b>,
    files: &'a [PathBuf],
    /// The names of the table and the elements around it, itself last.
    path: Vec<Vec<u8>>,
    /// The name of its first row.
    row_name: Vec<u8>,
    encoding: Encoding,
    /// What followed the last row.
    gap: Vec<u8>,
    /// The space between two rows.
    between: Option<Vec<u8>>,
    /// Still before the first row.
    first: bool,
    /// The size of the files that were read already.
    before: u64,
    progress: &'a dyn Fn(u64) -> bool,
    count: &'a AtomicU64,
}

impl Rows for Joiner<'_, '_> {
    fn start(&mut self, path: &[Vec<u8>]) -> io::Result<()> {
        self.path = path.to_vec();
        Ok(())
    }

    fn outside(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.first {
            return self.out.put(bytes);
        }
        self.gap.extend_from_slice(bytes);
        Ok(())
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        if !self.first && self.between.is_none() && self.gap.trim_ascii().is_empty() {
            self.between = Some(self.gap.clone());
        }
        if self.first {
            self.row_name = name_in(bytes).to_vec();
        }
        self.first = false;
        self.out.put(&self.gap)?;
        self.gap.clear();
        self.out.put(bytes)
    }

    fn end(&mut self) -> io::Result<()> {
        let between = self.between.clone().unwrap_or_else(|| b"\n".to_vec());
        for path in self.files {
            let named = |e: io::Error| io::Error::other(format!("{}: {e}", path.display()));
            let start = start_of(path).map_err(named)?;
            if start.encoding != self.encoding && start.encoding != Encoding::Ascii {
                return Err(named(io::Error::other("The file has another encoding.")));
            }
            let main = start.path.last().map_or(0, |p| p.offset);
            let table = same_table(path, &self.path, main, &self.row_name)
                .map_err(named)?
                .ok_or_else(|| named(io::Error::other("The file does not have such a table.")))?;
            let mut adder = Adder {
                out: &mut *self.out,
                between: &between,
                count: self.count,
            };
            let mut splitter = Splitter::new(0, table, &mut adder);
            let mut file = File::open(path).map_err(named)?;
            let len = file.metadata()?.len();
            let before = self.before;
            let mut progress = |at: u64| (self.progress)(before + at);
            copy(&mut file, 0..len, &mut splitter, &mut progress)?;
            splitter.finish().map_err(named)?;
            self.before += len;
        }
        // The rest is written as it comes.
        self.first = true;
        self.out.put(&self.gap)
    }
}

/// Where the table is in another file: the first element with the same names
/// around it. If there is none, its main table counts, at `main`, if the first
/// row there has the same name.
fn same_table(
    path: &Path,
    names: &[Vec<u8>],
    main: u64,
    row_name: &[u8],
) -> io::Result<Option<u64>> {
    let mut head = Vec::new();
    File::open(path)?.take(16 * 1024 * 1024).read_to_end(&mut head)?;
    // How many elements are open, and how many of them have the right names.
    let (mut depth, mut right) = (0usize, 0usize);
    let mut same = None;
    let mut first_in_main = None;
    let _ = Scanner::new(0).feed(&head, |token| {
        match token.kind {
            Kind::Open | Kind::Empty => {
                let name = name_in(&head[token.start as usize..token.end as usize]);
                if token.start > main {
                    first_in_main.get_or_insert(name);
                }
                let opens = usize::from(token.kind == Kind::Open);
                if right == depth && names.get(depth).is_some_and(|n| n == name) {
                    if depth + 1 == names.len() {
                        same = Some(token.start);
                        return ControlFlow::Break(());
                    }
                    right += opens;
                }
                depth += opens;
            }
            Kind::Close => {
                depth = depth.saturating_sub(1);
                right = right.min(depth);
            }
            Kind::CData | Kind::Other => {}
        }
        ControlFlow::Continue(())
    });
    Ok(same.or_else(|| (first_in_main == Some(row_name)).then_some(main)))
}

/// Adds the rows of another file.
struct Adder<'a, 'b> {
    out: &'a mut Counted<'b>,
    between: &'a [u8],
    count: &'a AtomicU64,
}

impl Rows for Adder<'_, '_> {
    fn outside(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.out.put(self.between)?;
        self.out.put(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<s><m>1</m><t>\n  <r id=\"1\"><a>x</a><n c=\"E\">10</n></r>\n  \
                       <r id=\"2\"><a>Y &amp; x</a></r>\n  <r id=\"3\"/>\n  \
                       <r id=\"4\"><a>x</a><n>9</n><i><j>x</j></i></r>\n</t></s>\n";

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("xml-editor-tools-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("in.xml"), XML).unwrap();
            Self(path)
        }

        fn source(&self) -> Source {
            let path = self.0.join("in.xml");
            Source {
                stamp: Stamp::of(&path).unwrap(),
                path,
                edits: Edits::default(),
                table: XML.find("<t>").unwrap() as u64,
                encoding: Encoding::Utf8,
            }
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.join(name)).unwrap()
        }

        /// The new file, and the number that was counted.
        fn run(&self, source: Source, tool: Tool) -> io::Result<(String, u64)> {
            let (saving, count) = source.start(tool, &self.0.join("out-1.xml"))?;
            saving.finish(false)?;
            Ok((self.read("out-1.xml"), count.load(Ordering::Relaxed)))
        }

        fn files(&self) -> usize {
            std::fs::read_dir(&self.0).unwrap().count()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn run(name: &str, tool: Tool) -> (String, u64) {
        let folder = Folder::new(name);
        folder.run(folder.source(), tool).unwrap()
    }

    fn some(text: &str) -> Option<String> {
        Some(text.to_owned())
    }

    /// The ids of the rows, in order.
    fn ids(xml: &str) -> String {
        xml.split("id=\"").skip(1).map(|p| &p[..1]).collect()
    }

    #[test]
    fn replaces() {
        let find = |text| Matcher::new(text, false, false);
        let tool = Tool::Replace {
            find: find("X"),
            with: "<é>".into(),
            column: None,
        };
        let (new, count) = run("replace", tool);
        assert_eq!(count, 4);
        assert_eq!(new, XML.replace('x', "&lt;é&gt;"));
        let tool = Tool::Replace {
            find: find("x"),
            with: "z".into(),
            column: some("i"),
        };
        let (new, count) = run("replace in column", tool);
        assert_eq!((new, count), (XML.replace("<j>x", "<j>z"), 1));
    }

    #[test]
    fn unsaved_changes_are_included() {
        let folder = Folder::new("unsaved");
        let mut source = folder.source();
        let at = XML.find("<r").unwrap();
        let rows = parse(Encoding::Utf8, at as u64, &XML.as_bytes()[at..]);
        let cell = rows[1].cells.iter().find(|c| c.column == "a");
        source
            .edits
            .set_value(Encoding::Utf8, &rows[1], cell, "a", "changed")
            .unwrap();
        source.edits.toggle_deleted(&rows[0]).unwrap();
        let tool = Tool::Replace {
            find: Matcher::new("change", true, false),
            with: "arrange".into(),
            column: None,
        };
        let (new, count) = folder.run(source, tool).unwrap();
        assert_eq!(count, 1);
        assert!(new.contains("<a>arranged</a>"));
        assert_eq!(ids(&new), "234");
    }

    #[test]
    fn renames() {
        let rename = |column: Option<&str>, name: &str| Tool::Rename {
            column: column.map(str::to_owned),
            name: name.into(),
        };
        let (new, _) = run("rename rows", rename(None, "row"));
        let expect = XML.replace("<r ", "<row ").replace("</r>", "</row>");
        assert_eq!(new, expect);
        let (new, count) = run("rename element", rename(Some("a"), "name"));
        assert_eq!(new, XML.replace("a>", "name>"));
        assert_eq!(count, 3);
        let (new, _) = run("rename attribute", rename(Some("@id"), "key"));
        assert_eq!(new, XML.replace("id=", "key="));
        let (new, _) = run("rename deeper", rename(Some("n/@c"), "unit"));
        assert_eq!(new, XML.replace("c=", "unit="));
        let folder = Folder::new("rename wrong");
        assert!(folder.run(folder.source(), rename(None, "1 x")).is_err());
        assert_eq!(folder.files(), 1);
    }

    #[test]
    fn fills_and_removes_columns() {
        let fill = |column: &str, overwrite| Tool::Fill {
            column: column.into(),
            text: "&".into(),
            overwrite,
        };
        let (new, count) = run("fill", fill("n", false));
        assert_eq!(count, 2);
        assert!(new.contains("<a>Y &amp; x</a><n>&amp;</n></r>"));
        assert!(new.contains("<r id=\"3\"><n>&amp;</n></r>"));
        assert!(new.contains("<n>9</n>"));
        let (new, count) = run("overwrite", fill("n", true));
        assert_eq!((new.matches("&amp;</n>").count(), count), (4, 4));
        let (new, _) = run("fill attribute", fill("@z", false));
        assert_eq!(new, XML.replace("<r ", "<r z=\"&amp;\" "));

        let remove = |column: &str| Tool::Remove {
            column: column.into(),
        };
        let (new, count) = run("remove", remove("i"));
        assert_eq!((new, count), (XML.replace("<i><j>x</j></i>", ""), 1));
        let (new, _) = run("remove attribute", remove("n/@c"));
        assert_eq!(new, XML.replace(" c=\"E\"", ""));
    }

    #[test]
    fn filters() {
        let filter = |column: &str, test, keep| Tool::Filter {
            column: Some(column.to_owned()),
            test,
            keep,
        };
        let exact = Test::Matches(Matcher::new("X", false, true));
        let (new, count) = run("filter", filter("a", exact, true));
        assert_eq!((ids(&new).as_str(), count), ("14", 2));
        assert!(new.starts_with("<s><m>1</m><t>\n  <r id=\"1\">"));
        assert!(new.ends_with("</t></s>\n"));
        let (new, _) = run("above", filter("n", Test::Above(9.5), true));
        assert_eq!(ids(&new), "1");
        let (new, _) = run("empty", filter("n", Test::Filled, false));
        assert_eq!(ids(&new), "23");
    }

    #[test]
    fn removes_copies() {
        let (new, count) = run("unique", Tool::Unique { column: some("a") });
        assert_eq!((ids(&new).as_str(), count), ("123", 1));
        let (new, count) = run("unique rows", Tool::Unique { column: None });
        assert_eq!((new.as_str(), count), (XML, 0));
    }

    #[test]
    fn splits_and_joins() {
        let folder = Folder::new("split");
        let (first, count) = folder.run(folder.source(), Tool::Split { rows: 3 }).unwrap();
        assert_eq!(count, 2);
        assert_eq!(ids(&first), "123");
        assert!(first.ends_with("<r id=\"3\"/>\n</t></s>\n"));
        let second = folder.read("out-2.xml");
        assert!(second.starts_with("<s><m>1</m><t>\n  <r id=\"4\">"));
        assert!(second.ends_with("</r>\n</t></s>\n"));
        // The second file exists already.
        assert!(folder.run(folder.source(), Tool::Split { rows: 3 }).is_err());
        assert_eq!(folder.read("out-2.xml"), second);

        let path = folder.0.join("out-1.xml");
        let source = Source {
            stamp: Stamp::of(&path).unwrap(),
            path,
            ..folder.source()
        };
        let files = vec![folder.0.join("in.xml")];
        let (saving, count) = source
            .start(Tool::Join { files }, &folder.0.join("joined.xml"))
            .unwrap();
        saving.finish(false).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 4);
        let joined = folder.read("joined.xml");
        assert_eq!(ids(&joined), "1231234");
        assert!(joined.contains("<r id=\"3\"/>\n  <r id=\"1\">"));
        assert!(joined.ends_with("</r>\n</t></s>\n"));
    }

    #[test]
    fn joins_the_same_table() {
        let folder = Folder::new("same-table");
        let join = |xml: &str| {
            let file = folder.0.join("more.xml");
            std::fs::write(&file, xml).unwrap();
            let files = vec![file];
            folder.run(folder.source(), Tool::Join { files })
        };
        // Its only row has more than one element of a name.
        let (joined, count) = join("<s><t><r id=\"5\"><i/><i/></r></t></s>").unwrap();
        assert_eq!((ids(&joined).as_str(), count), ("12345", 1));
        // Another root element, but the same rows.
        let (joined, count) = join("<x><r id=\"6\"/><r id=\"7\"/></x>").unwrap();
        assert_eq!((ids(&joined).as_str(), count), ("123467", 2));
        assert!(join("<x><y/><y/></x>").is_err());
    }

    #[test]
    fn replacing_keeps_references_of_a_dtd() {
        let find = Matcher::new("x", false, false);
        let row = b"<r a='x &e;'>x &e;\r\n<![CDATA[x &e;]]></r>";
        let Then::Write(new, 3) = replace(Encoding::Utf8, row, &find, "z", None) else {
            panic!("nothing was replaced");
        };
        let new = String::from_utf8(new).unwrap();
        assert!(new.starts_with("<r a='z &e;'>z &e;\r\n"), "{new}");
        assert!(new.ends_with("z &amp;e;</r>"), "{new}");
    }

    #[test]
    fn file_names_in_any_language() {
        for name in ["Größe Übersicht", "订单", "заказы", "طلبات", "u\u{308}ber"] {
            let folder = Folder::new(name);
            let target = folder.0.join(format!("{name}-1.xml"));
            let (saving, _) = folder.source().start(Tool::Split { rows: 3 }, &target).unwrap();
            saving.finish(false).unwrap();
            assert_eq!(ids(&folder.read(&format!("{name}-1.xml"))), "123");
            assert_eq!(ids(&folder.read(&format!("{name}-2.xml"))), "4");
            // The backup and the temporary file are named after it as well.
            let source = Source {
                stamp: Stamp::of(&target).unwrap(),
                path: target.clone(),
                ..folder.source()
            };
            let tool = Tool::Unique { column: some("a") };
            let (saving, _) = source.start(tool, &target).unwrap();
            saving.finish(true).unwrap();
            assert!(folder.0.join(format!("{name}-1.xml.bak")).exists());
        }
    }

    #[test]
    fn sorts() {
        let sort = |column: &str, descending| Tool::Sort {
            column: column.into(),
            descending,
        };
        let (new, count) = run("sort", sort("n", false));
        // Empty ones first, then 9 before 10.
        assert_eq!((ids(&new).as_str(), count), ("2341", 4));
        assert_eq!(new.len(), XML.len());
        assert!(new.ends_with("\n</t></s>\n"));
        let (new, _) = run("sort down", sort("a", true));
        // Equal ones keep their order.
        assert_eq!(ids(&new), "2143");
    }

    #[test]
    fn exports() {
        let (csv, count) = run("csv", Tool::Csv { separator: ',' });
        assert_eq!(count, 4);
        let expect = "\u{feff}@id,a,n/@c,n,i\r\n1,x,E,10,\r\n2,Y & x,,,\r\n3,,,,\r\n4,x,,9,x\r\n";
        assert_eq!(csv, expect);
        let (json, count) = run("json", Tool::Json);
        assert_eq!(count, 4);
        let expect = "[\n{\"@id\":\"1\",\"a\":\"x\",\"n\":{\"@c\":\"E\",\"#text\":\"10\"}},\n\
                      {\"@id\":\"2\",\"a\":\"Y & x\"},\n{\"@id\":\"3\"},\n\
                      {\"@id\":\"4\",\"a\":\"x\",\"n\":\"9\",\"i\":{\"j\":\"x\"}}\n]\n";
        assert_eq!(json, expect);
    }
}
