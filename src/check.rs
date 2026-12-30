//! Looks for the first mistake in an XML file: tags that do not fit together,
//! wrong attributes and references, and bytes that are no letters.

use crate::ahead::Ahead;
use crate::rows::{Encoding, decode, name_in};
use crate::scan::{Kind, Scanner};
use std::fs::File;
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub offset: u64,
    /// Counted from 1.
    pub line: u64,
    pub text: String,
}

/// Something wrong at a position of the bytes that were looked at.
type Wrong = (usize, String);

/// Looks at the elements of a file while it is checked.
pub(crate) trait Visitor {
    /// `text` is what is between the last piece of markup and this one, `tag`,
    /// which is at `at` in the file.
    fn token(&mut self, kind: Kind, text: &[u8], tag: &[u8], at: u64);
    /// What it found since the last time, by position. Their lines are filled in
    /// afterwards.
    fn found(&mut self) -> &mut [Problem];
    /// Takes over what it found.
    fn keep(&mut self);
    /// Nothing more has to be read.
    fn is_over(&self) -> bool;
}

/// How much is read for one tag, comment, or text at most.
const LONGEST: usize = 1024 * 1024 * 1024;

struct Checker {
    encoding: Encoding,
    /// The names of the elements that are open, one after another.
    names: Vec<u8>,
    /// Where the name of each one starts there, and its position in the file.
    open: Vec<(usize, u64)>,
    /// The letters of what is looked at are known to be right.
    sure: bool,
    has_root: bool,
}

/// Reads the file until the first mistake.
pub fn check(
    path: &Path,
    encoding: Encoding,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Option<Problem>> {
    let mut file = Ahead::new(File::open(path)?, u64::MAX)?;
    check_from(&mut file, encoding, None, progress)
}

/// The same, with every element shown to `visitor`.
pub(crate) fn check_with(
    file: &mut dyn Read,
    encoding: Encoding,
    visitor: &mut dyn Visitor,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Option<Problem>> {
    check_from(file, encoding, Some(visitor), progress)
}

fn lines(bytes: &[u8]) -> u64 {
    memchr::memchr_iter(b'\n', bytes).count() as u64
}

fn check_from(
    file: &mut dyn Read,
    encoding: Encoding,
    mut visitor: Option<&mut dyn Visitor>,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Option<Problem>> {
    let mut checker = Checker {
        encoding,
        names: Vec::new(),
        open: Vec::new(),
        sure: false,
        has_root: false,
    };
    let mut scanner = Scanner::new(0);
    // What was not checked yet, its position, and the line breaks before it.
    let mut buffer = Vec::new();
    let (mut base, mut line) = (0u64, 0u64);
    // How much of the buffer is known to be UTF-8. Faster than tag by tag.
    let mut valid = 0;
    loop {
        let old = buffer.len();
        let read = (&mut *file).take(1024 * 1024).read_to_end(&mut buffer)?;
        let mut at = 0;
        let mut wrong = None;
        if read == 0 {
            checker.sure = false;
            wrong = checker.end(&buffer, scanner.in_markup());
        } else {
            if encoding.is_utf8() {
                valid = match std::str::from_utf8(&buffer[valid..]) {
                    Ok(_) => buffer.len(),
                    Err(error) => valid + error.valid_up_to(),
                };
            }
            let _ = scanner.feed(&buffer[old..], |token| {
                let start = (token.start - base) as usize;
                let end = (token.end - base) as usize;
                checker.sure = end <= valid;
                let text = checker.text(&buffer[at..start], base + at as u64);
                wrong = text.map(|(n, text)| (at + n, text)).or_else(|| {
                    let found = checker.token(token.kind, &buffer[start..end], token.start);
                    found.map(|(n, text)| (start + n, text))
                });
                if wrong.is_none()
                    && let Some(visitor) = &mut visitor
                {
                    let (text, tag) = (&buffer[at..start], &buffer[start..end]);
                    visitor.token(token.kind, text, tag, token.start);
                }
                at = end;
                if wrong.is_some() {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            });
        }
        if let Some(visitor) = &mut visitor {
            for problem in visitor.found() {
                // The start of an element may be gone already.
                problem.line = match problem.offset.checked_sub(base) {
                    Some(n) => line + lines(&buffer[..n as usize]) + 1,
                    None => 0,
                };
            }
            visitor.keep();
            if visitor.is_over() {
                return Ok(None);
            }
        }
        if let Some((n, text)) = wrong {
            return Ok(Some(Problem {
                offset: base + n as u64,
                line: line + lines(&buffer[..n]) + 1,
                text,
            }));
        }
        if read == 0 {
            // The start tag is long gone, so its line is not known here.
            return Ok(checker.open.last().map(|&(start, offset)| Problem {
                offset,
                line: 0,
                text: format!("<{}> is never closed.", decode(encoding, &checker.names[start..])),
            }));
        }
        line += lines(&buffer[..at]);
        buffer.drain(..at);
        base += at as u64;
        valid = valid.saturating_sub(at);
        if buffer.len() > LONGEST {
            let offset = if scanner.in_markup() {
                scanner.pending()
            } else {
                base
            };
            return Ok(Some(Problem {
                offset,
                line: line + lines(&buffer[..(offset - base) as usize]) + 1,
                text: "What starts here does not end within 1 GB.".into(),
            }));
        }
        if !progress(base) {
            return Err(io::Error::other("Stopped."));
        }
    }
}

/// The first reference that is none, as in `AT&T`.
fn reference(text: &[u8]) -> Option<Wrong> {
    memchr::memchr_iter(b'&', text).find_map(|at| {
        let rest = &text[at + 1..];
        let len = rest.iter().take(64).position(|&b| b == b';');
        let name = len.map(|len| &rest[..len]).unwrap_or_default();
        let right = match name {
            [b'#', b'x', hex @ ..] => !hex.is_empty() && hex.iter().all(u8::is_ascii_hexdigit),
            [b'#', digits @ ..] => !digits.is_empty() && digits.iter().all(u8::is_ascii_digit),
            name => is_name(name),
        };
        (!right).then(|| (at, "& starts a reference, such as &amp;. This is none.".to_owned()))
    })
}

pub(crate) fn is_name(name: &[u8]) -> bool {
    let inside = |b: &u8| {
        matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b':' | b'-' | b'.' | 0x80..)
    };
    let first = |b: &u8| !b.is_ascii_digit() && !b"-.".contains(b);
    name.first().is_some_and(first) && name.iter().all(inside)
}

impl Checker {
    fn letters(&self, bytes: &[u8]) -> Option<Wrong> {
        if self.sure || !self.encoding.is_utf8() {
            return None;
        }
        let error = std::str::from_utf8(bytes).err()?;
        Some((error.valid_up_to(), "This is not valid UTF-8.".to_owned()))
    }

    fn text(&self, text: &[u8], position: u64) -> Option<Wrong> {
        if self.open.is_empty() {
            // The mark of the encoding may be at the very start.
            let mark = if position == 0 && text.starts_with(b"\xEF\xBB\xBF") {
                3
            } else {
                0
            };
            let rest = text[mark..].trim_ascii_start();
            if !rest.is_empty() {
                let at = text.len() - rest.len();
                return Some((at, "There is text outside of the root element.".into()));
            }
            return None;
        }
        self.letters(text).or_else(|| reference(text))
    }

    fn token(&mut self, kind: Kind, tag: &[u8], position: u64) -> Option<Wrong> {
        if let Some(wrong) = self.letters(tag) {
            return Some(wrong);
        }
        let name = |name: &[u8]| decode(self.encoding, name);
        match kind {
            Kind::Open | Kind::Empty => {
                let own = name_in(tag);
                if !is_name(own) {
                    return Some((0, "< starts a tag. In text, it is written &lt;.".into()));
                }
                if self.open.is_empty() && self.has_root {
                    let text = format!("<{}> is a second root element.", name(own));
                    return Some((0, text));
                }
                if let Some(wrong) = attributes(tag, 1 + own.len(), kind == Kind::Empty) {
                    return Some(wrong);
                }
                self.has_root = true;
                if kind == Kind::Open {
                    self.open.push((self.names.len(), position));
                    self.names.extend_from_slice(own);
                }
                None
            }
            Kind::Close => {
                let own = tag[2..tag.len() - 1].trim_ascii_end();
                let Some(&(start, _)) = self.open.last() else {
                    return Some((0, format!("</{}> closes nothing.", name(own))));
                };
                let open = &self.names[start..];
                if open != own {
                    let text = format!("<{}> is open, but </{}> follows.", name(open), name(own));
                    return Some((0, text));
                }
                self.open.pop();
                self.names.truncate(start);
                None
            }
            Kind::CData if self.open.is_empty() => {
                Some((0, "There is text outside of the root element.".into()))
            }
            Kind::CData | Kind::Other => None,
        }
    }

    /// `rest` is what follows the last tag.
    fn end(&self, rest: &[u8], in_markup: bool) -> Option<Wrong> {
        if in_markup {
            let at = memchr::memchr(b'<', rest).unwrap_or(0);
            return Some((at, "The file ends in the middle of this.".into()));
        }
        if self.open.is_empty() && !self.has_root {
            return Some((0, "There is no element in this file.".into()));
        }
        self.text(rest, 1)
    }
}

/// Checks the attributes, from `at` on.
fn attributes(tag: &[u8], mut at: usize, empty: bool) -> Option<Wrong> {
    let end = tag.len() - if empty { 2 } else { 1 };
    // Few tags have more, and need a list for them.
    let (mut few, mut count): ([&[u8]; 8], usize) = ([&[]; 8], 0);
    let mut more: Vec<&[u8]> = Vec::new();
    loop {
        let space = tag[at..end].len() - tag[at..end].trim_ascii_start().len();
        let start = at + space;
        if start == end {
            return None;
        }
        let wrong = |text: &str| Some((start, text.to_owned()));
        if space == 0 {
            return wrong("There is no space before this attribute.");
        }
        let Some(equals) = memchr::memchr(b'=', &tag[start..end]).map(|n| start + n) else {
            return wrong("This attribute has no value.");
        };
        let name = tag[start..equals].trim_ascii_end();
        if !is_name(name) {
            return wrong("This is not an attribute, such as name=\"value\".");
        }
        if few[..count].contains(&name) || more.contains(&name) {
            return wrong("The element has this attribute already.");
        }
        if count < few.len() {
            few[count] = name;
            count += 1;
        } else {
            more.push(name);
        }
        let after = tag[equals + 1..end].trim_ascii_start();
        let Some(&quote @ (b'"' | b'\'')) = after.first() else {
            return wrong("The value of this attribute has no quotation marks.");
        };
        let value = end - after.len() + 1;
        let Some(len) = memchr::memchr(quote, &tag[value..end]) else {
            return wrong("The value of this attribute does not end.");
        };
        let text = &tag[value..value + len];
        if let Some(n) = memchr::memchr(b'<', text) {
            return Some((value + n, "In a value, < is written &lt;.".to_owned()));
        }
        if let Some((n, text)) = reference(text) {
            return Some((value + n, text));
        }
        at = value + len + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(xml: &[u8]) -> Option<Problem> {
        check_from(&mut &xml[..], Encoding::Utf8, None, &mut |_| true).unwrap()
    }

    #[test]
    fn accepts_what_is_right() {
        let xml = "\u{feff}<?xml version='1.0'?>\n<!DOCTYPE a [<!ENTITY x 'y'>]>\n<a b = 'x>y' c=\"&x;\" >\
                   ä &#65; &#xAF; ]<b:c/><d\n/><![CDATA[ & < ]]></a >\n<!-- & -->\n";
        assert_eq!(problem(xml.as_bytes()), None);
    }

    #[test]
    fn finds_mistakes() {
        for (xml, at, line) in [
            ("<a>\n<b></a>", 7, 2),
            ("<a>\n\nR&D</a>", 6, 3),
            ("<a>1 < 2</a>", 5, 1),
            ("<a/>\n<b/>", 5, 2),
            ("<a/>x", 4, 1),
            ("x<a/>", 0, 1),
            ("<a b='1' b='2'/>", 9, 1),
            ("<a b=1/>", 3, 1),
            ("<a b='1'c='2'/>", 8, 1),
            ("<a b='<'/>", 6, 1),
            ("<a b='&'/>", 6, 1),
            ("<a b/>", 3, 1),
            ("</a>", 0, 1),
            ("<a>\n<b", 4, 2),
            ("", 0, 1),
            // Its line is not known.
            ("\n<a>\n", 1, 0),
        ] {
            let found = problem(xml.as_bytes()).unwrap_or_else(|| panic!("{xml} is wrong"));
            assert_eq!((found.offset, found.line), (at, line), "{xml}: {}", found.text);
        }
        assert_eq!(problem(b"<a>\xFF</a>").unwrap().offset, 3);
    }
}
