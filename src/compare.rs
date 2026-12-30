//! Compares two files of any size and kind, line by line.
//!
//! Both files are read once, side by side. Equal stretches are skipped as whole
//! blocks. Where the files differ, the lines that follow are searched for the
//! nearest place where they agree again: first close by, then further away, and
//! at last through the rest of both files. Memory use does not depend on the
//! size of the files.

use memchr::{memchr, memchr_iter, memchr2, memchr2_iter, memrchr, memrchr2};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How much is read, and compared, at once.
const BLOCK: usize = 4 * 1024 * 1024;
/// Longer lines are cut into pieces of this size.
const LONGEST: usize = 1024 * 1024;
/// How far ahead to look for the place where the files agree again.
const NEAR: [usize; 4] = [4 << 10, 64 << 10, 1 << 20, 16 << 20];
/// How many lines in a row must agree there.
const NEAR_LINES: usize = 3;
/// The same for the search through the rest of the files.
const FAR_LINES: usize = 8;
/// Only one in so many places is remembered in that search, at first.
const FAR_SAMPLE: u64 = 64;
/// The most places that are remembered of each file. With more, every second
/// one is forgotten, so that memory use has a limit at any file size.
const FAR_SAMPLES: usize = 1 << 20;
/// The most differences that are listed. The rest are only counted.
const LISTED: usize = 1_000_000;

/// Where one line ends and the next begins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    Lines,
    /// Also between two tags, for XML without line breaks.
    Tags,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Ignore spaces at both ends of a line, and the kind of line break.
    pub ignore_space: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Span {
    pub offset: u64,
    pub len: u64,
    /// The number of its first line, from 0.
    pub line: u64,
    pub lines: u64,
}

/// A part of the left file that the right file has something else for. One of
/// the two may be empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Difference {
    pub left: Span,
    pub right: Span,
}

#[derive(Default)]
struct Found {
    differences: Vec<Difference>,
    count: u64,
    took: Option<Duration>,
    error: Option<String>,
}

#[derive(Default)]
struct Shared {
    found: Mutex<Found>,
    read: AtomicU64,
    cancel: AtomicBool,
}

impl Shared {
    fn found(&self) -> MutexGuard<'_, Found> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// A comparison that runs in the background. Dropping it stops the work.
pub struct Comparison {
    shared: Arc<Shared>,
    /// The size of both files together.
    pub size: u64,
    pub split: Split,
}

impl Comparison {
    pub fn start(left: &Path, right: &Path, options: Options) -> io::Result<Self> {
        let size = std::fs::metadata(left)?.len() + std::fs::metadata(right)?.len();
        let split = split_for(&[left, right])?;
        let shared = Arc::new(Shared::default());
        let work = Work {
            paths: [left.to_owned(), right.to_owned()],
            options,
            split,
            shared: Arc::clone(&shared),
        };
        std::thread::Builder::new()
            .name("compare".into())
            .spawn(move || {
                let began = Instant::now();
                let result = work.run();
                let mut found = work.shared.found();
                found.took = Some(began.elapsed());
                found.error = result.err().map(|e| e.to_string());
            })?;
        Ok(Self {
            shared,
            size,
            split,
        })
    }

    /// How long it took, once it has ended.
    pub fn took(&self) -> Option<Duration> {
        self.shared.found().took
    }

    pub fn error(&self) -> Option<String> {
        self.shared.found().error.clone()
    }

    pub fn progress(&self) -> f32 {
        let read = self.shared.read.load(Ordering::Relaxed);
        ((read as f64 / self.size.max(1) as f64) as f32).min(1.0)
    }

    /// How many differences were found so far.
    pub fn count(&self) -> u64 {
        self.shared.found().count
    }

    /// How many of them [`Self::get`] can return.
    pub fn listed(&self) -> usize {
        self.shared.found().differences.len()
    }

    pub fn get(&self, number: usize) -> Option<Difference> {
        self.shared.found().differences.get(number).copied()
    }
}

impl Drop for Comparison {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
}

/// Files with very long lines are split between tags, if they have any.
fn split_for(paths: &[&Path]) -> io::Result<Split> {
    for path in paths {
        let mut start = Vec::new();
        File::open(path)?
            .take(LONGEST as u64)
            .read_to_end(&mut start)?;
        let lines = memchr_iter(b'\n', &start).count() + 1;
        if start.len() / lines > 1024 && memchr::memmem::find(&start, b"><").is_some() {
            return Ok(Split::Tags);
        }
    }
    Ok(Split::Lines)
}

#[derive(Clone, Copy, Debug)]
struct Place {
    offset: u64,
    line: u64,
}

/// A file, read ahead on a thread of its own.
struct Stream {
    blocks: Receiver<io::Result<Vec<u8>>>,
    buffer: Vec<u8>,
    from: usize,
    at: Place,
    /// The part that was passed last did not end where a line ends.
    open_line: bool,
    /// Everything is in the buffer.
    eof: bool,
}

impl Stream {
    fn open(path: &Path, at: Place) -> io::Result<Self> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(at.offset))?;
        let (send, blocks) = sync_channel(2);
        std::thread::Builder::new()
            .name("read".into())
            .spawn(move || {
                loop {
                    let mut block = Vec::with_capacity(BLOCK);
                    let read = (&mut file).take(BLOCK as u64).read_to_end(&mut block);
                    let message = match read {
                        Ok(0) => return,
                        Ok(_) => Ok(block),
                        Err(error) => Err(error),
                    };
                    let failed = message.is_err();
                    if send.send(message).is_err() || failed {
                        return;
                    }
                }
            })?;
        Ok(Self {
            blocks,
            buffer: Vec::new(),
            from: 0,
            at,
            open_line: false,
            eof: false,
        })
    }

    fn data(&self) -> &[u8] {
        &self.buffer[self.from..]
    }

    /// Reads until at least `len` bytes are in the buffer, or all of the file.
    fn fill(&mut self, len: usize) -> io::Result<()> {
        while !self.eof && self.data().len() < len {
            match self.blocks.recv() {
                Ok(block) => {
                    let block = block?;
                    self.buffer.drain(..self.from);
                    self.from = 0;
                    self.buffer.extend_from_slice(&block);
                }
                Err(_) => self.eof = true,
            }
        }
        // Whether the file goes on is only known once the reader has ended.
        Ok(())
    }

    fn pass(&mut self, len: usize, split: Split) {
        if len == 0 {
            return;
        }
        let data = self.data();
        let lines = line_ends(data, len, split);
        let open_line = !ends_line(data, len, split);
        self.from += len;
        self.at.offset += len as u64;
        self.at.line += lines;
        self.open_line = open_line;
    }
}

/// Whether a line ends just before `at`.
fn ends_line(data: &[u8], at: usize, split: Split) -> bool {
    match data[at - 1] {
        b'\n' => true,
        b'>' => split == Split::Tags && data.get(at) == Some(&b'<'),
        _ => false,
    }
}

/// How many lines end in the first `len` bytes.
fn line_ends(data: &[u8], len: usize, split: Split) -> u64 {
    match split {
        Split::Lines => memchr_iter(b'\n', &data[..len]).count() as u64,
        Split::Tags => memchr2_iter(b'\n', b'>', &data[..len])
            .filter(|&i| ends_line(data, i + 1, split))
            .count() as u64,
    }
}

/// The length of the first line, with its line break. `data` must go on for
/// more than [`LONGEST`] bytes, unless the file ends.
fn line_len(data: &[u8], split: Split) -> usize {
    let most = data.len().min(LONGEST);
    match split {
        Split::Lines => memchr(b'\n', &data[..most]).map_or(most, |n| n + 1),
        Split::Tags => {
            let mut from = 0;
            while let Some(n) = memchr2(b'\n', b'>', &data[from..most]) {
                from += n + 1;
                if ends_line(data, from, split) {
                    return from;
                }
            }
            most
        }
    }
}

/// Where the last line ends in the first `same` bytes, which both files share.
fn last_line_end(data: &[u8], same: usize, split: Split) -> usize {
    let end = match split {
        Split::Lines => memrchr(b'\n', &data[..same]).map(|n| n + 1),
        Split::Tags => {
            let mut to = same;
            loop {
                match memrchr2(b'\n', b'>', &data[..to]) {
                    // The byte after `>` must be shared as well.
                    Some(n) if ends_line(&data[..same], n + 1, split) => break Some(n + 1),
                    Some(n) => to = n,
                    None => break None,
                }
            }
        }
    };
    end.unwrap_or(same / LONGEST * LONGEST)
}

/// How many bytes are the same at the start of both.
fn same_start(a: &[u8], b: &[u8]) -> usize {
    const STEP: usize = 4096;
    let len = a.len().min(b.len());
    let mut at = 0;
    while at + STEP <= len && a[at..at + STEP] == b[at..at + STEP] {
        at += STEP;
    }
    let rest = a[at..len].iter().zip(&b[at..len]);
    at + rest.take_while(|(x, y)| x == y).count()
}

/// Fast rather than strong: what it finds is compared byte by byte later.
fn hash(bytes: &[u8]) -> u64 {
    const K: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = bytes.len() as u64 ^ K;
    let (words, rest) = bytes.as_chunks::<8>();
    for word in words {
        h = mix(h, u64::from_le_bytes(*word));
    }
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    mix(h, u64::from_le_bytes(last))
}

fn mix(h: u64, value: u64) -> u64 {
    let h = (h ^ value).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    h ^ (h >> 32)
}

struct Work {
    paths: [PathBuf; 2],
    options: Options,
    split: Split,
    shared: Arc<Shared>,
}

impl Work {
    fn run(&self) -> io::Result<()> {
        let split = self.split;
        let start = Place { offset: 0, line: 0 };
        let mut left = Stream::open(&self.paths[0], start)?;
        let mut right = Stream::open(&self.paths[1], start)?;
        while !self.shared.cancelled() {
            left.fill(BLOCK)?;
            right.fill(BLOCK)?;
            let read = left.at.offset + right.at.offset;
            self.shared.read.store(read, Ordering::Relaxed);
            let (a, b) = (left.data(), right.data());
            if a.is_empty() && b.is_empty() {
                break;
            }
            let skip = last_line_end(a, same_start(a, b), split);
            if skip > 0 {
                left.pass(skip, split);
                right.pass(skip, split);
                continue;
            }
            let (from_a, from_b) = (left.at, right.at);
            if !a.is_empty() && !b.is_empty() {
                let (len_a, len_b) = (line_len(a, split), line_len(b, split));
                if self.equal(&a[..len_a], &b[..len_b]) {
                    left.pass(len_a, split);
                    right.pass(len_b, split);
                    continue;
                }
                if let Some((len_a, len_b)) = self.near(&mut left, &mut right)? {
                    left.pass(len_a, split);
                    right.pass(len_b, split);
                    self.report((from_a, from_b), (&left, &right));
                    continue;
                }
                if let Some(found) = self.far(from_a, from_b)? {
                    let (to_a, to_b) = self.back_up((from_a, from_b), found)?;
                    left = Stream::open(&self.paths[0], to_a)?;
                    right = Stream::open(&self.paths[1], to_b)?;
                    self.report((from_a, from_b), (&left, &right));
                    continue;
                }
            }
            // Nothing in the rest of the files agrees.
            self.pass_rest(&mut left)?;
            self.pass_rest(&mut right)?;
            if !self.shared.cancelled() {
                self.report((from_a, from_b), (&left, &right));
            }
            break;
        }
        Ok(())
    }

    fn equal(&self, a: &[u8], b: &[u8]) -> bool {
        a == b || (self.options.ignore_space && a.trim_ascii() == b.trim_ascii())
    }

    fn line_hash(&self, line: &[u8]) -> u64 {
        hash(if self.options.ignore_space {
            line.trim_ascii()
        } else {
            line
        })
    }

    fn report(&self, from: (Place, Place), to: (&Stream, &Stream)) {
        let span = |from: Place, to: &Stream| {
            let len = to.at.offset - from.offset;
            Span {
                offset: from.offset,
                len,
                line: from.line,
                lines: to.at.line - from.line + u64::from(len > 0 && to.open_line),
            }
        };
        let mut found = self.shared.found();
        found.count += 1;
        if found.differences.len() < LISTED {
            found.differences.push(Difference {
                left: span(from.0, to.0),
                right: span(from.1, to.1),
            });
        }
    }

    fn pass_rest(&self, stream: &mut Stream) -> io::Result<()> {
        while !self.shared.cancelled() {
            stream.fill(BLOCK)?;
            let len = stream.data().len();
            if len == 0 {
                break;
            }
            // Whether a line ends at the last byte may depend on the next one.
            stream.pass(if stream.eof { len } else { len - 1 }, self.split);
        }
        Ok(())
    }

    /// Finds how much to pass in both files until they agree again.
    fn near(&self, left: &mut Stream, right: &mut Stream) -> io::Result<Option<(usize, usize)>> {
        for limit in NEAR {
            left.fill(limit + LONGEST + 1)?;
            right.fill(limit + LONGEST + 1)?;
            let a = self.lines(left.data(), limit);
            let b = self.lines(right.data(), limit);
            let mut best = nearest(&a, &b, NEAR_LINES);
            let end = |stream: &Stream, lines: &[Line]| {
                stream.eof && lines.last().map_or(0, |l| l.end) == stream.data().len()
            };
            if best.is_none() && end(left, &a) && end(right, &b) {
                // Few lines are left. One that agrees will do.
                best = nearest(&a, &b, 1).or(Some((a.len(), b.len())));
            }
            if let Some((mut i, mut j)) = best {
                // Fewer lines than were asked for may agree before it.
                let (x, y) = (left.data(), right.data());
                while i > 0
                    && j > 0
                    && self.equal(&x[a[i - 1].start..a[i - 1].end], &y[b[j - 1].start..b[j - 1].end])
                {
                    i -= 1;
                    j -= 1;
                }
                let len = |lines: &[Line], n: usize| if n == 0 { 0 } else { lines[n - 1].end };
                return Ok(Some((len(&a, i), len(&b, j))));
            }
        }
        Ok(None)
    }

    /// The lines that start in the first `limit` bytes.
    fn lines(&self, data: &[u8], limit: usize) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut start = 0;
        while start < limit.min(data.len()) {
            let end = start + line_len(&data[start..], self.split);
            lines.push(Line {
                start,
                end,
                hash: self.line_hash(&data[start..end]),
            });
            start = end;
        }
        lines
    }

    /// Searches the rest of both files, for blocks of any size that were added
    /// or removed. Remembers samples only, chosen by their content, so that
    /// both files give the same ones.
    fn far(&self, left: Place, right: Place) -> io::Result<Option<(Place, Place)>> {
        struct Side {
            stream: Stream,
            recent: VecDeque<(u64, Place)>,
            samples: HashMap<u64, Place>,
        }
        let side = |path: &Path, at: Place| -> io::Result<Side> {
            Ok(Side {
                stream: Stream::open(path, at)?,
                recent: VecDeque::with_capacity(FAR_LINES + 1),
                samples: HashMap::new(),
            })
        };
        let mut sides = [side(&self.paths[0], left)?, side(&self.paths[1], right)?];
        let mut ended = [false; 2];
        let mut sample = FAR_SAMPLE;
        while ended != [true; 2] {
            for turn in 0..2 {
                if self.shared.cancelled() {
                    return Ok(None);
                }
                let [first, second] = &mut sides;
                let (own, other) = if turn == 0 {
                    (first, &*second)
                } else {
                    (second, &*first)
                };
                own.stream.fill(BLOCK)?;
                ended[turn] = own.stream.data().is_empty();
                // Leaves enough in the buffer to see a whole line.
                let stop = if own.stream.eof { 0 } else { LONGEST + 1 };
                while own.stream.data().len() > stop {
                    let data = own.stream.data();
                    let len = line_len(data, self.split);
                    let line = self.line_hash(&data[..len]);
                    own.recent.push_back((line, own.stream.at));
                    own.stream.pass(len, self.split);
                    if own.recent.len() > FAR_LINES {
                        own.recent.pop_front();
                    }
                    if own.recent.len() < FAR_LINES {
                        continue;
                    }
                    let key = own.recent.iter().fold(0, |h, (line, _)| mix(h, *line));
                    if !(key >> 7).is_multiple_of(sample) {
                        continue;
                    }
                    let here = own.recent[0].1;
                    if let Some(&there) = other.samples.get(&key) {
                        let (a, b) = if turn == 0 { (here, there) } else { (there, here) };
                        if a.offset > left.offset || b.offset > right.offset {
                            return Ok(Some((a, b)));
                        }
                    }
                    own.samples.entry(key).or_insert(here);
                }
                // Both files forget the same places, so what is left still meets.
                while sides.iter().any(|s| s.samples.len() > FAR_SAMPLES) {
                    sample *= 2;
                    for side in &mut sides {
                        side.samples
                            .retain(|key, _| (key >> 7).is_multiple_of(sample));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Goes back from a place that [`Self::far`] found, over the lines before
    /// it that agree too.
    fn back_up(&self, from: (Place, Place), to: (Place, Place)) -> io::Result<(Place, Place)> {
        let (a, b) = to;
        let most = (a.offset - from.0.offset).min(b.offset - from.1.offset);
        let len = most.min(LONGEST as u64) as usize;
        // With the bytes before and after, which can decide where a line ends.
        // The start of a file counts as the end of a line.
        let read = |path: &Path, offset: u64| -> io::Result<Vec<u8>> {
            let mut file = File::open(path)?;
            let from = offset - len as u64;
            let mut bytes = Vec::new();
            if from == 0 {
                bytes.push(b'\n');
            }
            file.seek(SeekFrom::Start(from.saturating_sub(1)))?;
            file.take(len as u64 + 2 - bytes.len() as u64)
                .read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        let (x, y) = (read(&self.paths[0], a.offset)?, read(&self.paths[1], b.offset)?);
        let end = len + 1;
        if x.len() < end || y.len() < end {
            return Ok(to);
        }
        let pairs = x[1..end].iter().rev().zip(y[1..end].iter().rev());
        let same = pairs.take_while(|(x, y)| x == y).count();
        // A line has to start there in both.
        let starts = |at: usize| ends_line(&x, at, self.split) && ends_line(&y, at, self.split);
        let Some(start) = (end - same..end).find(|&at| starts(at)) else {
            return Ok(to);
        };
        let lines = line_ends(&x[start..], end - start, self.split);
        let back = |place: Place| Place {
            offset: place.offset - (end - start) as u64,
            line: place.line - lines,
        };
        Ok((back(a), back(b)))
    }
}

struct Line {
    start: usize,
    end: usize,
    hash: u64,
}

/// The first place where so many lines agree, by how far it is in both.
fn nearest(a: &[Line], b: &[Line], count: usize) -> Option<(usize, usize)> {
    let mut places = HashMap::with_capacity(b.len());
    for (j, lines) in b.windows(count).enumerate() {
        places.entry(together(lines)).or_insert(j);
    }
    let mut best: Option<(usize, usize)> = None;
    for (i, lines) in a.windows(count).enumerate() {
        if best.is_some_and(|(x, y)| i >= x + y) {
            break;
        }
        if let Some(&j) = places.get(&together(lines))
            && i + j > 0
            && best.is_none_or(|(x, y)| i + j < x + y)
        {
            best = Some((i, j));
        }
    }
    best
}

fn together(lines: &[Line]) -> u64 {
    lines.iter().fold(0, |h, line| mix(h, line.hash))
}

/// The text of a difference in one file, with a few lines around it.
#[derive(Debug, Default)]
pub struct Excerpt {
    pub before: Vec<String>,
    pub lines: Vec<String>,
    pub after: Vec<String>,
    /// There is more than what was read.
    pub cut: bool,
}

/// Reads what is shown of a difference.
pub fn excerpt(path: &Path, span: Span, split: Split) -> io::Result<Excerpt> {
    const AROUND: u64 = 16 * 1024;
    const MOST: u64 = 128 * 1024;
    const LINES: usize = 3;
    let mut file = File::open(path)?;
    let mut read = |offset: u64, len: u64| -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(offset))?;
        (&mut file).take(len).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let from = span.offset.saturating_sub(AROUND);
    let mut before = texts(&read(from, span.offset - from)?, split);
    if from > 0 && !before.is_empty() {
        // Its start is missing.
        before.remove(0);
    }
    before.drain(..before.len().saturating_sub(LINES));
    let lines = texts(&read(span.offset, span.len.min(MOST))?, split);
    let mut after = texts(&read(span.offset + span.len, AROUND)?, split);
    after.truncate(LINES);
    Ok(Excerpt {
        before,
        lines,
        after,
        cut: span.len > MOST,
    })
}

fn texts(mut data: &[u8], split: Split) -> Vec<String> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let (line, rest) = data.split_at(line_len(data, split));
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        out.push(String::from_utf8_lossy(line).into_owned());
        data = rest;
    }
    out
}

/// Puts the lines of a difference side by side. Lines that agree, by `same`,
/// share a row. Others are paired in order.
pub fn align(
    left: usize,
    right: usize,
    same: impl Fn(usize, usize) -> bool,
) -> Vec<(Option<usize>, Option<usize>)> {
    // The longest common lines of what follows, for differences of modest size.
    let width = right + 1;
    let small = left.saturating_mul(right) <= 1_000_000;
    let mut common = vec![0u32; if small { (left + 1) * width } else { 0 }];
    if small {
        for i in (0..left).rev() {
            for j in (0..right).rev() {
                common[i * width + j] = if same(i, j) {
                    common[(i + 1) * width + j + 1] + 1
                } else {
                    common[(i + 1) * width + j].max(common[i * width + j + 1])
                };
            }
        }
    }
    let mut rows = Vec::new();
    // Where the lines start that do not agree and have no row yet.
    let (mut from_i, mut from_j) = (0, 0);
    let pair = |rows: &mut Vec<_>, a: std::ops::Range<usize>, b: std::ops::Range<usize>| {
        for n in 0..a.len().max(b.len()) {
            let of = |r: &std::ops::Range<usize>| (n < r.len()).then(|| r.start + n);
            rows.push((of(&a), of(&b)));
        }
    };
    let (mut i, mut j) = (0, 0);
    while small && i < left && j < right {
        if same(i, j) {
            pair(&mut rows, from_i..i, from_j..j);
            rows.push((Some(i), Some(j)));
            i += 1;
            j += 1;
            (from_i, from_j) = (i, j);
        } else if common[(i + 1) * width + j] >= common[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pair(&mut rows, from_i..left, from_j..right);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(content: &[u8]) -> Self {
            static NUMBER: AtomicU64 = AtomicU64::new(0);
            let number = NUMBER.fetch_add(1, Ordering::Relaxed);
            let name = format!("xml-editor-compare-{}-{number}", std::process::id());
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

    fn compare(a: &[u8], b: &[u8], options: Options) -> Vec<Difference> {
        let (left, right) = (Temp::new(a), Temp::new(b));
        let comparison = Comparison::start(&left.0, &right.0, options).unwrap();
        let began = Instant::now();
        while comparison.took().is_none() {
            assert!(began.elapsed() < Duration::from_secs(60), "comparison hangs");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(comparison.error(), None);
        let found = comparison.shared.found();
        assert_eq!(found.count, found.differences.len() as u64);
        found.differences.clone()
    }

    /// Outside of the differences, the files must be the same.
    fn check(a: &[u8], b: &[u8]) -> Vec<Difference> {
        let found = compare(a, b, Options::default());
        let (mut i, mut j) = (0, 0);
        for d in &found {
            let (x, y) = (d.left.offset as usize, d.right.offset as usize);
            assert!(a[i..x] == b[j..y], "a difference before {d:?} was missed");
            i = x + d.left.len as usize;
            j = y + d.right.len as usize;
            assert!(a[x..i] != b[y..j], "{d:?} is not a difference");
        }
        assert!(a[i..] == b[j..], "a difference at the end was missed");
        found
    }

    fn numbered(range: std::ops::Range<u64>) -> Vec<u8> {
        let lines = range.map(|i| format!("line {i} of this file\n"));
        lines.collect::<String>().into_bytes()
    }

    #[test]
    fn equal_files() {
        for text in ["", "a", "a\n", "a\nb"] {
            assert!(check(text.as_bytes(), text.as_bytes()).is_empty());
        }
        let long = numbered(0..500_000);
        assert!(check(&long, &long).is_empty());
    }

    #[test]
    fn finds_lines() {
        let a = b"one\ntwo\nthree\nfour\nfive\nsix\nseven\n";
        let b = b"one\n2\nthree\nfour\nfive\nsix\nnew\nseven\n";
        let found = check(a, b);
        assert_eq!(found.len(), 2);
        let two = Span { offset: 4, len: 4, line: 1, lines: 1 };
        assert_eq!(found[0].left, two);
        assert_eq!(found[0].right, Span { len: 2, ..two });
        assert_eq!(found[1].left.lines, 0);
        assert_eq!((found[1].right.line, found[1].right.lines), (6, 1));
    }

    #[test]
    fn ends_of_files() {
        assert_eq!(check(b"", b"a\nb").len(), 1);
        assert_eq!(check(b"", b"a\nb")[0].right.lines, 2);
        assert_eq!(check(b"a\nb\n", b"a\n").len(), 1);
        assert_eq!(check(b"a\nb", b"a\nc").len(), 1);
        assert_eq!(check(b"a", b"a\n").len(), 1);
    }

    #[test]
    fn spaces_can_be_ignored() {
        let (a, b) = (b"a\r\n  b\r\nc", b"a\nb  \nc\n");
        assert!(compare(a, b, Options { ignore_space: true }).is_empty());
        assert!(!check(a, b).is_empty());
    }

    #[test]
    fn a_large_block_was_added() {
        // 40 MB, which is more than the search close by covers.
        let a = numbered(0..100_000);
        let mut b = numbered(0..50_000);
        b.extend((0..1_600_000).flat_map(|i| format!("this is new, {i}\n").into_bytes()));
        b.extend(numbered(50_000..100_000));
        let found = check(&a, &b);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].left.lines, found[0].right.lines), (0, 1_600_000));
    }

    #[test]
    fn nothing_agrees() {
        let a = numbered(0..1_000_000);
        let b: Vec<u8> = (0..1_000_000)
            .flat_map(|i| format!("other {i}\n").into_bytes())
            .collect();
        let found = check(&a, &b);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].left.lines, found[0].right.lines), (1_000_000, 1_000_000));
    }

    #[test]
    fn xml_in_one_line() {
        let xml = |changed: u32| {
            let rows = (0..50_000).map(|i| {
                let value = if i == changed { 0 } else { i + 1 };
                format!("<r><id>{i}</id><v>{value}</v></r>")
            });
            format!("<t>{}</t>", rows.collect::<String>()).into_bytes()
        };
        let found = check(&xml(100), &xml(40_000));
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].left.lines, 1);
    }

    #[test]
    fn a_long_line_without_tags() {
        let mut a = vec![b'x'; 9_000_000];
        let same = a.clone();
        assert!(check(&a, &same).is_empty());
        a[5_000_000] = b'y';
        assert!(!check(&a, &same).is_empty());
    }

    #[test]
    fn random_edits() {
        let mut seed = 7u64;
        let mut random = move |below: u64| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) % below
        };
        for round in 0..300 {
            // Few different lines, so that many of them repeat.
            let lines: Vec<u64> = (0..random(400)).map(|_| random(20)).collect();
            let mut other = lines.clone();
            for _ in 0..random(12) {
                let at = random(other.len() as u64 + 1) as usize;
                match random(3) {
                    0 => other.insert(at, random(20)),
                    1 if at < other.len() => drop(other.remove(at)),
                    _ if at < other.len() => other[at] = random(20),
                    _ => {}
                }
            }
            let text = |lines: &[u64], end: &str| {
                let lines: Vec<String> = lines.iter().map(u64::to_string).collect();
                (lines.join("\n") + end).into_bytes()
            };
            let end = if round % 2 == 0 { "\n" } else { "" };
            check(&text(&lines, end), &text(&other, "\n"));
        }
    }

    #[test]
    fn lines_side_by_side() {
        let (a, b) = (["a", "x", "b", "c"], ["a", "b", "y", "z", "c"]);
        assert_eq!(
            align(a.len(), b.len(), |i, j| a[i] == b[j]),
            [
                (Some(0), Some(0)),
                (Some(1), None),
                (Some(2), Some(1)),
                (None, Some(2)),
                (None, Some(3)),
                (Some(3), Some(4)),
            ]
        );
        assert_eq!(align(1, 2, |_, _| false), [(Some(0), Some(0)), (None, Some(1))]);
    }

    #[test]
    fn excerpts() {
        let file = Temp::new(b"1\n2\n3\n4\n5\n6\n7\n8\n");
        let span = Span { offset: 8, len: 2, line: 4, lines: 1 };
        let text = excerpt(&file.0, span, Split::Lines).unwrap();
        assert_eq!(text.before, ["2", "3", "4"]);
        assert_eq!(text.lines, ["5"]);
        assert_eq!(text.after, ["6", "7", "8"]);
        assert!(!text.cut);
    }
}
