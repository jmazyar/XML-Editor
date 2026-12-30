//! Turns UTF-16 files into UTF-8, which the rest of the app can read.

use crate::save::{Saving, Stamp};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Order {
    Little,
    Big,
}

/// The byte order, if this is the start of a UTF-16 file. Not for UTF-32.
pub(crate) fn utf16_order(head: &[u8]) -> Option<Order> {
    match head {
        [0xFF, 0xFE, 0, 0, ..] => None,
        [0xFF, 0xFE, ..] | [b'<', 0, _, 0, ..] if head.get(2..4) != Some(&[0u8, 0][..]) => {
            Some(Order::Little)
        }
        [0xFE, 0xFF, ..] | [0, b'<', 0, _, ..] => Some(Order::Big),
        _ => None,
    }
}

/// Starts to write `target` as UTF-8, and names that encoding in its first
/// line.
pub fn to_utf8(source: &Path, target: &Path) -> io::Result<Saving> {
    let stamp = Stamp::of(source)?;
    let from = source.to_owned();
    Saving::start_with(source, stamp, target, move |out, progress| {
        convert(&mut File::open(from)?, out, progress)
    })
}

fn convert(
    from: &mut dyn Read,
    out: &mut dyn Write,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<u64> {
    let mut piece = Vec::new();
    let (mut read, mut written) = (0, 0);
    let mut order = None;
    // The first half of a letter that is in two pieces.
    let mut half: Option<u16> = None;
    loop {
        piece.clear();
        // Always an even number, except at the end of a broken file.
        let len = (&mut *from).take(1024 * 1024).read_to_end(&mut piece)?;
        if len == 0 {
            break;
        }
        let first = read == 0;
        if first {
            let found = utf16_order(&piece);
            order = Some(found.ok_or_else(|| io::Error::other("This is not a UTF-16 file."))?);
        }
        read += len as u64;
        if len % 2 == 1 {
            return Err(io::Error::other("The file ends in the middle of a letter."));
        }
        let mut units: Vec<u16> = half.take().into_iter().collect();
        units.extend(piece.chunks_exact(2).map(|two| {
            let two = [two[0], two[1]];
            match order {
                Some(Order::Big) => u16::from_be_bytes(two),
                _ => u16::from_le_bytes(two),
            }
        }));
        if units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
            half = units.pop();
        }
        let wrong = |_| io::Error::other("The file has letters that are not valid UTF-16.");
        let mut text = String::from_utf16(&units).map_err(wrong)?;
        if first {
            text = with_encoding(text.trim_start_matches('\u{feff}'));
        }
        out.write_all(text.as_bytes())?;
        written += text.len() as u64;
        if !progress(read) {
            return Err(io::Error::other("Stopped."));
        }
    }
    if half.is_some() {
        return Err(io::Error::other("The file ends in the middle of a letter."));
    }
    Ok(written)
}

/// Changes the encoding that the XML declaration names.
fn with_encoding(text: &str) -> String {
    let changed = || {
        let end = text.starts_with("<?xml").then(|| text.find("?>"))??;
        let name = text[..end].find("encoding")?;
        let start = name + text[name..end].find(['"', '\''])? + 1;
        let quote = text[start - 1..].chars().next()?;
        let len = text[start..end].find(quote)?;
        Some(format!("{}UTF-8{}", &text[..start], &text[start + len..]))
    };
    changed().unwrap_or_else(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_orders() {
        // Long enough that a letter of two halves is split between two pieces.
        let xml = format!(
            "<?xml version='1.0' encoding='UTF-16'?><a>{}</a>",
            "x😀".repeat(400_000)
        );
        let little: Vec<u8> = xml.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut big = vec![0xFE, 0xFF];
        big.extend(xml.encode_utf16().flat_map(u16::to_be_bytes));
        for bytes in [little, big] {
            let mut out = Vec::new();
            let written = convert(&mut &bytes[..], &mut out, &mut |_| true).unwrap();
            assert_eq!(written, out.len() as u64);
            assert!(out == xml.replace("UTF-16", "UTF-8").as_bytes());
        }
    }

    #[test]
    fn refuses_other_files() {
        assert_eq!(utf16_order(b"<a/>"), None);
        assert_eq!(utf16_order(b"\xFF\xFE\0\0"), None);
        let broken = b"\xFF\xFE<\0\0\xD8a\0";
        assert!(convert(&mut &broken[..], &mut Vec::new(), &mut |_| true).is_err());
    }
}
