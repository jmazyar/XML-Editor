//! The simple types of XSD: what the text of an element or attribute may be.

use regex::Regex;
use std::cmp::Ordering;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Atom {
    /// Any text. The words in it are only what `Space` makes of them.
    Text,
    Boolean,
    Decimal,
    /// With the smallest and the largest value.
    Integer(Option<&'static str>, Option<&'static str>),
    Float,
    DateTime,
    Date,
    Time,
    Year,
    YearMonth,
    Month,
    MonthDay,
    Day,
    Duration,
    Hex,
    Base64,
    Name,
    /// Without a colon.
    PlainName,
    /// Letters that names have, in any order.
    NameToken,
    Language,
    /// A name with a prefix, whose length means nothing.
    Qualified,
}

/// What happens to space in a value before it is looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Space {
    Keep,
    /// Line breaks and tabs become spaces.
    Replace,
    /// Several spaces become one, and none stay at the ends.
    Collapse,
}

#[derive(Clone, Debug)]
pub(crate) enum Variety {
    Atom(Atom),
    List(Arc<Simple>),
    Union(Vec<Arc<Simple>>),
}

#[derive(Clone, Debug)]
pub(crate) enum Rule {
    /// One of them has to match.
    Patterns(Vec<Regex>),
    Values(Vec<String>),
    Length(u64),
    MinLength(u64),
    MaxLength(u64),
    /// How the value has to compare with another one, and how that is said.
    Bound(String, fn(Ordering) -> bool, &'static str),
    Digits(u64),
    Fraction(u64),
}

#[derive(Clone, Debug)]
pub(crate) struct Simple {
    pub variety: Variety,
    pub space: Space,
    pub rules: Vec<Rule>,
}

/// The type of this name that XSD itself has.
pub(crate) fn built_in(name: &str) -> Option<Simple> {
    let integer = |min, max| Atom::Integer(min, max);
    let atom = match name {
        "string" | "normalizedString" | "token" | "anySimpleType" | "anyAtomicType" | "anyURI" => {
            Atom::Text
        }
        "boolean" => Atom::Boolean,
        "decimal" => Atom::Decimal,
        "integer" => integer(None, None),
        "nonPositiveInteger" => integer(None, Some("0")),
        "negativeInteger" => integer(None, Some("-1")),
        "nonNegativeInteger" => integer(Some("0"), None),
        "positiveInteger" => integer(Some("1"), None),
        "long" => integer(Some("-9223372036854775808"), Some("9223372036854775807")),
        "int" => integer(Some("-2147483648"), Some("2147483647")),
        "short" => integer(Some("-32768"), Some("32767")),
        "byte" => integer(Some("-128"), Some("127")),
        "unsignedLong" => integer(Some("0"), Some("18446744073709551615")),
        "unsignedInt" => integer(Some("0"), Some("4294967295")),
        "unsignedShort" => integer(Some("0"), Some("65535")),
        "unsignedByte" => integer(Some("0"), Some("255")),
        "float" | "double" => Atom::Float,
        "dateTime" => Atom::DateTime,
        "date" => Atom::Date,
        "time" => Atom::Time,
        "gYear" => Atom::Year,
        "gYearMonth" => Atom::YearMonth,
        "gMonth" => Atom::Month,
        "gMonthDay" => Atom::MonthDay,
        "gDay" => Atom::Day,
        "duration" => Atom::Duration,
        "hexBinary" => Atom::Hex,
        "base64Binary" => Atom::Base64,
        "Name" => Atom::Name,
        "NCName" | "ID" | "IDREF" | "ENTITY" => Atom::PlainName,
        "NMTOKEN" => Atom::NameToken,
        "language" => Atom::Language,
        "QName" | "NOTATION" => Atom::Qualified,
        "NMTOKENS" | "IDREFS" | "ENTITIES" => {
            let item = match name {
                "NMTOKENS" => "NMTOKEN",
                _ => "IDREF",
            };
            return Some(Simple {
                variety: Variety::List(Arc::new(built_in(item)?)),
                space: Space::Collapse,
                rules: vec![Rule::MinLength(1)],
            });
        }
        _ => return None,
    };
    Some(Simple {
        variety: Variety::Atom(atom),
        space: match name {
            "string" | "anySimpleType" | "anyAtomicType" => Space::Keep,
            "normalizedString" => Space::Replace,
            _ => Space::Collapse,
        },
        rules: Vec::new(),
    })
}

/// A number, as its sign and its digits without zeros at both ends.
#[derive(Debug, PartialEq, Eq)]
struct Number<'a> {
    negative: bool,
    whole: &'a str,
    fraction: &'a str,
}

fn number(text: &str) -> Option<Number<'_>> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let right = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
    if whole.len() + fraction.len() == 0 || !right(whole) || !right(fraction) {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    Some(Number {
        negative: text.starts_with('-') && whole.len() + fraction.len() > 0,
        whole,
        fraction,
    })
}

impl Number<'_> {
    fn compare(&self, other: &Self) -> Ordering {
        let size = (self.whole.len().cmp(&other.whole.len()))
            .then_with(|| self.whole.cmp(other.whole))
            .then_with(|| self.fraction.cmp(other.fraction));
        match (self.negative, other.negative) {
            (false, false) => size,
            (true, true) => size.reverse(),
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
        }
    }
}

fn float(text: &str) -> Option<f64> {
    match text {
        "INF" => Some(f64::INFINITY),
        "-INF" => Some(f64::NEG_INFINITY),
        "NaN" => Some(f64::NAN),
        _ if text.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b)) => text.parse().ok(),
        _ => None,
    }
}

/// A number of exactly so many digits.
fn digits(text: &str, len: usize) -> Option<i64> {
    let right = text.len() == len && text.bytes().all(|b| b.is_ascii_digit());
    right.then(|| text.parse().ok()).flatten()
}

/// The days since 1970-01-01.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

fn day_of(year: i64, month: i64, day: i64) -> Option<i64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    (1..=last).contains(&day).then(|| days(year, month, day))
}

fn year_of(text: &str) -> Option<i64> {
    let year = text.strip_prefix('-').unwrap_or(text);
    let right = year.len() >= 4 && (year.len() == 4 || !year.starts_with('0'));
    let number = digits(year, year.len()).filter(|_| right && year.len() < 12)?;
    Some(if text.starts_with('-') { -number } else { number })
}

/// The seconds since midnight, with the digits after them.
fn seconds_of(text: &str) -> Option<(i64, String)> {
    let mut parts = text.split(':');
    let (hour, minute, second) = (parts.next()?, parts.next()?, parts.next()?);
    let (second, fraction) = match second.split_once('.') {
        Some((second, fraction)) if !fraction.is_empty() => (second, fraction),
        Some(_) => return None,
        None => (second, ""),
    };
    if !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (hour, minute, second) = (digits(hour, 2)?, digits(minute, 2)?, digits(second, 2)?);
    let fraction = fraction.trim_end_matches('0').to_owned();
    let midnight = (hour, minute, second) == (24, 0, 0) && fraction.is_empty();
    let right = midnight || (hour < 24 && minute < 60 && second < 60);
    (parts.next().is_none() && right).then_some((hour * 3600 + minute * 60 + second, fraction))
}

/// A point in time that can be compared with others of the same type. Without a
/// time zone, it counts as UTC.
fn moment(atom: Atom, text: &str) -> Option<(i64, String)> {
    let (text, zone) = match text.strip_suffix('Z') {
        Some(text) => (text, 0),
        None => {
            let at = text.len().checked_sub(6).filter(|&at| text.is_char_boundary(at));
            let zone = at.map(|at| text.split_at(at));
            match zone {
                Some((text, zone))
                    if zone.starts_with(['+', '-'])
                        && zone.is_ascii()
                        && zone.as_bytes()[3] == b':' =>
                {
                    let (hours, minutes) = (digits(&zone[1..3], 2)?, digits(&zone[4..], 2)?);
                    if hours * 60 + minutes > 14 * 60 || minutes > 59 {
                        return None;
                    }
                    let seconds = (hours * 60 + minutes) * 60;
                    (text, if zone.starts_with('-') { -seconds } else { seconds })
                }
                _ => (text, 0),
            }
        }
    };
    let month_and_day = |text: &str| -> Option<(i64, i64)> {
        let (month, day) = text.split_once('-')?;
        Some((digits(month, 2)?, digits(day, 2)?))
    };
    let date = |text: &str| -> Option<i64> {
        let split = text.len().checked_sub(6)?;
        let (year, rest) = (text.get(..split)?, text.get(split..)?);
        let (month, day) = month_and_day(rest.strip_prefix('-')?)?;
        day_of(year_of(year)?, month, day)
    };
    let (day, seconds, fraction) = match atom {
        Atom::DateTime => {
            let (day, time) = text.split_once('T')?;
            let (seconds, fraction) = seconds_of(time)?;
            (date(day)?, seconds, fraction)
        }
        Atom::Date => (date(text)?, 0, String::new()),
        Atom::Time => {
            let (seconds, fraction) = seconds_of(text)?;
            (0, seconds, fraction)
        }
        Atom::Year => (day_of(year_of(text)?, 1, 1)?, 0, String::new()),
        Atom::YearMonth => {
            let (year, month) = text.rsplit_once('-')?;
            (day_of(year_of(year)?, digits(month, 2)?, 1)?, 0, String::new())
        }
        Atom::Month => {
            let month = digits(text.strip_prefix("--")?, 2)?;
            (day_of(2000, month, 1)?, 0, String::new())
        }
        Atom::MonthDay => {
            let (month, day) = month_and_day(text.strip_prefix("--")?)?;
            (day_of(2000, month, day)?, 0, String::new())
        }
        Atom::Day => {
            let day = digits(text.strip_prefix("---")?, 2)?;
            (day_of(2000, 1, day)?, 0, String::new())
        }
        _ => return None,
    };
    Some((day * 86_400 + seconds - zone, fraction))
}

/// Whether it is written as in `P1Y2M3DT4H5M6.7S`.
fn is_duration(text: &str) -> bool {
    let text = text.strip_prefix('-').unwrap_or(text);
    let Some(text) = text.strip_prefix('P') else {
        return false;
    };
    let (date, time) = match text.split_once('T') {
        Some((date, time)) => (date, Some(time)),
        None => (text, None),
    };
    // Each unit at most once, in this order. Returns how many there are.
    let parts = |mut text: &str, units: &str| -> Option<usize> {
        let (mut units, mut count) = (units.chars(), 0);
        while !text.is_empty() {
            let end = text.find(|c: char| !c.is_ascii_digit() && c != '.')?;
            let (amount, rest) = text.split_at(end);
            let unit = rest.chars().next()?;
            units.find(|&u| u == unit)?;
            let whole = amount.bytes().all(|b| b.is_ascii_digit());
            let fraction = amount.split_once('.').is_some_and(|(a, b)| {
                unit == 'S' && !a.is_empty() && !b.is_empty() && !b.contains('.')
            });
            if amount.is_empty() || !(whole || fraction) {
                return None;
            }
            text = &rest[unit.len_utf8()..];
            count += 1;
        }
        Some(count)
    };
    let Some(count) = parts(date, "YMD") else {
        return false;
    };
    match time {
        Some(time) => parts(time, "HMS").is_some_and(|count| count > 0),
        None => count > 0,
    }
}

/// The number of bytes, if it is right.
fn base64(text: &str) -> Option<u64> {
    let letters: Vec<u8> = text.bytes().filter(|&b| b != b' ').collect();
    let end = letters.iter().take_while(|&&b| b != b'=').count();
    let inside = |b: &u8| b.is_ascii_alphanumeric() || b"+/".contains(b);
    let right = letters.len().is_multiple_of(4)
        && letters.len() - end <= 2
        && letters[..end].iter().all(inside)
        && letters[end..].iter().all(|&b| b == b'=');
    right.then_some(end as u64 * 3 / 4)
}

fn in_name(c: char) -> bool {
    c.is_alphanumeric() || "_-.:·".contains(c) || (!c.is_ascii() && !c.is_whitespace())
}

fn is_name(text: &str) -> bool {
    text.chars().all(in_name)
        && text.starts_with(|c: char| !c.is_ascii_digit() && !"-.·".contains(c))
}

impl Atom {
    /// What the value should be, if it is something else.
    fn wrong(self, text: &str) -> Option<&'static str> {
        let (right, what) = match self {
            Self::Text => (true, ""),
            Self::Boolean => (
                ["true", "false", "1", "0"].contains(&text),
                "true or false",
            ),
            Self::Decimal => (number(text).is_some(), "a number"),
            Self::Integer(..) => (
                number(text).is_some() && !text.contains('.'),
                "a whole number",
            ),
            Self::Float => (float(text).is_some(), "a number"),
            Self::DateTime => (
                moment(self, text).is_some(),
                "a date and time, such as 2026-01-31T12:30:00",
            ),
            Self::Date => (moment(self, text).is_some(), "a date, such as 2026-01-31"),
            Self::Time => (moment(self, text).is_some(), "a time, such as 12:30:00"),
            Self::Year => (moment(self, text).is_some(), "a year, such as 2026"),
            Self::YearMonth => (moment(self, text).is_some(), "a month, such as 2026-01"),
            Self::Month => (moment(self, text).is_some(), "a month, such as --01"),
            Self::MonthDay => (
                moment(self, text).is_some(),
                "a month and day, such as --01-31",
            ),
            Self::Day => (moment(self, text).is_some(), "a day, such as ---31"),
            Self::Duration => (is_duration(text), "a duration, such as P1DT12H"),
            Self::Hex => (
                text.len().is_multiple_of(2) && text.bytes().all(|b| b.is_ascii_hexdigit()),
                "bytes as hexadecimal digits",
            ),
            Self::Base64 => (base64(text).is_some(), "bytes as Base64"),
            Self::Name => (is_name(text), "a name"),
            Self::PlainName => (
                is_name(text) && !text.contains(':'),
                "a name without a colon",
            ),
            Self::NameToken => (
                !text.is_empty() && text.chars().all(in_name),
                "a word of letters, digits and _-.:",
            ),
            Self::Language => (
                text.split('-').enumerate().all(|(n, part)| {
                    (1..=8).contains(&part.len())
                        && part.bytes().all(|b| {
                            b.is_ascii_alphabetic() || (n > 0 && b.is_ascii_digit())
                        })
                }),
                "a language, such as en-US",
            ),
            Self::Qualified => (
                is_name(text) && text.matches(':').count() < 2 && !text.ends_with(':'),
                "a name",
            ),
        };
        (!right).then_some(what)
    }

    /// None if the values can't be compared.
    fn compare(self, a: &str, b: &str) -> Option<Ordering> {
        match self {
            Self::Decimal | Self::Integer(..) => Some(number(a)?.compare(&number(b)?)),
            Self::Float => float(a)?.partial_cmp(&float(b)?),
            Self::Duration => None,
            _ => Some(moment(self, a)?.cmp(&moment(self, b)?)),
        }
    }

    fn equals(self, a: &str, b: &str) -> bool {
        let boolean = |text| matches!(text, "true" | "1");
        a == b
            || match self {
                Self::Boolean => boolean(a) == boolean(b),
                Self::Text
                | Self::Name
                | Self::PlainName
                | Self::NameToken
                | Self::Language
                | Self::Qualified
                | Self::Base64 => false,
                Self::Hex => a.eq_ignore_ascii_case(b),
                _ => self.compare(a, b) == Some(Ordering::Equal),
            }
    }
}

/// A value for a message, which should not be too long.
pub(crate) fn quoted(text: &str) -> String {
    const LONGEST: usize = 60;
    let mut short: String = text.chars().take(LONGEST).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    format!("“{short}”")
}

impl Simple {
    fn with_space(&self, text: &str) -> String {
        const BREAKS: [char; 3] = ['\t', '\n', '\r'];
        match self.space {
            Space::Keep => text.to_owned(),
            Space::Replace => text.replace(BREAKS, " "),
            Space::Collapse => {
                let words = text.split([' ', '\t', '\n', '\r']).filter(|w| !w.is_empty());
                words.collect::<Vec<_>>().join(" ")
            }
        }
    }

    /// Whether two values that are right are the same.
    pub fn equals(&self, a: &str, b: &str) -> bool {
        let (a, b) = (self.with_space(a), self.with_space(b));
        match &self.variety {
            Variety::Atom(atom) => atom.equals(&a, &b),
            Variety::List(item) => {
                let (a, b): (Vec<_>, Vec<_>) = (a.split(' ').collect(), b.split(' ').collect());
                a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| item.equals(a, b))
            }
            Variety::Union(types) => {
                a == b
                    || types
                        .iter()
                        .find(|t| t.check(&a).is_ok())
                        .is_some_and(|t| t.check(&b).is_ok() && t.equals(&a, &b))
            }
        }
    }

    /// Says what is wrong with a value.
    pub fn check(&self, text: &str) -> Result<(), String> {
        // For most values, nothing has to be done.
        let plain = self.space == Space::Keep
            || !text.bytes().any(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
        let clean;
        let text = if plain {
            text
        } else {
            clean = self.with_space(text);
            &clean
        };
        let mut length = None;
        match &self.variety {
            Variety::Atom(atom) => {
                if let Some(what) = atom.wrong(text) {
                    return Err(format!("{} is not {what}.", quoted(text)));
                }
                if let Atom::Integer(min, max) = atom {
                    let beyond = |bound: Option<&str>, way| {
                        bound.is_some_and(|bound| atom.compare(text, bound) == Some(way))
                    };
                    if beyond(*min, Ordering::Less) || beyond(*max, Ordering::Greater) {
                        let from = min.unwrap_or("any");
                        let to = max.unwrap_or("any");
                        return Err(format!(
                            "{} is out of range, which is from {from} to {to}.",
                            quoted(text)
                        ));
                    }
                }
                // Most types have no rules of their own.
                length = match atom {
                    _ if self.rules.is_empty() => None,
                    Atom::Hex => Some(text.len() as u64 / 2),
                    Atom::Base64 => base64(text),
                    Atom::Qualified => None,
                    _ => Some(text.chars().count() as u64),
                };
            }
            Variety::List(item) => {
                let mut count = 0;
                for word in text.split(' ').filter(|w| !w.is_empty()) {
                    item.check(word)?;
                    count += 1;
                }
                length = Some(count);
            }
            Variety::Union(types) => {
                if !types.is_empty() && types.iter().all(|t| t.check(text).is_err()) {
                    return Err(format!("{} fits none of the allowed types.", quoted(text)));
                }
            }
        }
        for rule in &self.rules {
            let wrong = |why: String| Err(format!("{} {why}.", quoted(text)));
            match rule {
                Rule::Patterns(patterns) => {
                    if !patterns.iter().any(|p| p.is_match(text)) {
                        return wrong("does not have the form that the schema asks for".into());
                    }
                }
                Rule::Values(values) => {
                    // The first test is cheap, and most often enough.
                    let same = values.iter().any(|v| v == text)
                        || values.iter().any(|v| self.equals(v, text));
                    if !same {
                        let shown: Vec<&str> = values.iter().take(8).map(String::as_str).collect();
                        let more = if values.len() > 8 { ", …" } else { "" };
                        return wrong(format!("is none of: {}{more}", shown.join(", ")));
                    }
                }
                Rule::Length(wanted) => {
                    if length.is_some_and(|length| length != *wanted) {
                        return wrong(format!("should have a length of {wanted}"));
                    }
                }
                Rule::MinLength(wanted) => {
                    if length.is_some_and(|length| length < *wanted) {
                        return wrong(format!("is shorter than {wanted}"));
                    }
                }
                Rule::MaxLength(wanted) => {
                    if length.is_some_and(|length| length > *wanted) {
                        return wrong(format!("is longer than {wanted}"));
                    }
                }
                Rule::Bound(bound, holds, words) => {
                    if let Variety::Atom(atom) = &self.variety
                        && atom.compare(text, bound).is_some_and(|order| !holds(order))
                    {
                        return wrong(format!("should be {words} {bound}"));
                    }
                }
                Rule::Digits(most) => {
                    let digits = number(text).map(|n| n.whole.len() + n.fraction.len());
                    if digits.is_some_and(|digits| digits as u64 > *most) {
                        return wrong(format!("has more than {most} digits"));
                    }
                }
                Rule::Fraction(most) => {
                    if number(text).is_some_and(|n| n.fraction.len() as u64 > *most) {
                        return wrong(format!("has more than {most} digits after the point"));
                    }
                }
            }
        }
        Ok(())
    }
}

/// A pattern of XSD, which differs a little from those of the library. None if
/// it has something that can't be translated.
pub(crate) fn pattern(text: &str) -> Option<Regex> {
    let mut out = String::from("^(?:");
    let mut chars = text.chars().peekable();
    // How deep it is in brackets, and whether one was just opened.
    let (mut inside, mut first) = (0u32, false);
    while let Some(c) = chars.next() {
        let was_first = std::mem::take(&mut first);
        match c {
            '\\' => {
                let next = chars.next()?;
                match next {
                    'i' => out.push_str(r"[\p{L}\p{Nl}_:]"),
                    'I' => out.push_str(r"[^\p{L}\p{Nl}_:]"),
                    'c' => out.push_str(r"[\p{L}\p{N}\p{M}_:.·\-]"),
                    'C' => out.push_str(r"[^\p{L}\p{N}\p{M}_:.·\-]"),
                    'd' => out.push_str(r"\p{Nd}"),
                    'D' => out.push_str(r"\P{Nd}"),
                    's' => out.push_str(r"[ \t\n\r]"),
                    'S' => out.push_str(r"[^ \t\n\r]"),
                    'w' => out.push_str(r"[^\p{P}\p{Z}\p{C}]"),
                    'W' => out.push_str(r"[\p{P}\p{Z}\p{C}]"),
                    'p' | 'P' | 'n' | 'r' | 't' => out.extend(['\\', next]),
                    _ if next.is_ascii_alphanumeric() => return None,
                    _ => out.push_str(&regex::escape(&next.to_string())),
                }
            }
            '[' => {
                // What follows a minus is taken away.
                if inside > 0 {
                    if !out.ends_with('-') {
                        return None;
                    }
                    out.push('-');
                }
                out.push('[');
                inside += 1;
                if chars.next_if_eq(&'^').is_some() {
                    out.push('^');
                }
                first = true;
            }
            ']' if inside > 0 => {
                if was_first {
                    return None;
                }
                out.push(']');
                inside -= 1;
            }
            // Only the start of a class and a range have a meaning in brackets.
            '^' | '&' | '~' if inside > 0 => out.extend(['\\', c]),
            '-' if inside > 0 => {
                let range = !was_first && !matches!(chars.peek(), Some(']'));
                out.push_str(if range { "-" } else { r"\-" });
            }
            '^' | '$' => out.extend(['\\', c]),
            '.' if inside == 0 => out.push_str(r"[^\n\r]"),
            c => out.push(c),
        }
    }
    out.push_str(")$");
    Regex::new(&out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(name: &str, text: &str) -> bool {
        built_in(name).unwrap().check(text).is_ok()
    }

    #[test]
    fn built_in_types() {
        for (name, right, wrong) in [
            ("string", vec!["", " a "], vec![]),
            ("boolean", vec!["true", " 0 "], vec!["TRUE", ""]),
            ("decimal", vec!["1", "-1.50", ".5", "+3."], vec!["", ".", "1e3", "1,5", "--1"]),
            ("integer", vec!["-0", "123456789012345678901234567890"], vec!["1.0", "a"]),
            ("byte", vec!["-128", "0127"], vec!["128", "-129"]),
            ("positiveInteger", vec!["1"], vec!["0", "-1"]),
            ("double", vec!["1e3", "INF", "NaN", "-.5"], vec!["inf", "infinity", "1e"]),
            (
                "date",
                vec!["2024-02-29", "2026-01-31Z", "2026-01-31-05:00", "-0044-03-15"],
                vec!["2023-02-29", "2026-1-31", "31.01.2026", "2026-13-01", "ä2026-01-01"],
            ),
            (
                "dateTime",
                vec!["2026-01-31T12:30:00", "2026-01-31T24:00:00", "2026-01-31T12:30:00.123+14:00"],
                vec!["2026-01-31", "2026-01-31T12:60:00", "2026-01-31T12:30:00+15:00", "2026-01-31T1:00:00"],
            ),
            ("time", vec!["10:20:30", "10:20:30.5Z"], vec!["10:20", "25:00:00", "10:20:30."]),
            ("gYear", vec!["2026", "-0001", "12026"], vec!["26", "02026"]),
            ("gYearMonth", vec!["2026-12"], vec!["2026-13"]),
            ("gMonthDay", vec!["--02-29"], vec!["--02-30", "02-01"]),
            ("gDay", vec!["---31"], vec!["---32"]),
            ("duration", vec!["P1Y", "-P1DT2H3.5S", "PT0S"], vec!["P", "PT", "P1DT", "1Y", "P1M1Y", "P1.5Y"]),
            ("hexBinary", vec!["", "0aFF"], vec!["0", "0g"]),
            ("base64Binary", vec!["", "YWJj", "YQ=="], vec!["YQ=", "Y?=="]),
            ("NCName", vec!["a-1", "größe"], vec!["1a", "a:b", "a b", ""]),
            ("NMTOKENS", vec!["a 1 -"], vec!["", "a ?"]),
            ("language", vec!["de", "en-US"], vec!["", "e_n", "en-"]),
        ] {
            for text in right {
                assert!(is(name, text), "{name}: {text}");
            }
            for text in wrong {
                assert!(!is(name, text), "{name}: {text}");
            }
        }
        assert!(built_in("number").is_none());
    }

    #[test]
    fn compares() {
        for (atom, a, b, order) in [
            (Atom::Decimal, "10", "9.99", Ordering::Greater),
            (Atom::Decimal, "-10", "-9", Ordering::Less),
            (Atom::Decimal, "-0.0", "0", Ordering::Equal),
            (Atom::Date, "2026-01-31", "2026-02-01", Ordering::Less),
            (Atom::DateTime, "2026-01-01T00:00:00+01:00", "2025-12-31T23:00:00Z", Ordering::Equal),
            (Atom::Time, "10:00:00.5", "10:00:00.25", Ordering::Greater),
        ] {
            assert_eq!(atom.compare(a, b), Some(order), "{a} and {b}");
        }
        assert_eq!(days(1970, 1, 1), 0);
        assert_eq!(days(2000, 3, 1), 11_017);
    }

    #[test]
    fn rules() {
        let of = |name: &str, rule: Rule| {
            let mut simple = built_in(name).unwrap();
            simple.rules.push(rule);
            simple
        };
        let values = of("decimal", Rule::Values(vec!["1.0".into(), "2".into()]));
        assert!(values.check("1").is_ok() && values.check("3").is_err());
        let above = of("int", Rule::Bound("5".into(), Ordering::is_ge, "at least"));
        assert!(above.check("5").is_ok() && above.check("4").is_err());
        let short = of("string", Rule::MaxLength(2));
        assert!(short.check("äö").is_ok() && short.check("abc").is_err());
        let price = of("decimal", Rule::Fraction(2));
        assert!(price.check("1.500").is_ok() && price.check("1.505").is_err());
    }

    #[test]
    fn patterns() {
        for (xsd, right, wrong) in [
            (r"\d{3}-[A-Z]+", "123-AB", "x123-AB"),
            ("[a-z-[aeiou]]+", "xyz", "xaz"),
            (r"\i\c*", "a-1", "1a"),
            (r"[\w.\-]+", "a.b-c", "a b"),
            ("a^b$", "a^b$", "ab"),
            ("[^,]*", "a b", "a,b"),
            ("a|b", "b", "ab"),
            ("[-a]", "-", "b"),
            ("[+-]?1", "-1", ",1"),
        ] {
            let regex = pattern(xsd).unwrap_or_else(|| panic!("{xsd} is a pattern"));
            assert!(regex.is_match(right), "{xsd}: {right}");
            assert!(!regex.is_match(wrong), "{xsd}: {wrong}");
        }
        assert!(pattern("(").is_none());
    }
}
