//! Notes where the rows of a table are, in the background.
//!
//! The index holds one position for about every 64 KB of the file, not one for
//! every row. A 15 GB file needs about 4 MB for it, however many rows it has.

use crate::scan::{Kind, Scanner};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The least distance between two checkpoints.
const SPACING: u64 = 64 * 1024;
/// How much is read at once.
const PIECE: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// The number of the row that starts here.
    pub row: u64,
    pub offset: u64,
}

#[derive(Default)]
struct Found {
    checkpoints: Vec<Checkpoint>,
    rows: u64,
    /// Where the last row ends, once the whole table was read.
    end: Option<u64>,
    /// The file ended before the table did.
    cut_off: bool,
    error: Option<String>,
}

#[derive(Default)]
struct Shared {
    found: Mutex<Found>,
    scanned: AtomicU64,
    cancel: AtomicBool,
}

impl Shared {
    fn found(&self) -> MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The part of the file between two checkpoints.
#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub number: usize,
    pub first_row: u64,
    pub start: u64,
    pub end: u64,
}

/// The rows of one table: the child elements of the element at `offset`.
/// Dropping it stops the work.
pub struct Index {
    shared: Arc<Shared>,
    offset: u64,
    len: u64,
}

impl Index {
    /// Starts reading on a thread of its own.
    pub fn start(path: &Path, offset: u64) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(offset))?;
        let shared = Arc::new(Shared::default());
        shared.scanned.store(offset, Ordering::Relaxed);
        let work = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("index".into())
            .spawn(move || {
                if let Err(error) = find_rows(file, offset, &work) {
                    work.found().error = Some(error.to_string());
                }
            })?;
        Ok(Self {
            shared,
            offset,
            len,
        })
    }

    /// How many rows can be read already. All of them, once `done`.
    pub fn rows(&self) -> u64 {
        let found = self.shared.found();
        match found.end {
            Some(_) => found.rows,
            // The rows after the last checkpoint have no known end yet.
            None => found.checkpoints.last().map_or(0, |c| c.row),
        }
    }

    /// Whether reading has ended, by reaching the end or by an error.
    pub fn done(&self) -> bool {
        let found = self.shared.found();
        found.end.is_some() || found.error.is_some()
    }

    pub fn cut_off(&self) -> bool {
        self.shared.found().cut_off
    }

    pub fn error(&self) -> Option<String> {
        self.shared.found().error.clone()
    }

    /// From 0 to 1, in parts of the file.
    pub fn progress(&self) -> f32 {
        let scanned = self.shared.scanned.load(Ordering::Relaxed);
        let all = self.len.saturating_sub(self.offset).max(1);
        (scanned.saturating_sub(self.offset) as f64 / all as f64) as f32
    }

    /// The bytes the index itself takes.
    pub fn size(&self) -> usize {
        self.shared.found().checkpoints.capacity() * size_of::<Checkpoint>()
    }

    /// The segment that holds `row`, if it was read already.
    pub fn segment(&self, row: u64) -> Option<Segment> {
        let found = self.shared.found();
        let next = found.checkpoints.partition_point(|c| c.row <= row);
        let number = next.checked_sub(1)?;
        let end = match found.checkpoints.get(next) {
            Some(c) => c.offset,
            None if row < found.rows => found.end?,
            None => return None,
        };
        let first = found.checkpoints[number];
        Some(Segment {
            number,
            first_row: first.row,
            start: first.offset,
            end,
        })
    }
}

impl Index {
    /// The segment that holds a position of the file, if it was read already.
    pub fn segment_at(&self, offset: u64) -> Option<Segment> {
        let row = {
            let found = self.shared.found();
            let next = found.checkpoints.partition_point(|c| c.offset <= offset);
            // Before the first row counts as the first row.
            found.checkpoints.get(next.saturating_sub(1))?.row
        };
        self.segment(row)
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
}

fn find_rows(mut file: File, offset: u64, shared: &Shared) -> io::Result<()> {
    let mut scanner = Scanner::new(offset);
    let mut piece = vec![0; PIECE];
    let mut position = offset;
    let mut depth = 0u64;
    let mut rows = 0u64;
    let mut last: Option<u64> = None;
    let mut new = Vec::new();
    loop {
        if shared.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let read = match file.read(&mut piece) {
            Ok(read) => read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if read == 0 {
            let mut found = shared.found();
            found.rows = rows;
            found.end = Some(position);
            found.cut_off = true;
            return Ok(());
        }
        let mut end = None;
        let _ = scanner.feed(&piece[..read], |token| {
            if depth == 1
                && matches!(token.kind, Kind::Open | Kind::Empty)
            {
                if last.is_none_or(|l| token.start - l >= SPACING) {
                    new.push(Checkpoint {
                        row: rows,
                        offset: token.start,
                    });
                    last = Some(token.start);
                }
                rows += 1;
            }
            match token.kind {
                Kind::Open => depth += 1,
                Kind::Close => depth = depth.saturating_sub(1),
                Kind::Empty | Kind::CData | Kind::Other => {}
            }
            let over = depth == 0 && matches!(token.kind, Kind::Close | Kind::Empty);
            if over {
                end = Some(token.start);
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        position += read as u64;
        shared.scanned.store(position, Ordering::Relaxed);
        if !new.is_empty() || end.is_some() {
            let mut found = shared.found();
            found.checkpoints.append(&mut new);
            found.rows = rows;
            found.end = end;
        }
        if end.is_some() {
            return Ok(());
        }
    }
}
