//! Finds elements by their path, written as in XPath: `//order[@id='7']/city`.
//! The file is read once from start to end, however deep the elements are.

use crate::rows::{Encoding, Place, Value, attributes_in, children, decode, element, name_in};
use crate::scan::{Kind, Scanner, Token};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::Path as FilePath;
use std::sync::Arc;

/// How much of an element is looked at for its conditions.
const LOOK: usize = 256 * 1024;
const PIECE: usize = 1024 * 1024;
/// How many names of the elements in another one are remembered.
const NAMES: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
enum What {
    Attribute(String),
    Child(String),
    /// Its own text.
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Compare {
    Equal,
    Other,
    Less,
    LessOrEqual,
    More,
    MoreOrEqual,
    Contains,
    StartsWith,
}

#[derive(Clone, Debug, PartialEq)]
enum Test {
    /// The place among those that passed the tests before, from 1.
    Number(u64),
    Has(What),
    Is(What, Compare, String),
}

#[derive(Clone, Debug, PartialEq)]
struct Step {
    /// After `//`: at any depth.
    deep: bool,
    /// None for `*`.
    name: Option<String>,
    tests: Vec<Test>,
}

/// What to look for.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    steps: Vec<Step>,
    /// The attribute at the end, as in `//order/@id`.
    attribute: Option<String>,
    /// After `//` in the middle, as in `//order//@id`: also the attribute of the
    /// element itself, not only of those inside of it.
    own: bool,
}

struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    fn space(&mut self) {
        self.rest = self.rest.trim_start();
    }

    fn take(&mut self, wanted: &str) -> bool {
        self.space();
        match self.rest.strip_prefix(wanted) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn need(&mut self, wanted: &str) -> Result<(), String> {
        if self.take(wanted) {
            return Ok(());
        }
        Err(match self.rest.chars().next() {
            Some(c) => format!("There should be {wanted} instead of {c}."),
            None => format!("There should be {wanted} at the end."),
        })
    }

    fn name(&mut self) -> Result<&'a str, String> {
        self.space();
        let inside = |c: char| c.is_alphanumeric() || "_-.:".contains(c);
        let len = self.rest.find(|c| !inside(c)).unwrap_or(self.rest.len());
        let (name, rest) = self.rest.split_at(len);
        if !name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            return Err(match self.rest.chars().next() {
                Some(c) => format!("A name is missing before {c}."),
                None => "A name is missing at the end.".into(),
            });
        }
        self.rest = rest;
        Ok(name)
    }

    /// A text in quotation marks, or a number.
    fn value(&mut self) -> Result<String, String> {
        self.space();
        for quote in ['\'', '"'] {
            if let Some(rest) = self.rest.strip_prefix(quote) {
                let end = rest.find(quote).ok_or("A quotation mark is missing.")?;
                self.rest = &rest[end + 1..];
                return Ok(rest[..end].to_owned());
            }
        }
        let inside = |c: char| c.is_ascii_digit() || "+-.".contains(c);
        let len = self.rest.find(|c| !inside(c)).unwrap_or(self.rest.len());
        let (number, rest) = self.rest.split_at(len);
        if number.parse::<f64>().is_err() {
            return Err("Text to compare with goes in quotation marks, as in 'text'.".into());
        }
        self.rest = rest;
        Ok(number.to_owned())
    }

    fn what(&mut self) -> Result<What, String> {
        if self.take("@") {
            return Ok(What::Attribute(self.name()?.to_owned()));
        }
        if self.take("text()") || self.take(".") {
            return Ok(What::Text);
        }
        Ok(What::Child(self.name()?.to_owned()))
    }

    fn test(&mut self) -> Result<Test, String> {
        self.space();
        if self.rest.starts_with(|c: char| c.is_ascii_digit()) {
            let number = self.value()?;
            return match number.parse() {
                Ok(number @ 1..) => Ok(Test::Number(number)),
                _ => Err("Elements are counted from 1.".into()),
            };
        }
        for (name, compare) in [
            ("contains(", Compare::Contains),
            ("starts-with(", Compare::StartsWith),
        ] {
            if self.take(name) {
                let what = self.what()?;
                self.need(",")?;
                let value = self.value()?;
                self.need(")")?;
                return Ok(Test::Is(what, compare, value));
            }
        }
        let what = self.what()?;
        for (sign, compare) in [
            ("!=", Compare::Other),
            ("<=", Compare::LessOrEqual),
            (">=", Compare::MoreOrEqual),
            ("=", Compare::Equal),
            ("<", Compare::Less),
            (">", Compare::More),
        ] {
            if self.take(sign) {
                return Ok(Test::Is(what, compare, self.value()?));
            }
        }
        Ok(Test::Has(what))
    }

    fn step(&mut self, deep: bool) -> Result<Step, String> {
        let name = if self.take("*") {
            None
        } else {
            Some(self.name()?.to_owned())
        };
        let mut tests = Vec::new();
        while self.take("[") {
            tests.push(self.test()?);
            self.space();
            while self.rest.starts_with("and ") {
                self.rest = &self.rest[4..];
                tests.push(self.test()?);
                self.space();
            }
            self.need("]")?;
        }
        Ok(Step { deep, name, tests })
    }
}

impl Path {
    /// Reads a path. Without `/` at its start, it may begin at any depth.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut reader = Reader { rest: text.trim() };
        let mut path = Self {
            steps: Vec::new(),
            attribute: None,
            own: false,
        };
        loop {
            let deep = reader.take("//");
            let one = !deep && reader.take("/");
            if !deep && !one && !path.steps.is_empty() {
                let next = reader.rest.chars().next().unwrap_or(' ');
                return Err(format!("There should be / before {next}."));
            }
            if reader.take("@") {
                if deep || path.steps.is_empty() {
                    // Of any element.
                    path.own = !path.steps.is_empty();
                    path.steps.push(Step {
                        deep: true,
                        name: None,
                        tests: Vec::new(),
                    });
                }
                path.attribute = Some(reader.name()?.to_owned());
                reader.space();
                return if reader.rest.is_empty() {
                    Ok(path)
                } else {
                    Err("Nothing can follow an attribute.".into())
                };
            }
            if !(one && !path.steps.is_empty() && reader.take("text()")) {
                let step = reader.step(deep || !one)?;
                path.steps.push(step);
            }
            reader.space();
            if reader.rest.is_empty() {
                return Ok(path);
            }
        }
    }
}

/// `wanted` may leave out the prefix of a name.
fn is_named(name: &str, wanted: &str) -> bool {
    name == wanted
        || (!wanted.contains(':') && name.split_once(':').is_some_and(|(_, own)| own == wanted))
}

impl Compare {
    fn holds(self, text: &str, wanted: &str) -> bool {
        let text = text.trim();
        let numbers = text.parse::<f64>().ok().zip(wanted.trim().parse::<f64>().ok());
        let number = |test: fn(&f64, &f64) -> bool| numbers.is_some_and(|(a, b)| test(&a, &b));
        match self {
            Self::Equal => text == wanted || number(f64::eq),
            Self::Other => text != wanted && !number(f64::eq),
            Self::Less => number(f64::lt),
            Self::LessOrEqual => number(f64::le),
            Self::More => number(f64::gt),
            Self::MoreOrEqual => number(f64::ge),
            Self::Contains => text.contains(wanted),
            Self::StartsWith => text.starts_with(wanted),
        }
    }
}

impl What {
    /// Whether one of its values passes. `rest` starts with the element.
    fn any(&self, encoding: Encoding, tag: &[u8], rest: &[u8], test: impl Fn(&str) -> bool) -> bool {
        let look = &rest[..rest.len().min(LOOK)];
        let text_of = |row: &crate::rows::Row| {
            let cell = row.cells.iter().find(|c| c.column == "#text");
            match cell.map(|c| &c.value) {
                Some(Value::Text(text)) => text.clone(),
                _ => String::new(),
            }
        };
        match self {
            Self::Attribute(wanted) => attributes_in(encoding, tag)
                .iter()
                .any(|a| is_named(&a.name, wanted) && test(&a.value)),
            Self::Child(wanted) => children(encoding, 0, look)
                .iter()
                .any(|row| is_named(&row.name, wanted) && test(&text_of(row))),
            Self::Text => element(encoding, 0, look).is_some_and(|row| test(&text_of(&row))),
        }
    }
}

/// An element that is open, and what its children may match.
#[derive(Clone, Debug)]
struct Frame {
    place: Place,
    next: Vec<usize>,
    /// How many children passed up to a test: the step, the test, the number.
    counts: Vec<(usize, usize, u64)>,
    /// The names of the children so far.
    names: HashSet<Vec<u8>>,
}

impl Frame {
    fn new(place: Place, next: Vec<usize>) -> Self {
        Self {
            place,
            next,
            counts: Vec::new(),
            names: HashSet::new(),
        }
    }

    fn count(&mut self, step: usize, test: usize) -> u64 {
        let found = self.counts.iter_mut().find(|c| (c.0, c.1) == (step, test));
        match found {
            Some(count) => {
                count.2 += 1;
                count.2
            }
            None => {
                self.counts.push((step, test, 1));
                1
            }
        }
    }
}

/// An element that was found, and how to show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The tables to open, from the root element inwards.
    pub tables: Vec<Place>,
    /// The position of the row in the last one. None for the root element.
    pub row: Option<u64>,
    pub column: Option<String>,
}

/// A search that can go on after each match.
#[derive(Clone)]
pub struct Search {
    path: Arc<Path>,
    encoding: Encoding,
    /// The first one stands for the file itself.
    frames: Vec<Frame>,
    /// How deep it is in an element in which nothing can match.
    skip: u64,
    /// Where to go on.
    at: u64,
}

impl Search {
    pub fn new(path: Path, encoding: Encoding) -> Self {
        let file = Place {
            offset: 0,
            name: String::new(),
        };
        Self {
            path: Arc::new(path),
            encoding,
            frames: vec![Frame::new(file, vec![0])],
            skip: 0,
            at: 0,
        }
    }

    /// The next match, in the order of the file.
    pub fn next(
        &mut self,
        path: &FilePath,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<Option<Found>> {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(self.at))?;
        self.next_in(&mut file, progress)
    }

    fn next_in(
        &mut self,
        file: &mut dyn Read,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> io::Result<Option<Found>> {
        let mut base = self.at;
        let mut scanner = Scanner::new(base);
        // From `base` on, of which the scanner saw the first `fed` bytes.
        let (mut buffer, mut fed) = (Vec::new(), 0);
        loop {
            let wanted = (fed + PIECE + LOOK).saturating_sub(buffer.len());
            let read = (&mut *file).take(wanted as u64).read_to_end(&mut buffer)?;
            let ended = read < wanted;
            // What follows an element has to be there when it is looked at.
            let until = if ended {
                buffer.len()
            } else {
                buffer.len() - LOOK
            };
            let mut found = None;
            let mut after = 0;
            let _ = scanner.feed(&buffer[fed..until], |token| {
                found = self.token(token, &buffer[(token.start - base) as usize..]);
                if found.is_some() {
                    after = token.end;
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            });
            if found.is_some() {
                self.at = after;
                return Ok(found);
            }
            if ended {
                return Ok(None);
            }
            // A tag that is not complete yet stays.
            let done = (scanner.pending() - base) as usize;
            buffer.drain(..done);
            base += done as u64;
            fed = until - done;
            if !progress(base) {
                return Err(io::Error::other("Stopped."));
            }
        }
    }

    /// `rest` starts with the token.
    fn token(&mut self, token: Token, rest: &[u8]) -> Option<Found> {
        match token.kind {
            Kind::Open | Kind::Empty if self.skip > 0 => {
                self.skip += u64::from(token.kind == Kind::Open);
                None
            }
            Kind::Open | Kind::Empty => self.open(token, rest),
            Kind::Close if self.skip > 0 => {
                self.skip -= 1;
                None
            }
            Kind::Close => {
                if self.frames.len() > 1 {
                    self.frames.pop();
                }
                None
            }
            Kind::CData | Kind::Other => None,
        }
    }

    fn open(&mut self, token: Token, rest: &[u8]) -> Option<Found> {
        let path = Arc::clone(&self.path);
        let encoding = self.encoding;
        let tag = &rest[..(token.end - token.start) as usize];
        let raw = name_in(tag);
        let name = decode(encoding, raw);
        let parent = self.frames.last_mut()?;
        let again = parent.names.contains(raw);
        if !again && parent.names.len() < NAMES {
            parent.names.insert(raw.to_vec());
        }
        let mut next: Vec<usize> = Vec::new();
        let mut matches = false;
        for n in 0..parent.next.len() {
            let number = parent.next[n];
            let step = &path.steps[number];
            if step.deep && !next.contains(&number) {
                next.push(number);
            }
            let named = step.name.as_ref().is_none_or(|wanted| is_named(&name, wanted));
            let passes = named
                && step.tests.iter().enumerate().all(|(n, test)| match test {
                    Test::Number(wanted) => parent.count(number, n) == *wanted,
                    Test::Has(what) => what.any(encoding, tag, rest, |_| true),
                    Test::Is(what, compare, wanted) => {
                        what.any(encoding, tag, rest, |text| compare.holds(text, wanted))
                    }
                });
            if !passes {
                continue;
            }
            if number + 1 < path.steps.len() {
                matches |= path.own && number + 2 == path.steps.len();
                if !next.contains(&(number + 1)) {
                    next.push(number + 1);
                }
            } else {
                matches = true;
            }
        }
        // As it is written in the file.
        let mut attribute = None;
        if matches && let Some(wanted) = &path.attribute {
            let attributes = attributes_in(encoding, tag);
            let found = attributes.into_iter().find(|a| is_named(&a.name, wanted));
            matches = found.is_some();
            attribute = found.map(|a| a.name);
        }
        let found = matches.then(|| self.found(token.start, &name, attribute, again, rest));
        if token.kind == Kind::Open {
            if next.is_empty() {
                self.skip = 1;
            } else {
                let place = Place {
                    offset: token.start,
                    name,
                };
                self.frames.push(Frame::new(place, next));
            }
        }
        found
    }

    /// How to show the element at `offset`. `again` is whether one before it has
    /// the same name.
    fn found(
        &self,
        offset: u64,
        name: &str,
        attribute: Option<String>,
        again: bool,
        rest: &[u8],
    ) -> Found {
        let mut tables: Vec<Place> = self.frames[1..].iter().map(|f| f.place.clone()).collect();
        let own = Place {
            offset,
            name: name.to_owned(),
        };
        if tables.is_empty() {
            return Found {
                tables: vec![own],
                row: None,
                column: None,
            };
        }
        let look = &rest[..rest.len().min(LOOK)];
        let row = element(self.encoding, 0, look);
        let is_value = row.as_ref().is_some_and(|row| {
            let mut cells = row.cells.iter();
            !row.partial && cells.all(|c| c.column == "#text" || c.column.starts_with('@'))
        });
        // One of several of the same name has a row of its own.
        let one_of_many = again
            || row
                .and_then(|row| row.close)
                .is_some_and(|close| has_sibling(&look[close as usize..], name_in(look)));
        if is_value
            && !one_of_many
            && tables.len() > 1
            && let Some(row) = tables.pop()
        {
            return Found {
                tables,
                row: Some(row.offset),
                column: Some(match attribute {
                    Some(attribute) => format!("{name}/@{attribute}"),
                    None => name.to_owned(),
                }),
            };
        }
        Found {
            tables,
            row: Some(offset),
            column: match attribute {
                Some(attribute) => Some(format!("@{attribute}")),
                None => is_value.then(|| "#text".to_owned()),
            },
        }
    }
}

/// Whether an element of this name follows before the one around it ends.
fn has_sibling(after: &[u8], name: &[u8]) -> bool {
    let (mut depth, mut found) = (0u64, false);
    let _ = Scanner::new(0).feed(after, |token| {
        match token.kind {
            Kind::Open | Kind::Empty => {
                found = depth == 0 && name_in(&after[token.start as usize..]) == name;
                depth += u64::from(token.kind == Kind::Open);
            }
            Kind::Close if depth == 0 => return ControlFlow::Break(()),
            Kind::Close => depth -= 1,
            Kind::CData | Kind::Other => {}
        }
        if found {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = "<?xml version='1.0'?><shop><!-- <order id='0'/> --><orders>\
        <order id='7' s:kind='x'><city>Linz</city><total>12.50</total>\
        <items><item>A</item><item>B</item></items></order>\
        <order id='8'><city>Wien</city><total>7</total><items><item>C</item></items></order>\
        <x:order id='9'><city>Linz</city></x:order></orders><order id='10'/></shop>";

    /// The start of every match, and the column.
    fn all(path: &str) -> Vec<(String, Option<String>)> {
        let mut search = Search::new(Path::parse(path).unwrap(), Encoding::Utf8);
        let mut out = Vec::new();
        loop {
            let mut rest = &XML.as_bytes()[search.at as usize..];
            let Some(found) = search.next_in(&mut rest, &mut |_| true).unwrap() else {
                return out;
            };
            let at = found.row.unwrap_or(found.tables[0].offset) as usize;
            let end = XML[at..].find('>').unwrap();
            out.push((XML[at..=at + end].to_owned(), found.column));
            assert!(out.len() < 50, "{path} never ends");
        }
    }

    fn rows(path: &str) -> Vec<String> {
        all(path).into_iter().map(|(row, _)| row).collect()
    }

    #[test]
    fn finds_by_path() {
        const FIRST: &str = "<order id='7' s:kind='x'>";
        const SECOND: &str = "<order id='8'>";
        const THIRD: &str = "<x:order id='9'>";
        for (path, expect) in [
            ("/shop/orders/order", vec![FIRST, SECOND, THIRD]),
            ("//order[@id='10']", vec!["<order id='10'/>"]),
            ("/shop/order", vec!["<order id='10'/>"]),
            ("/order", vec![]),
            ("/shop", vec!["<shop>"]),
            ("orders/order[2]", vec![SECOND]),
            ("//order[city='Linz']", vec![FIRST, THIRD]),
            ("//order[city='Linz'][2]", vec![THIRD]),
            ("//order[city = \"Linz\" and total > 10]", vec![FIRST]),
            ("//order[total<=7.0]", vec![SECOND]),
            ("//order[@kind]", vec![FIRST]),
            ("//order[contains(city, 'ie')]", vec![SECOND]),
            ("//order[starts-with(@id,'1')]", vec!["<order id='10'/>"]),
            ("//order[items/@x]", vec![]),
            ("//order//@id", vec![FIRST, SECOND, THIRD, "<order id='10'/>"]),
            ("/shop/orders//@id", vec![FIRST, SECOND, THIRD]),
            ("//item", vec!["<item>", "<item>", "<items>"]),
            ("//item[.='C']", vec!["<items>"]),
            ("/shop/*/order[@id!='8']", vec![FIRST, THIRD]),
        ] {
            if path.contains("items/") {
                assert!(Path::parse(path).is_err(), "{path}");
            } else {
                assert_eq!(rows(path), expect, "{path}");
            }
        }
    }

    #[test]
    fn shows_the_column() {
        let column = |path: &str| all(path)[0].1.clone();
        assert_eq!(column("//order[1]/city/text()").as_deref(), Some("city"));
        assert_eq!(column("//order/@id").as_deref(), Some("@id"));
        assert_eq!(column("//@kind").as_deref(), Some("@s:kind"));
        assert_eq!(column("//order"), None);
        assert_eq!(column("//item").as_deref(), Some("#text"));
    }

    #[test]
    fn one_of_several_has_its_own_row() {
        let first = |xml: &str| {
            let mut search = Search::new(Path::parse("//a").unwrap(), Encoding::Utf8);
            let found = search.next_in(&mut xml.as_bytes(), &mut |_| true).unwrap();
            let found = found.unwrap();
            (found.tables.len(), found.column.unwrap())
        };
        let own = |tables: usize, column: &str| (tables, column.to_owned());
        assert_eq!(first("<t><r><a>1</a><b><a/></b></r><r/></t>"), own(1, "a"));
        assert_eq!(first("<t><r><a>1</a><b/><a>2</a></r></t>"), own(2, "#text"));
    }

    #[test]
    fn explains_mistakes() {
        for path in ["", "//", "/a//", "a[", "a[1", "a[0]", "a[b=c]", "a]", "a/@b/c", "a[b='c]", "a b"] {
            assert!(Path::parse(path).is_err(), "{path}");
        }
    }
}
