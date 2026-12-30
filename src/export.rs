//! Writes the rows of a table in other formats, always in UTF-8.

use crate::find::leaves;
use crate::rows::{Encoding, attributes_in, decode, name_in, unescape};
use crate::scan::{Kind, Scanner};
use crate::stream::Rows;
use crate::tools::Counted;
use std::collections::HashMap;
use std::io;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};

/// Files with random names would add columns without end.
const COLUMNS: usize = 10_000;
/// How deep elements may be in one another.
const DEPTH: usize = 200;

/// Finds the columns of a table, for the first line of a CSV file.
pub(crate) struct Columns {
    encoding: Encoding,
    names: Vec<String>,
    places: HashMap<String, usize>,
}

impl Columns {
    pub fn new(encoding: Encoding) -> Self {
        Self {
            encoding,
            names: Vec::new(),
            places: HashMap::new(),
        }
    }
}

impl Rows for Columns {
    fn outside(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        for leaf in leaves(self.encoding, bytes) {
            if !self.places.contains_key(&leaf.column) {
                self.places.insert(leaf.column.clone(), self.names.len());
                self.names.push(leaf.column);
            }
        }
        if self.names.len() > COLUMNS {
            return Err(io::Error::other("The table has more than 10,000 columns."));
        }
        Ok(())
    }
}

pub(crate) struct Csv<'a, 'b> {
    out: &'a mut Counted<'b>,
    columns: Columns,
    separator: char,
    count: &'a AtomicU64,
}

impl<'a, 'b> Csv<'a, 'b> {
    pub fn new(
        out: &'a mut Counted<'b>,
        columns: Columns,
        separator: char,
        count: &'a AtomicU64,
    ) -> io::Result<Self> {
        // The mark at the start tells Excel that this is UTF-8.
        out.put("\u{feff}".as_bytes())?;
        let mut csv = Self {
            out,
            columns,
            separator,
            count,
        };
        let names = csv.columns.names.clone();
        csv.line(&names)?;
        Ok(csv)
    }

    fn line(&mut self, values: &[String]) -> io::Result<()> {
        let mut line = String::new();
        for (n, value) in values.iter().enumerate() {
            if n > 0 {
                line.push(self.separator);
            }
            if value.contains([self.separator, '"', '\n', '\r']) {
                line.push('"');
                line += &value.replace('"', "\"\"");
                line.push('"');
            } else {
                line += value;
            }
        }
        line += "\r\n";
        self.out.put(line.as_bytes())
    }
}

impl Rows for Csv<'_, '_> {
    fn outside(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        let mut values = vec![String::new(); self.columns.names.len()];
        for leaf in leaves(self.columns.encoding, bytes) {
            let Some(&place) = self.columns.places.get(&leaf.column) else {
                continue;
            };
            let value = &mut values[place];
            if !value.is_empty() {
                *value += "; ";
            }
            *value += &leaf.text;
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        self.line(&values)
    }
}

/// An element, for JSON.
#[derive(Default)]
struct Node {
    name: String,
    attributes: Vec<(String, String)>,
    children: Vec<Node>,
    text: String,
}

fn node_of(encoding: Encoding, row: &[u8]) -> io::Result<Node> {
    // The first one stands for what is around the row.
    let mut open = vec![Node::default()];
    let mut from = 0;
    let mut deep = false;
    let _ = Scanner::new(0).feed(row, |token| {
        let range = token.start as usize..token.end as usize;
        if let Some(last) = open.last_mut() {
            last.text += &unescape(&decode(encoding, &row[from..range.start]));
        }
        from = range.end;
        let tag = &row[range];
        if token.kind == Kind::CData
            && let Some(last) = open.last_mut()
        {
            last.text += &decode(encoding, &tag["<![CDATA[".len()..tag.len() - "]]>".len()]);
        }
        if matches!(token.kind, Kind::Open | Kind::Empty) {
            let attributes = attributes_in(encoding, tag).into_iter();
            open.push(Node {
                name: decode(encoding, name_in(tag)),
                attributes: attributes.map(|a| (a.name, a.value)).collect(),
                ..Node::default()
            });
        }
        if matches!(token.kind, Kind::Close | Kind::Empty)
            && let Some(closed) = open.pop()
            && let Some(parent) = open.last_mut()
        {
            parent.children.push(closed);
        }
        deep = open.len() > DEPTH;
        if deep {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    if deep {
        return Err(io::Error::other("The elements of a row are too deep in one another."));
    }
    let row = open.into_iter().next().and_then(|mut n| n.children.pop());
    Ok(row.unwrap_or_default())
}

fn string(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0'..='\x1F' => out.push_str(&format!("\\u{:04x}", c as u32)),
            _ => out.push(c),
        }
    }
    out.push('"');
}

/// Text for an element with nothing but text. Otherwise an object, with `@`
/// before the names of attributes, and lists of elements of the same name.
fn value(node: &Node, is_row: bool, out: &mut String) {
    let text = node.text.trim();
    if !is_row && node.attributes.is_empty() && node.children.is_empty() {
        return string(text, out);
    }
    out.push('{');
    let mut first = true;
    let mut key = |name: &str, out: &mut String| {
        if !std::mem::take(&mut first) {
            out.push(',');
        }
        string(name, out);
        out.push(':');
    };
    for (name, value) in &node.attributes {
        key(&format!("@{name}"), out);
        string(value, out);
    }
    let mut groups: Vec<Vec<&Node>> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for child in &node.children {
        let place = *places.entry(&child.name).or_insert(groups.len());
        if place == groups.len() {
            groups.push(Vec::new());
        }
        groups[place].push(child);
    }
    for group in groups {
        key(&group[0].name, out);
        if let [only] = group[..] {
            value(only, false, out);
            continue;
        }
        for (n, child) in group.into_iter().enumerate() {
            out.push(if n == 0 { '[' } else { ',' });
            value(child, false, out);
        }
        out.push(']');
    }
    if !text.is_empty() {
        key("#text", out);
        string(text, out);
    }
    out.push('}');
}

/// A list with an object for every row.
pub(crate) struct Json<'a, 'b> {
    out: &'a mut Counted<'b>,
    encoding: Encoding,
    count: &'a AtomicU64,
    first: bool,
}

impl<'a, 'b> Json<'a, 'b> {
    pub fn new(
        out: &'a mut Counted<'b>,
        encoding: Encoding,
        count: &'a AtomicU64,
    ) -> io::Result<Self> {
        out.put(b"[")?;
        Ok(Self {
            out,
            encoding,
            count,
            first: true,
        })
    }

    pub fn finish(self) -> io::Result<()> {
        self.out.put(b"\n]\n")
    }
}

impl Rows for Json<'_, '_> {
    fn outside(&mut self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn row(&mut self, _: u64, bytes: &[u8]) -> io::Result<()> {
        let mut line = String::from(if self.first { "\n" } else { ",\n" });
        self.first = false;
        value(&node_of(self.encoding, bytes)?, true, &mut line);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.out.put(line.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_of_a_row() {
        let xml = b"<r><l>1</l><m a='\"'>x<!-- --> y</m><l/><n><![CDATA[a\n\\]]></n></r>";
        let mut out = String::new();
        value(&node_of(Encoding::Utf8, xml).unwrap(), true, &mut out);
        let expect =
            r#"{"l":["1",""],"m":{"@a":"\"","#text":"x y"},"n":"a\n\\"}"#;
        assert_eq!(out, expect);
        let deep = "<a>".repeat(300);
        assert!(node_of(Encoding::Utf8, deep.as_bytes()).is_err());
    }
}
