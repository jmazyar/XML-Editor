//! Takes a file apart while it streams by: the rows of one table, and what is
//! around them. Only the row that is being read is kept in memory.

use crate::rows::name_in;
use crate::scan::{Kind, Scanner, Token};
use std::io::{self, Write};
use std::ops::ControlFlow;

/// The largest row that is worked on.
const LARGEST: usize = 1024 * 1024 * 1024;

/// Gets the parts of a file, in order.
pub(crate) trait Rows {
    /// The start tag of the table was passed on. `path` has the names of the
    /// elements that are open now, the table last.
    fn start(&mut self, _path: &[Vec<u8>]) -> io::Result<()> {
        Ok(())
    }

    /// Anything that is not a row. May come in pieces.
    fn outside(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// A whole row, and its position.
    fn row(&mut self, at: u64, bytes: &[u8]) -> io::Result<()>;

    /// There are no more rows. The closing tag of the table comes next.
    fn end(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Before,
    Inside,
    After,
}

/// Write a file to it, and `rows` gets its parts.
pub(crate) struct Splitter<'a> {
    rows: &'a mut dyn Rows,
    scanner: Scanner,
    /// The position of the table.
    table: u64,
    stage: Stage,
    depth: u64,
    /// The start of the row that is being read.
    row: Option<u64>,
    path: Vec<Vec<u8>>,
    /// What was not passed on yet, and its position.
    buffer: Vec<u8>,
    passed: u64,
}

impl<'a> Splitter<'a> {
    /// `from` is the position of the first byte that will be written.
    pub fn new(from: u64, table: u64, rows: &'a mut dyn Rows) -> Self {
        Self {
            rows,
            scanner: Scanner::new(from),
            table,
            stage: Stage::Before,
            depth: 0,
            row: None,
            path: Vec::new(),
            buffer: Vec::new(),
            passed: from,
        }
    }

    /// For starting between two rows.
    pub fn inside(from: u64, rows: &'a mut dyn Rows) -> Self {
        Self {
            stage: Stage::Inside,
            depth: 1,
            ..Self::new(from, from, rows)
        }
    }

    /// Whether the whole table went by.
    pub fn ended(&self) -> bool {
        self.stage == Stage::After
    }

    pub fn finish(self) -> io::Result<()> {
        if self.ended() {
            return Ok(());
        }
        Err(io::Error::other(
            "The file ends before the table does. Tools → Check the XML shows where the mistake is.",
        ))
    }
}

impl Write for Splitter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.ended() {
            self.rows.outside(data)?;
            return Ok(data.len());
        }
        self.buffer.extend_from_slice(data);
        let base = self.passed;
        let bytes: &[u8] = &self.buffer;
        let part = |from: u64, to: u64| &bytes[(from - base) as usize..(to - base) as usize];
        let rows = &mut *self.rows;
        let (stage, depth, row) = (&mut self.stage, &mut self.depth, &mut self.row);
        let (path, table) = (&mut self.path, self.table);
        let mut at = base;

        let mut step = |token: Token| -> io::Result<()> {
            match *stage {
                Stage::Before => match token.kind {
                    Kind::Open | Kind::Empty if token.start == table => {
                        rows.outside(part(at, token.end))?;
                        at = token.end;
                        if token.kind == Kind::Empty {
                            *stage = Stage::After;
                            return Ok(());
                        }
                        path.push(name_in(part(token.start, token.end)).to_vec());
                        rows.start(path)?;
                        *stage = Stage::Inside;
                        *depth = 1;
                    }
                    Kind::Open => path.push(name_in(part(token.start, token.end)).to_vec()),
                    Kind::Close => {
                        path.pop();
                    }
                    _ => {}
                },
                Stage::Inside => match token.kind {
                    Kind::Open | Kind::Empty => {
                        if *depth == 1 {
                            if token.start > at {
                                rows.outside(part(at, token.start))?;
                            }
                            at = token.start;
                            *row = Some(at);
                        }
                        if token.kind == Kind::Open {
                            *depth += 1;
                        } else if *depth == 1 {
                            rows.row(at, part(at, token.end))?;
                            at = token.end;
                            *row = None;
                        }
                    }
                    Kind::Close => {
                        *depth -= 1;
                        if *depth == 1 {
                            rows.row(at, part(at, token.end))?;
                            at = token.end;
                            *row = None;
                        } else if *depth == 0 {
                            if token.start > at {
                                rows.outside(part(at, token.start))?;
                            }
                            at = token.start;
                            rows.end()?;
                            *stage = Stage::After;
                        }
                    }
                    Kind::CData | Kind::Other => {}
                },
                Stage::After => {}
            }
            Ok(())
        };
        let mut result = Ok(());
        let _ = self.scanner.feed(data, |token| {
            result = step(token);
            if result.is_ok() {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        });
        result?;

        let limit = if self.stage == Stage::After {
            base + bytes.len() as u64
        } else if self.row.is_some() {
            at
        } else {
            self.scanner.pending().max(at)
        };
        if limit > at {
            self.rows.outside(part(at, limit))?;
        }
        self.buffer.drain(..(limit - base) as usize);
        self.passed = limit;
        if self.buffer.len() > LARGEST {
            return Err(io::Error::other("A row of this table is larger than 1 GB."));
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Parts {
        path: Vec<String>,
        rows: Vec<(u64, String)>,
        /// Everything, with marks around the rows.
        all: String,
    }

    fn string(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    impl Rows for Parts {
        fn start(&mut self, path: &[Vec<u8>]) -> io::Result<()> {
            self.path = path.iter().map(|p| string(p)).collect();
            Ok(())
        }
        fn outside(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.all += &string(bytes);
            Ok(())
        }
        fn row(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
            self.rows.push((at, string(bytes)));
            self.all += &format!("[{}]", string(bytes));
            Ok(())
        }
        fn end(&mut self) -> io::Result<()> {
            self.all += "|";
            Ok(())
        }
    }

    const XML: &str = "<?xml version='1.0'?><a><i>1</i><t x='>'>\n <r><r/></r> <!-- <r/> --><r/>\n</t><z/></a>\n";

    #[test]
    fn pieces_of_any_size() {
        let table = XML.find("<t").unwrap() as u64;
        for size in 1..XML.len() + 1 {
            let mut parts = Parts::default();
            let mut splitter = Splitter::new(0, table, &mut parts);
            for piece in XML.as_bytes().chunks(size) {
                splitter.write_all(piece).unwrap();
            }
            splitter.finish().unwrap();
            assert_eq!(parts.path, ["a", "t"]);
            assert_eq!(
                parts.all,
                XML.replace("<r><r/></r>", "[<r><r/></r>]")
                    .replace("--><r/>\n", "-->[<r/>]\n|"),
                "pieces of {size} bytes"
            );
            for (at, row) in &parts.rows {
                assert!(XML[*at as usize..].starts_with(row.as_str()));
            }
        }
    }

    #[test]
    fn a_table_without_an_end() {
        let mut parts = Parts::default();
        let mut splitter = Splitter::new(0, 0, &mut parts);
        splitter.write_all(b"<t><r/><r>").unwrap();
        assert!(splitter.finish().is_err());
    }
}
