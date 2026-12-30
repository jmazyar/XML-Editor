//! Sorts the rows of a table that may be larger than the memory.
//!
//! As many rows as fit are sorted at once and put into a temporary file. Then
//! these runs are read together, and the least row of all is written each time.

use crate::rows::Encoding;
use crate::save::{Temporary, beside};
use crate::stream::Rows;
use crate::tools::{Counted, value_of};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as Atomic};

/// How many bytes of rows are sorted at once.
const RUN: usize = if cfg!(test) { 60 } else { 64 * 1024 * 1024 };
/// What a row in memory takes up besides its bytes, about.
const EXTRA: usize = if cfg!(test) { 0 } else { size_of::<(Key, Vec<u8>)>() + 16 };
/// How many bytes of all runs together are read ahead, and the least of one.
const AHEAD: u64 = if cfg!(test) { 32 } else { 64 * 1024 * 1024 };
const LEAST: u64 = if cfg!(test) { 16 } else { 16 * 1024 };

/// Rows without a value go first, then numbers, then text.
#[derive(Clone, Debug, PartialEq)]
enum Key {
    Empty,
    /// Long whole numbers, such as those of orders, need the second one.
    Number(f64, i128),
    /// In small letters.
    Text(String),
}

impl Key {
    fn new(text: &str) -> Self {
        let text = text.trim();
        if text.is_empty() {
            return Self::Empty;
        }
        // Not "inf" or "nan", which are read as numbers too.
        let digits = text.trim_start_matches(['-', '+', '.']);
        if digits.starts_with(|c: char| c.is_ascii_digit())
            && let Ok(number) = text.parse::<f64>()
        {
            return Self::Number(number, text.parse().unwrap_or(0));
        }
        Self::Text(text.to_lowercase())
    }

    fn compare(&self, other: &Self) -> Ordering {
        let kind = |key: &Self| match key {
            Self::Empty => 0,
            Self::Number(..) => 1,
            Self::Text(_) => 2,
        };
        match (self, other) {
            (Self::Number(a, long_a), Self::Number(b, long_b)) => {
                a.total_cmp(b).then(long_a.cmp(long_b))
            }
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            _ => kind(self).cmp(&kind(other)),
        }
    }
}

fn compare(a: &Key, b: &Key, descending: bool) -> Ordering {
    if descending { b.compare(a) } else { a.compare(b) }
}

/// The rows that were sorted together, in the temporary file.
struct Run {
    at: u64,
    end: u64,
    buffer: Vec<u8>,
    used: usize,
    /// How much is read at once.
    piece: u64,
}

impl Run {
    /// The next `len` bytes.
    fn take(&mut self, file: &mut File, len: usize) -> io::Result<&[u8]> {
        if self.buffer.len() - self.used < len {
            self.buffer.drain(..self.used);
            self.used = 0;
            let missing = (len - self.buffer.len()) as u64;
            let read = missing.max(self.piece).min(self.end - self.at);
            file.seek(SeekFrom::Start(self.at))?;
            self.at += file.take(read).read_to_end(&mut self.buffer)? as u64;
            if self.buffer.len() < len {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
        }
        self.used += len;
        Ok(&self.buffer[self.used - len..self.used])
    }

    fn next(&mut self, file: &mut File) -> io::Result<Option<Vec<u8>>> {
        if self.at == self.end && self.used == self.buffer.len() {
            return Ok(None);
        }
        let mut len = [0; 8];
        len.copy_from_slice(self.take(file, 8)?);
        let row = self.take(file, u64::from_le_bytes(len) as usize)?;
        Ok(Some(row.to_vec()))
    }
}

/// The next row of a run. The greatest one is written first.
struct Next {
    key: Key,
    row: Vec<u8>,
    run: usize,
    descending: bool,
}

impl Ord for Next {
    fn cmp(&self, other: &Self) -> Ordering {
        compare(&other.key, &self.key, self.descending).then(other.run.cmp(&self.run))
    }
}

impl PartialOrd for Next {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Next {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Next {}

/// The temporary file. It is closed before it is removed.
struct Spill {
    file: File,
    runs: Vec<Run>,
    len: u64,
    _path: Temporary,
}

pub(crate) struct Sorter<'a, 'b> {
    out: &'a mut Counted<'b>,
    temporary: PathBuf,
    encoding: Encoding,
    column: String,
    descending: bool,
    rows: Vec<(Key, Vec<u8>)>,
    /// The bytes in `rows`.
    size: usize,
    spill: Option<Spill>,
    /// What followed the last row, and the space between two rows.
    gap: Vec<u8>,
    between: Option<Vec<u8>>,
    /// Between the first and the last row.
    inside: bool,
    /// Gets how much of the result is written, up to 1.
    progress: &'a dyn Fn(f64) -> bool,
    count: &'a AtomicU64,
}

impl<'a, 'b> Sorter<'a, 'b> {
    pub fn new(
        out: &'a mut Counted<'b>,
        target: &Path,
        (encoding, column, descending): (Encoding, String, bool),
        progress: &'a dyn Fn(f64) -> bool,
        count: &'a AtomicU64,
    ) -> Self {
        Self {
            out,
            temporary: beside(target, &format!(".{}.sort.tmp", std::process::id())),
            encoding,
            column,
            descending,
            rows: Vec::new(),
            size: 0,
            spill: None,
            gap: Vec::new(),
            between: None,
            inside: false,
            progress,
            count,
        }
    }

    fn sort(&mut self) {
        let descending = self.descending;
        // Equal ones keep their order.
        self.rows.sort_by(|(a, _), (b, _)| compare(a, b, descending));
    }

    /// Moves the rows to the temporary file.
    fn spill(&mut self) -> io::Result<()> {
        self.sort();
        let spill = match &mut self.spill {
            Some(spill) => spill,
            none => {
                let mut options = OpenOptions::new();
                options.read(true).write(true).create_new(true);
                none.insert(Spill {
                    file: options.open(&self.temporary)?,
                    runs: Vec::new(),
                    len: 0,
                    _path: Temporary(self.temporary.clone()),
                })
            }
        };
        let start = spill.len;
        let mut out = BufWriter::with_capacity(1024 * 1024, &spill.file);
        for (_, row) in self.rows.drain(..) {
            out.write_all(&(row.len() as u64).to_le_bytes())?;
            out.write_all(&row)?;
            spill.len += 8 + row.len() as u64;
        }
        out.flush()?;
        drop(out);
        spill.runs.push(Run {
            at: start,
            end: spill.len,
            buffer: Vec::new(),
            used: 0,
            piece: LEAST,
        });
        self.size = 0;
        Ok(())
    }

    fn write(&mut self, row: &[u8], between: Option<&[u8]>) -> io::Result<()> {
        self.count.fetch_add(1, Atomic::Relaxed);
        if let Some(between) = between {
            self.out.put(between)?;
        }
        self.out.put(row)
    }

    /// Writes the rows of all runs.
    fn merge(&mut self, spill: Spill, between: &[u8]) -> io::Result<()> {
        let (encoding, descending) = (self.encoding, self.descending);
        let column = self.column.clone();
        // Dropped last, when the file is closed.
        let _temporary = spill._path;
        let (mut file, mut runs, len) = (spill.file, spill.runs, spill.len);
        let number = runs.len();
        for run in &mut runs {
            run.piece = (AHEAD / number as u64).max(LEAST);
        }
        let mut read = |run: usize| -> io::Result<Option<Next>> {
            let row = runs[run].next(&mut file)?;
            Ok(row.map(|row| Next {
                key: Key::new(&value_of(encoding, &row, &column)),
                row,
                run,
                descending,
            }))
        };
        let mut heap = BinaryHeap::new();
        for run in 0..number {
            heap.extend(read(run)?);
        }
        let mut done = 0;
        // The next row of the same run goes to its place, which is often the same.
        while let Some(mut next) = heap.peek_mut() {
            self.write(&next.row, (done > 0).then_some(between))?;
            done += 8 + next.row.len() as u64;
            if !(self.progress)(done as f64 / len as f64) {
                return Err(io::Error::other("Stopped."));
            }
            match read(next.run)? {
                Some(new) => *next = new,
                None => {
                    PeekMut::pop(next);
                }
            }
        }
        Ok(())
    }
}

impl Rows for Sorter<'_, '_> {
    fn outside(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.inside {
            self.gap.extend_from_slice(bytes);
            return Ok(());
        }
        self.out.put(bytes)
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        // A comment before a row moves with it.
        let comment = self.gap.trim_ascii_start();
        if self.inside && self.between.is_none() {
            let space = self.gap.len() - comment.len();
            self.between = Some(self.gap[..space].to_vec());
        }
        let row = [comment, bytes].concat();
        self.gap.clear();
        self.inside = true;
        self.size += row.len() + EXTRA;
        let key = Key::new(&value_of(self.encoding, bytes, &self.column));
        self.rows.push((key, row));
        if self.size >= RUN {
            self.spill()?;
        }
        Ok(())
    }

    fn end(&mut self) -> io::Result<()> {
        let between = self.between.take().unwrap_or_else(|| b"\n".to_vec());
        if self.spill.is_some() && !self.rows.is_empty() {
            self.spill()?;
        }
        match self.spill.take() {
            Some(spill) => self.merge(spill, &between)?,
            None => {
                self.sort();
                for (n, (_, row)) in std::mem::take(&mut self.rows).iter().enumerate() {
                    self.write(row, (n > 0).then_some(&between[..]))?;
                }
            }
        }
        self.inside = false;
        self.out.put(&self.gap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_in_order() {
        let sorted = [
            "", "-5", "0.5", "9", "10", "90071992547409921", "90071992547409923", "-", "Abc",
            "abd", "inf",
        ];
        for pair in sorted.windows(2) {
            let [a, b] = [Key::new(pair[0]), Key::new(pair[1])];
            assert_eq!(a.compare(&b), Ordering::Less, "{pair:?}");
            assert_eq!(compare(&a, &b, true), Ordering::Greater, "{pair:?}");
        }
        assert_eq!(Key::new("ABC").compare(&Key::new("abc")), Ordering::Equal);
    }
}
