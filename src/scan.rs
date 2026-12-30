//! Finds the tags of an XML file, in pieces of any size and without copying.

use memchr::{memchr, memchr3};
use std::ops::ControlFlow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `<a>`
    Open,
    /// `<a/>`
    Empty,
    /// `</a>`
    Close,
    /// `<![CDATA[...]]>`
    CData,
    /// A comment, a processing instruction or a DOCTYPE.
    Other,
}

/// A piece of markup, by its position in the file. What lies between two
/// tokens is text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub start: u64,
    /// Just after the closing `>`.
    pub end: u64,
}

#[derive(Clone, Copy)]
enum State {
    Text,
    /// After `<`.
    Lt,
    /// In a tag; `quote` is the open quotation mark, or 0.
    Tag {
        close: bool,
        quote: u8,
    },
    /// After `<!`.
    Bang,
    /// After `<!-`.
    BangDash,
    /// In `<![CDATA[`, with this many bytes seen after `<!`.
    CDataOpen(u8),
    /// The numbers count the `-` or `]` just seen, up to 2.
    Comment(u8),
    CData(u8),
    /// Whether `?` was just seen.
    Pi(bool),
    /// `comment` is 0 to 3 while `<!--` is being recognized, and 4 to 6 in a
    /// comment, with 0 to 2 dashes seen.
    Doctype {
        brackets: u32,
        quote: u8,
        comment: u8,
    },
}

/// Keeps its place between pieces, so a tag may be split anywhere.
pub struct Scanner {
    state: State,
    pos: u64,
    start: u64,
    last: u8,
}

impl Scanner {
    /// `pos` is the position in the file of the first byte that will be fed.
    /// It must be outside of any markup.
    pub fn new(pos: u64) -> Self {
        Self {
            state: State::Text,
            pos,
            start: pos,
            last: 0,
        }
    }

    /// Everything before this position was reported already, or is text.
    pub fn pending(&self) -> u64 {
        match self.state {
            State::Text => self.pos,
            _ => self.start,
        }
    }

    /// Whether the last piece ended inside of markup.
    pub fn in_markup(&self) -> bool {
        !matches!(self.state, State::Text)
    }

    /// Reports every token that ends in `data`. Stops early when `sink` breaks.
    pub fn feed(
        &mut self,
        data: &[u8],
        mut sink: impl FnMut(Token) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let base = self.pos;
        let mut i = 0;
        while i < data.len() {
            let mut found = None;
            match self.state {
                State::Text => {
                    let Some(n) = memchr(b'<', &data[i..]) else {
                        break;
                    };
                    i += n;
                    self.start = base + i as u64;
                    self.state = State::Lt;
                }
                State::Lt => {
                    self.state = match data[i] {
                        b'!' => State::Bang,
                        b'?' => State::Pi(false),
                        b => State::Tag {
                            close: b == b'/',
                            quote: 0,
                        },
                    };
                }
                State::Tag { close, quote: 0 } => {
                    let Some(n) = memchr3(b'>', b'"', b'\'', &data[i..]) else {
                        break;
                    };
                    i += n;
                    if data[i] == b'>' {
                        let before = if i > 0 { data[i - 1] } else { self.last };
                        found = Some(if close {
                            Kind::Close
                        } else if before == b'/' {
                            Kind::Empty
                        } else {
                            Kind::Open
                        });
                    } else {
                        self.state = State::Tag {
                            close,
                            quote: data[i],
                        };
                    }
                }
                State::Tag { close, quote } => {
                    let Some(n) = memchr(quote, &data[i..]) else {
                        break;
                    };
                    i += n;
                    self.state = State::Tag { close, quote: 0 };
                }
                State::Bang => {
                    self.state = match data[i] {
                        b'-' => State::BangDash,
                        b'[' => State::CDataOpen(1),
                        _ => State::Doctype {
                            brackets: 0,
                            quote: 0,
                            comment: 0,
                        },
                    };
                }
                State::BangDash => {
                    self.state = if data[i] == b'-' {
                        State::Comment(0)
                    } else {
                        State::Text
                    };
                }
                State::CDataOpen(seen) => {
                    self.state = if seen + 1 == "[CDATA[".len() as u8 {
                        State::CData(0)
                    } else {
                        State::CDataOpen(seen + 1)
                    };
                }
                State::Comment(0) => {
                    let Some(n) = memchr(b'-', &data[i..]) else {
                        break;
                    };
                    i += n;
                    self.state = State::Comment(1);
                }
                State::Comment(seen) => match data[i] {
                    b'>' if seen == 2 => found = Some(Kind::Other),
                    b'-' => self.state = State::Comment(2),
                    _ => self.state = State::Comment(0),
                },
                State::CData(0) => {
                    let Some(n) = memchr(b']', &data[i..]) else {
                        break;
                    };
                    i += n;
                    self.state = State::CData(1);
                }
                State::CData(seen) => match data[i] {
                    b'>' if seen == 2 => found = Some(Kind::CData),
                    b']' => self.state = State::CData(2),
                    _ => self.state = State::CData(0),
                },
                State::Pi(question) => match data[i] {
                    b'>' if question => found = Some(Kind::Other),
                    b => self.state = State::Pi(b == b'?'),
                },
                State::Doctype {
                    mut brackets,
                    mut quote,
                    mut comment,
                } => {
                    let b = data[i];
                    if comment >= 4 {
                        comment = match (comment, b) {
                            (6, b'>') => 0,
                            (5 | 6, b'-') => 6,
                            (4, b'-') => 5,
                            _ => 4,
                        };
                    } else if quote != 0 {
                        if b == quote {
                            quote = 0;
                        }
                    } else {
                        comment = match (comment, b) {
                            (_, b'<') => 1,
                            (1, b'!') => 2,
                            (2, b'-') => 3,
                            (3, b'-') => 4,
                            _ => 0,
                        };
                        match b {
                            b'"' | b'\'' => quote = b,
                            b'[' => brackets += 1,
                            b']' => brackets = brackets.saturating_sub(1),
                            b'>' if brackets == 0 => found = Some(Kind::Other),
                            _ => {}
                        }
                    }
                    self.state = State::Doctype {
                        brackets,
                        quote,
                        comment,
                    };
                }
            }
            i += 1;
            if let Some(kind) = found {
                self.state = State::Text;
                let token = Token {
                    kind,
                    start: self.start,
                    end: base + i as u64,
                };
                if sink(token).is_break() {
                    self.pos = token.end;
                    return ControlFlow::Break(());
                }
            }
        }
        self.pos = base + data.len() as u64;
        if let Some(&last) = data.last() {
            self.last = last;
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0"?><!DOCTYPE a [<!-- don't > --><!ENTITY x "]>">]>
<a t="1 > 0" u='"/>'><!-- <b> -- - --><b/><c x="/"></c><![CDATA[<d>]]]></a>"#;

    fn scan(piece: usize) -> Vec<(Kind, &'static str)> {
        let mut scanner = Scanner::new(0);
        let mut out = Vec::new();
        for data in SAMPLE.as_bytes().chunks(piece) {
            let _ = scanner.feed(data, |t| {
                out.push((t.kind, &SAMPLE[t.start as usize..t.end as usize]));
                ControlFlow::Continue(())
            });
        }
        out
    }

    #[test]
    fn finds_every_token() {
        assert_eq!(
            scan(SAMPLE.len()),
            [
                (Kind::Other, r#"<?xml version="1.0"?>"#),
                (
                    Kind::Other,
                    r#"<!DOCTYPE a [<!-- don't > --><!ENTITY x "]>">]>"#
                ),
                (Kind::Open, r#"<a t="1 > 0" u='"/>'>"#),
                (Kind::Other, "<!-- <b> -- - -->"),
                (Kind::Empty, "<b/>"),
                (Kind::Open, r#"<c x="/">"#),
                (Kind::Close, "</c>"),
                (Kind::CData, "<![CDATA[<d>]]]>"),
                (Kind::Close, "</a>"),
            ]
        );
    }

    #[test]
    fn pieces_may_split_anywhere() {
        let whole = scan(SAMPLE.len());
        for piece in 1..40 {
            assert_eq!(scan(piece), whole, "pieces of {piece} bytes");
        }
    }
}
