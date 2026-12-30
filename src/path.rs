//! Finds elements by their path, written as in XPath: `//order[@id='7']/city`.
//! The file is read once from start to end, however deep the elements are.

use crate::ahead::Ahead;
use crate::fast::FastSet;
use crate::rows::{
    Encoding, Place, decode, decoded, element, encode, name_in, places_in, text_in,
};
use crate::scan::{Kind, Scanner, Token};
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
/// How many steps a path has at most. Each is a bit of a number.
const STEPS: usize = 60;

/// A name to look for, as it is written in the file.
#[derive(Clone, Debug, PartialEq)]
struct Name {
    text: String,
    bytes: Vec<u8>,
}

impl Name {
    fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            bytes: text.as_bytes().to_vec(),
        }
    }

    /// Whether `name` is this one, which may leave out the prefix.
    fn is(&self, name: &[u8]) -> bool {
        name == self.bytes
            || (!self.bytes.contains(&b':')
                && name.strip_suffix(self.bytes.as_slice()).is_some_and(|prefix| {
                    prefix.iter().position(|&b| b == b':') == prefix.len().checked_sub(1)
                }))
    }
}

/// A value to compare with.
#[derive(Clone, Debug, PartialEq)]
struct Wanted {
    text: String,
    number: Option<f64>,
}

impl Wanted {
    fn new(text: String) -> Self {
        Self {
            number: text.trim().parse().ok(),
            text,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum What {
    Attribute(Name),
    Child(Name),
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
    Is(What, Compare, Wanted),
}

#[derive(Clone, Debug, PartialEq)]
struct Step {
    /// After `//`: at any depth.
    deep: bool,
    /// None for `*`.
    name: Option<Name>,
    tests: Vec<Test>,
}

/// What to look for.
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    steps: Vec<Step>,
    /// The attribute at the end, as in `//order/@id`.
    attribute: Option<Name>,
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
            return Ok(What::Attribute(Name::new(self.name()?)));
        }
        if self.take("text()") || self.take(".") {
            return Ok(What::Text);
        }
        Ok(What::Child(Name::new(self.name()?)))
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
                let value = Wanted::new(self.value()?);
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
                return Ok(Test::Is(what, compare, Wanted::new(self.value()?)));
            }
        }
        Ok(Test::Has(what))
    }

    fn step(&mut self, deep: bool) -> Result<Step, String> {
        let name = if self.take("*") {
            None
        } else {
            Some(Name::new(self.name()?))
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
                path.attribute = Some(Name::new(reader.name()?));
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
            if path.steps.len() > STEPS {
                return Err("The path is too long.".into());
            }
            reader.space();
            if reader.rest.is_empty() {
                return Ok(path);
            }
        }
    }
}

impl Path {
    /// The same, for names in a file of this encoding.
    fn encoded(mut self, encoding: Encoding) -> Self {
        let change = |name: &mut Name| name.bytes = encode(encoding, &name.text);
        for step in &mut self.steps {
            step.name.iter_mut().for_each(change);
            for test in &mut step.tests {
                if let Test::Has(what) | Test::Is(what, ..) = test
                    && let What::Attribute(name) | What::Child(name) = what
                {
                    change(name);
                }
            }
        }
        self.attribute.iter_mut().for_each(change);
        self
    }
}

impl Compare {
    fn holds(self, text: &str, wanted: &Wanted) -> bool {
        let text = text.trim();
        let number = |test: fn(&f64, &f64) -> bool| {
            let numbers = wanted.number.and_then(|b| Some((text.parse().ok()?, b)));
            numbers.is_some_and(|(a, b)| test(&a, &b))
        };
        let wanted = wanted.text.as_str();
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
        match self {
            Self::Attribute(wanted) => places_in(tag).any(|(name, value)| {
                wanted.is(&tag[name]) && test(&text_in(encoding, &tag[value]))
            }),
            Self::Child(wanted) => any_text(encoding, look, Some(wanted), test),
            Self::Text => any_text(encoding, look, None, test),
        }
    }
}

/// Whether the text of the element at the start of `look` passes, or that of
/// one of its children of this name. Text in other elements does not count.
fn any_text(
    encoding: Encoding,
    look: &[u8],
    child: Option<&Name>,
    test: impl Fn(&str) -> bool,
) -> bool {
    let level = if child.is_some() { 2 } else { 1 };
    let (mut depth, mut from, mut text) = (0u64, 0, String::new());
    // Whether the last element at that level is one to look at, and is open.
    let (mut inside, mut passes) = (false, false);
    let _ = Scanner::new(0).feed(look, |token| {
        let (start, end) = (token.start as usize, token.end as usize);
        if inside && depth == level {
            text.push_str(&text_in(encoding, &look[from..start]));
        }
        from = end;
        match token.kind {
            Kind::Open | Kind::Empty => {
                depth += 1;
                if depth == level {
                    inside = child.is_none_or(|child| child.is(name_in(&look[start..end])));
                    text.clear();
                }
            }
            Kind::CData if inside && depth == level => {
                let data = &look[start + "<![CDATA[".len()..end - "]]>".len()];
                text.push_str(&decoded(encoding, data));
            }
            _ => {}
        }
        if matches!(token.kind, Kind::Empty | Kind::Close) {
            if inside && depth == level {
                passes = test(text.trim());
                inside = false;
            }
            depth -= 1;
        }
        if passes || depth == 0 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    if inside && !passes {
        // It goes on after what is looked at.
        let rest = if depth == level { &look[from..] } else { &[] };
        let len = memchr::memchr(b'<', rest).unwrap_or(rest.len());
        text.push_str(&text_in(encoding, &rest[..len]));
        passes = test(text.trim());
    }
    passes
}

/// An element that is open, and what its children may match.
#[derive(Clone, Debug)]
struct Frame {
    offset: u64,
    /// Where its name starts in `Search::names`.
    start: usize,
    /// The numbers of the steps, as bits.
    next: u64,
    /// How many children passed up to a test: the step, the test, the number.
    counts: Vec<(usize, usize, u64)>,
    /// The names of the children so far that may be found.
    names: FastSet<Vec<u8>>,
}

impl Frame {
    fn new(offset: u64, start: usize, next: u64) -> Self {
        Self {
            offset,
            start,
            next,
            counts: Vec::new(),
            names: FastSet::default(),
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
    /// The names of the elements that are open, one after another.
    names: Vec<u8>,
    /// How deep it is in an element in which nothing can match.
    skip: u64,
    /// Where to go on.
    at: u64,
}

impl Search {
    pub fn new(path: Path, encoding: Encoding) -> Self {
        Self {
            path: Arc::new(path.encoded(encoding)),
            encoding,
            frames: vec![Frame::new(0, 0, 1)],
            names: Vec::new(),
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
        self.next_in(&mut Ahead::new(file, u64::MAX)?, progress)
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
                if self.frames.len() > 1
                    && let Some(closed) = self.frames.pop()
                {
                    self.names.truncate(closed.start);
                }
                None
            }
            Kind::CData | Kind::Other => None,
        }
    }

    fn open(&mut self, token: Token, rest: &[u8]) -> Option<Found> {
        let path = &*self.path;
        let encoding = self.encoding;
        let tag = &rest[..(token.end - token.start) as usize];
        let name = name_in(tag);
        let parent = self.frames.last_mut()?;
        let (mut next, mut matches, mut may_match) = (0u64, false, false);
        let mut left = parent.next;
        while left != 0 {
            let number = left.trailing_zeros() as usize;
            left &= left - 1;
            let step = &path.steps[number];
            if step.deep {
                next |= 1 << number;
            }
            if step.name.as_ref().is_some_and(|wanted| !wanted.is(name)) {
                continue;
            }
            let after = path.steps.len() - number - 1;
            let ends = after == 0 || (path.own && after == 1);
            may_match |= ends;
            let passes = step.tests.iter().enumerate().all(|(n, test)| match test {
                Test::Number(wanted) => parent.count(number, n) == *wanted,
                Test::Has(what) => what.any(encoding, tag, rest, |_| true),
                Test::Is(what, compare, wanted) => {
                    what.any(encoding, tag, rest, |text| compare.holds(text, wanted))
                }
            });
            if passes {
                matches |= ends;
                if after > 0 {
                    next |= 1 << (number + 1);
                }
            }
        }
        let again = may_match && parent.names.contains(name);
        if may_match && !again && parent.names.len() < NAMES {
            parent.names.insert(name.to_vec());
        }
        // As it is written in the file.
        let mut attribute = None;
        if matches && let Some(wanted) = &path.attribute {
            let found = places_in(tag).find(|(name, _)| wanted.is(&tag[name.clone()]));
            matches = found.is_some();
            attribute = found.map(|(name, _)| decode(encoding, &tag[name]));
        }
        let found = matches
            .then(|| self.found(token.start, &decode(encoding, name), attribute, again, rest));
        if token.kind == Kind::Open {
            if next == 0 {
                self.skip = 1;
            } else {
                self.frames.push(Frame::new(token.start, self.names.len(), next));
                self.names.extend_from_slice(name);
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
        let ends = self.frames[1..].iter().skip(1).map(|f| f.start);
        let ends = ends.chain([self.names.len()]);
        let open = self.frames[1..].iter().zip(ends).map(|(frame, end)| Place {
            offset: frame.offset,
            name: decode(self.encoding, &self.names[frame.start..end]),
        });
        let mut tables: Vec<Place> = open.collect();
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
            ("//order[items]", vec![FIRST, SECOND]),
            ("//orders[order='']", vec!["<orders>"]),
            ("//x:order", vec![THIRD]),
            ("//y:order", vec![]),
            ("//order[total='12.5']/items/item[2]", vec!["<item>"]),
            ("/shop/*/order[@id!='8']", vec![FIRST, THIRD]),
        ] {
            if path.contains("items/@") {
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
    fn looks_at_texts() {
        let any = |look: &str, child: Option<&str>, wanted: &str| {
            let child = child.map(Name::new);
            any_text(Encoding::Utf8, look.as_bytes(), child.as_ref(), |text| text == wanted)
        };
        let xml = "<r> a<b>x&amp;y</b><c/><b><![CDATA[<z>]]> 1<d>no</d></b>c </r><b>out</b>";
        for wanted in ["x&y", "<z> 1"] {
            assert!(any(xml, Some("b"), wanted), "{wanted}");
        }
        assert!(any(xml, Some("c"), "") && any(xml, None, "ac"));
        assert!(!any(xml, Some("b"), "out") && !any(xml, Some("d"), "no"));
        // The end is missing.
        assert!(any("<r><b>12", Some("b"), "12") && any("<r>12<b", None, "12"));
        let polish = Path::parse("//łąka").unwrap();
        let encoding = crate::rows::encoding_of(b"<?xml version='1.0' encoding='iso-8859-2'?>");
        let mut search = Search::new(polish, encoding.unwrap());
        let mut xml = &b"<a><\xB3\xB1ka/></a>"[..];
        let found = search.next_in(&mut xml, &mut |_| true).unwrap().unwrap();
        assert_eq!((found.tables.len(), found.row), (1, Some(3)));
    }

    #[test]
    fn explains_mistakes() {
        for path in ["", "//", "/a//", "a[", "a[1", "a[0]", "a[b=c]", "a]", "a/@b/c", "a[b='c]", "a b"] {
            assert!(Path::parse(path).is_err(), "{path}");
        }
    }
}
