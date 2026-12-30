//! Finds text in the values of a table, at any depth of its rows.

use crate::rows::{Encoding, attributes_in, decode, name_in, trimmed, unescape};
use crate::scan::{Kind, Scanner};
use crate::stream::{Rows, Splitter};
use memchr::memmem;
use std::cell::Cell;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::{ControlFlow, Range};
use std::path::Path;

/// A piece of text in a row.
pub(crate) struct Leaf {
    /// What to replace to change it.
    pub range: Range<usize>,
    pub text: String,
    /// Named as the columns are. What is deeper belongs to the column of the
    /// element around it.
    pub column: String,
    pub is_attribute: bool,
}

/// All values in a row.
pub(crate) fn leaves(encoding: Encoding, row: &[u8]) -> Vec<Leaf> {
    let mut out = Vec::new();
    let (mut depth, mut child, mut from) = (0u64, String::new(), 0);
    let _ = Scanner::new(0).feed(row, |token| {
        let range = token.start as usize..token.end as usize;
        let column = |child: &String| match depth {
            0 | 1 => "#text".to_owned(),
            _ => child.clone(),
        };
        let text = trimmed(row, from..range.start);
        if !text.is_empty() {
            out.push(Leaf {
                text: unescape(&decode(encoding, &row[text.clone()])),
                range: text,
                column: column(&child),
                is_attribute: false,
            });
        }
        from = range.end;
        let tag = &row[range.clone()];
        match token.kind {
            Kind::Open | Kind::Empty => {
                if depth == 1 {
                    child = decode(encoding, name_in(tag));
                }
                for attribute in attributes_in(encoding, tag) {
                    let column = match depth {
                        0 => format!("@{}", attribute.name),
                        1 => format!("{child}/@{}", attribute.name),
                        _ => child.clone(),
                    };
                    out.push(Leaf {
                        range: range.start + attribute.range.start..range.start + attribute.range.end,
                        text: attribute.value,
                        column,
                        is_attribute: true,
                    });
                }
                if token.kind == Kind::Open {
                    depth += 1;
                }
            }
            Kind::Close => depth = depth.saturating_sub(1),
            // Replaced as a whole, by plain text.
            Kind::CData => out.push(Leaf {
                text: decode(encoding, &tag["<![CDATA[".len()..tag.len() - "]]>".len()]),
                range: range.clone(),
                column: column(&child),
                is_attribute: false,
            }),
            Kind::Other => {}
        }
        ControlFlow::Continue(())
    });
    out
}

/// In small letters. Every letter stays where it is, so the few that would take
/// up more or fewer bytes stay as they are.
fn small(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let one = |c: char| {
        let mut all = c.to_lowercase();
        match (all.next(), all.next()) {
            (Some(small), None) if small.len_utf8() == c.len_utf8() => small,
            _ => c,
        }
    };
    text.chars().map(one).collect()
}

/// What to look for.
pub struct Matcher {
    /// In small letters, by [`small`], unless `case`.
    find: String,
    case: bool,
    whole: bool,
    /// Bytes that are in every row with a match, however it is written.
    bytes: Option<memmem::Finder<'static>>,
}

impl Matcher {
    /// With `case`, small and capital letters differ. `whole` is for values that
    /// are equal to `find`.
    pub fn new(find: &str, case: bool, whole: bool) -> Self {
        let find = if case {
            find.to_owned()
        } else {
            small(find)
        };
        // Other letters depend on the encoding, or may be escaped.
        let plain = |c: char| !(c.is_ascii_alphanumeric() || " .,-_/:".contains(c));
        let longest = find.split(plain).max_by_key(|p| p.len()).unwrap_or("");
        let bytes = (!longest.is_empty())
            .then(|| memmem::Finder::new(longest.as_bytes()).into_owned());
        Self {
            find,
            case,
            whole,
            bytes,
        }
    }

    /// False if a row has no match for sure. Much faster than reading it.
    pub(crate) fn may_match(&self, row: &[u8]) -> bool {
        let Some(finder) = &self.bytes else {
            return true;
        };
        let found = if self.case {
            finder.find(row)
        } else {
            finder.find(&row.to_ascii_lowercase())
        };
        // Any letter can be written as a reference.
        found.is_some() || memmem::find(row, b"&#").is_some()
    }

    /// Where the matches start. They are as long as the text to find.
    fn matches(&self, text: &str) -> Vec<usize> {
        let folded;
        let text = if self.case {
            text
        } else {
            folded = small(text);
            &folded
        };
        if self.whole {
            return if text == self.find { vec![0] } else { vec![] };
        }
        if self.find.is_empty() {
            return vec![];
        }
        text.match_indices(&self.find).map(|(at, _)| at).collect()
    }

    pub(crate) fn is_in(&self, text: &str) -> bool {
        !self.matches(text).is_empty()
    }

    /// The new text, and how many matches were replaced.
    pub(crate) fn replace(&self, text: &str, with: &str) -> Option<(String, u64)> {
        let matches = self.matches(text);
        if matches.is_empty() {
            return None;
        }
        let (mut out, mut from) = (String::new(), 0);
        for &at in &matches {
            out += &text[from..at];
            out += with;
            from = at + self.find.len();
        }
        out += &text[from..];
        Some((out, matches.len() as u64))
    }
}

/// The row that has a match, by its position, and the column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub row: u64,
    pub column: String,
}

struct Finding<'a> {
    matcher: &'a Matcher,
    encoding: Encoding,
    /// A row to pass over.
    skip: Option<u64>,
    /// The last row to look at.
    until: Option<u64>,
    hit: Option<Hit>,
    /// Nothing more has to be read.
    over: &'a Cell<bool>,
}

impl Rows for Finding<'_> {
    fn outside(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn row(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        if self.until.is_some_and(|until| at > until) {
            self.over.set(true);
        }
        if self.over.get() || self.skip == Some(at) || !self.matcher.may_match(bytes) {
            return Ok(());
        }
        let mut leaves = leaves(self.encoding, bytes).into_iter();
        self.hit = leaves
            .find(|leaf| self.matcher.is_in(&leaf.text))
            .map(|leaf| Hit {
                row: at,
                column: leaf.column,
            });
        self.over.set(self.hit.is_some());
        Ok(())
    }
}

/// Finds the next row with a match in the table at `table`. Starts with the
/// row at `from`, or after it if `skip`, and goes on from the top of the table
/// after its end.
pub fn find(
    path: &Path,
    encoding: Encoding,
    table: u64,
    (from, skip): (Option<u64>, bool),
    matcher: &Matcher,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Option<Hit>> {
    let mut file = File::open(path)?;
    let mut piece = vec![0; 1024 * 1024];
    let mut read = 0;
    let over = Cell::new(false);
    let mut finding = Finding {
        matcher,
        encoding,
        skip: from.filter(|_| skip),
        until: None,
        hit: None,
        over: &over,
    };
    for start in [from, None] {
        let position = start.unwrap_or(table);
        file.seek(SeekFrom::Start(position))?;
        let mut splitter = match start {
            Some(from) => Splitter::inside(from, &mut finding),
            None => Splitter::new(table, table, &mut finding),
        };
        while !splitter.ended() && !over.get() {
            let len = file.read(&mut piece)?;
            if len == 0 {
                break;
            }
            splitter.write_all(&piece[..len])?;
            read += len as u64;
            if !progress(read) {
                return Err(io::Error::other("Stopped."));
            }
        }
        if finding.hit.is_some() || from.is_none() {
            break;
        }
        // The second time, only up to where the first one began. A match there
        // counts now.
        (finding.skip, finding.until) = (None, from);
    }
    Ok(finding.hit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_has_its_column() {
        let row = b"<r a='1'>x<n b='2'>A&amp;B</n><i><j c='3'>4</j></i><d><![CDATA[<5>]]></d></r>";
        let found: Vec<_> = leaves(Encoding::Utf8, row)
            .into_iter()
            .map(|l| (l.column, l.text))
            .collect();
        let expect = [
            ("@a", "1"),
            ("#text", "x"),
            ("n/@b", "2"),
            ("n", "A&B"),
            ("i", "3"),
            ("i", "4"),
            ("d", "<5>"),
        ];
        assert_eq!(found, expect.map(|(c, t)| (c.to_owned(), t.to_owned())));
    }

    #[test]
    fn matches() {
        let any = Matcher::new("ab", false, false);
        assert_eq!(any.replace("xABab", "-"), Some(("x--".into(), 2)));
        assert!(Matcher::new("AB", true, false).replace("ab", "").is_none());
        assert!(Matcher::new("ab", false, true).is_in("AB"));
        assert!(!Matcher::new("ab", false, true).is_in("abc"));
        assert!(!Matcher::new("", false, false).is_in("abc"));
        // Letters of any language, at the places where they were.
        let city = Matcher::new("ÖLN", false, false);
        assert_eq!(city.replace("İ Köln KÖLN", "-"), Some(("İ K- K-".into(), 2)));
        assert!(city.may_match("<r>KÖLN</r>".as_bytes()));
        // However it is written.
        assert!(Matcher::new("R&D", false, false).may_match(b"<r>r&amp;d</r>"));
        assert!(Matcher::new("abc", false, false).may_match(b"<r>&#65;bc</r>"));
        assert!(!any.may_match(b"<r>a b</r>"));
    }

    #[test]
    fn goes_on_from_the_top() {
        let xml = "<t><r>one</r><r>two</r><r><a>One</a></r></t>";
        let name = format!("xml-editor-find-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, xml).unwrap();
        let find = |text: &str, from: Option<usize>, skip: bool| {
            let matcher = Matcher::new(text, false, false);
            let from = (from.map(|f| f as u64), skip);
            find(&path, Encoding::Utf8, 0, from, &matcher, &mut |_| true)
                .unwrap()
                .map(|hit| (hit.row as usize, hit.column))
        };
        let third = xml.find("<r><a>").unwrap();
        assert_eq!(find("one", None, false), Some((3, "#text".into())));
        assert_eq!(find("one", Some(3), false), Some((3, "#text".into())));
        assert_eq!(find("one", Some(3), true), Some((third, "a".into())));
        assert_eq!(find("one", Some(third), true), Some((3, "#text".into())));
        // The only match is where the search began.
        assert_eq!(find("two", Some(13), true), Some((13, "#text".into())));
        assert_eq!(find("r", Some(3), true), None);
        std::fs::remove_file(&path).unwrap();
    }
}
