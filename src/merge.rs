//! Changes two compared files where they differ: takes over what the other
//! file has, or new text.
//!
//! Only the choice is kept, never the content of a file. So a difference of
//! many gigabytes can be taken over as well.

use crate::compare::{Difference, Span};
use crate::save::{Saving, Stamp, copy};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// What a file gets in place of its side of a difference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum New {
    /// What the other file has there.
    Other,
    Text(Vec<u8>),
}

type Changes = BTreeMap<usize, (Difference, New)>;

/// The changes to both files, left and right, by the number of the difference.
#[derive(Default)]
pub struct Merge {
    sides: [Changes; 2],
}

fn span(difference: &Difference, side: usize) -> Span {
    [difference.left, difference.right][side]
}

impl Merge {
    pub fn is_empty(&self) -> bool {
        self.sides.iter().all(BTreeMap::is_empty)
    }

    /// How many differences are changed in a file.
    pub fn count(&self, side: usize) -> usize {
        self.sides[side].len()
    }

    pub fn get(&self, side: usize, number: usize) -> Option<&New> {
        self.sides[side].get(&number).map(|(_, new)| new)
    }

    /// Changes one file at a difference, and leaves the other one as it is.
    pub fn set(&mut self, side: usize, number: usize, difference: Difference, new: New) {
        self.sides[1 - side].remove(&number);
        self.sides[side].insert(number, (difference, new));
    }

    pub fn undo(&mut self, number: usize) {
        for side in &mut self.sides {
            side.remove(&number);
        }
    }

    pub fn clear(&mut self) {
        self.sides = Default::default();
    }

    /// Starts to write the files that have changes. All of them must be
    /// written before the first one is finished, because each may need the
    /// other as it was.
    pub fn save(&self, paths: [&Path; 2], stamps: [Stamp; 2]) -> io::Result<Vec<Saving>> {
        let mut out = Vec::new();
        for side in 0..2 {
            if self.sides[side].is_empty() {
                continue;
            }
            let changes = self.sides[side].clone();
            let (path, other) = (paths[side].to_owned(), paths[1 - side].to_owned());
            let (stamp, other_stamp) = (stamps[side], stamps[1 - side]);
            other_stamp.check(&other)?;
            out.push(Saving::start_with(
                paths[side],
                stamp,
                paths[side],
                move |out, progress| {
                    let mut file = File::open(&path)?;
                    let mut from = File::open(&other)?;
                    let written = write(
                        &changes,
                        side,
                        (&mut file, stamp.len),
                        &mut from,
                        out,
                        progress,
                    )?;
                    // What was taken over must not be half old and half new.
                    other_stamp.check(&other)?;
                    Ok(written)
                },
            )?);
        }
        Ok(out)
    }
}

fn write(
    changes: &Changes,
    side: usize,
    (file, len): (&mut File, u64),
    other: &mut File,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<u64> {
    let mut written = 0;
    let mut at = 0;
    for (difference, new) in changes.values() {
        let old = span(difference, side);
        written += copy(file, at..old.offset, out, progress)?;
        let theirs = span(difference, 1 - side);
        let adds = match new {
            New::Other => theirs.len > 0,
            New::Text(text) => !text.is_empty(),
        };
        // The last line may lack the line break that the other file has there.
        if adds
            && old.offset == len
            && byte_before(file, len)?.is_some_and(|byte| byte != b'\n')
            && byte_before(other, theirs.offset)? == Some(b'\n')
        {
            out.write_all(b"\n")?;
            written += 1;
        }
        match new {
            New::Other => {
                let from = theirs.offset..theirs.offset + theirs.len;
                written += copy(other, from, out, &mut |_| progress(old.offset))?;
            }
            New::Text(text) => {
                out.write_all(text)?;
                written += text.len() as u64;
            }
        }
        at = old.offset + old.len;
    }
    written += copy(file, at..len, out, progress)?;
    Ok(written)
}

fn byte_before(file: &mut File, at: u64) -> io::Result<Option<u8>> {
    if at == 0 {
        return Ok(None);
    }
    let mut byte = [0];
    file.seek(SeekFrom::Start(at - 1))?;
    file.read_exact(&mut byte)?;
    Ok(Some(byte[0]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::{Comparison, Options};
    use std::path::PathBuf;
    use std::time::Duration;

    const LEFT: &str = "a\nb\nc\nd\ne\nf\ng\n";
    const RIGHT: &str = "a\nB\nc\nd\ne\nnew\nf\ng\nend\n";

    struct Pair([PathBuf; 2]);

    impl Pair {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir();
            let paths = ["left", "right"].map(|side| {
                let name = format!("xml-editor-merge-{}-{name}-{side}", std::process::id());
                folder.join(name)
            });
            std::fs::write(&paths[0], LEFT).unwrap();
            std::fs::write(&paths[1], RIGHT).unwrap();
            Self(paths)
        }

        fn differences(&self) -> Vec<Difference> {
            let comparison =
                Comparison::start(&self.0[0], &self.0[1], Options::default()).unwrap();
            while comparison.took().is_none() {
                std::thread::sleep(Duration::from_millis(1));
            }
            (0..comparison.listed())
                .map(|n| comparison.get(n).unwrap())
                .collect()
        }

        fn save(&self, merge: &Merge) -> [String; 2] {
            let paths = [self.0[0].as_path(), self.0[1].as_path()];
            let stamps = paths.map(|p| Stamp::of(p).unwrap());
            let saving = merge.save(paths, stamps).unwrap();
            while !saving.iter().all(Saving::written) {
                std::thread::sleep(Duration::from_millis(1));
            }
            for file in saving {
                file.finish(false).unwrap();
            }
            paths.map(|p| std::fs::read_to_string(p).unwrap())
        }
    }

    impl Drop for Pair {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    #[test]
    fn taking_everything_makes_files_equal() {
        for side in 0..2 {
            let pair = Pair::new(&format!("all-{side}"));
            let mut merge = Merge::default();
            let found = pair.differences();
            assert_eq!(found.len(), 3);
            for (n, difference) in found.into_iter().enumerate() {
                merge.set(side, n, difference, New::Other);
            }
            let other = [RIGHT, LEFT][side];
            assert_eq!(pair.save(&merge), [other, other]);
        }
    }

    #[test]
    fn lines_after_one_without_a_line_break() {
        let pair = Pair::new("no-break");
        std::fs::write(&pair.0[0], "a\nb").unwrap();
        std::fs::write(&pair.0[1], "a\nb\nc\n").unwrap();
        let at = |offset, len, lines| Span { offset, len, line: 2, lines };
        let difference = Difference { left: at(3, 0, 0), right: at(4, 2, 1) };
        let mut merge = Merge::default();
        merge.set(0, 0, difference, New::Other);
        assert_eq!(pair.save(&merge)[0], "a\nb\nc\n");
    }

    #[test]
    fn changes_both_files_at_once() {
        let pair = Pair::new("both");
        let found = pair.differences();
        let mut merge = Merge::default();
        merge.set(0, 0, found[0], New::Other);
        merge.set(1, 1, found[1], New::Text(b"mine\n".to_vec()));
        merge.set(0, 2, found[2], New::Other);
        merge.set(1, 2, found[2], New::Other);
        assert_eq!((merge.count(0), merge.count(1)), (1, 2));
        assert_eq!(
            pair.save(&merge),
            ["a\nB\nc\nd\ne\nf\ng\n", "a\nB\nc\nd\ne\nmine\nf\ng\n"]
        );
        merge.undo(0);
        merge.undo(1);
        merge.undo(2);
        assert!(merge.is_empty());
    }
}
