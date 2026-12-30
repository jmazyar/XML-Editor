//! Makes a large XML file, and measures how the engine copes with it.
//!
//! `cargo run --release --example bigfile -- make big.xml 15`
//! `cargo run --release --example bigfile -- measure big.xml`
//! `cargo run --release --example bigfile -- edit big.xml other.xml`
//! `cargo run --release --example bigfile -- compare big.xml other.xml`
//! `cargo run --release --example bigfile -- save big.xml other.xml`
//! `cargo run --release --example bigfile -- tools big.xml other.xml`

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use xml_core::check::check;
use xml_core::compare::{Comparison, Options};
use xml_core::edits::Edits;
use xml_core::find::{Matcher, find};
use xml_core::path::{Path as Wish, Search};
use xml_core::rows::{Table, Value, start_of};
use xml_core::save::{Saving, Stamp};
use xml_core::tools::{Source, Tool};
use xml_core::validate::validate;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["make", path, gigabytes] => make(path, gigabytes.parse()?),
        ["measure", path] => measure(Path::new(path)),
        ["edit", from, to] => edit(from, to),
        ["save", from, to] => save(Path::new(from), Path::new(to)),
        ["tools", from, to] => tools(Path::new(from), Path::new(to)),
        ["compare", left, right] => compare(Path::new(left), Path::new(right)),
        _ => Err("use: bigfile make | measure | edit | compare | save | tools, see the source".into()),
    }
}

fn make(path: &str, gigabytes: f64) -> Result {
    let size = (gigabytes * 1e9) as u64;
    let mut out = BufWriter::with_capacity(1 << 20, File::create(path)?);
    let head = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<export>\n<records>\n";
    out.write_all(head.as_bytes())?;
    let (mut written, mut id) = (head.len() as u64, 0u64);
    let mut record = Vec::new();
    while written < size {
        record.clear();
        writeln!(
            record,
            "<record id=\"{id}\"><name>Customer {id}</name><email>c{id}@example.com</email>\
             <city>Stuttgart</city><amount currency=\"EUR\">{}.{:02}</amount>\
             <note>Delivery &amp; setup were agreed for this order, see the attached terms. \
             The customer asked for a call before the goods are sent.</note>\
             <items><item sku=\"A-{id}\" count=\"2\"/><item sku=\"B-{id}\" count=\"1\"/></items>\
             </record>",
            id % 9000,
            id % 100
        )?;
        out.write_all(&record)?;
        written += record.len() as u64;
        id += 1;
    }
    out.write_all(b"</records>\n</export>\n")?;
    out.flush()?;
    println!("Made {path}: {:.1} GB, {id} rows", written as f64 / 1e9);
    Ok(())
}

fn measure(path: &Path) -> Result {
    let size = std::fs::metadata(path)?.len();
    let began = Instant::now();
    let start = start_of(path)?;
    let place = start.path.last().ok_or("no table")?;
    let mut table = Table::open(path, place.offset, start.encoding)?;
    while table.index.rows() == 0 && !table.index.done() {
        std::thread::sleep(Duration::from_micros(200));
    }
    table.row(0).ok_or("no first row")?;
    let first = began.elapsed();
    while !table.index.done() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let all = began.elapsed();
    if let Some(error) = table.index.error() {
        return Err(error.into());
    }
    let rows = table.index.rows();

    // Jump around, as someone dragging the scroll bar does, and check each row.
    const JUMPS: u64 = 2000;
    let (mut slowest, mut total) = (Duration::ZERO, Duration::ZERO);
    let mut at = 1u64;
    for _ in 0..JUMPS {
        at = at.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        let row = (at >> 16) % rows;
        let jump = Instant::now();
        let (found, place) = table.row(row).ok_or("a row is missing")?;
        let took = jump.elapsed();
        slowest = slowest.max(took);
        total += took;
        let cell = &found[place].cells[0];
        if cell.column != "@id" || cell.value != Value::Text(row.to_string()) {
            return Err(format!("row {row} is wrong: {cell:?}").into());
        }
    }

    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    println!("| Measure | Result |\n| --- | --- |");
    println!("| File | {:.1} GB, {rows} rows |", size as f64 / 1e9);
    println!("| First rows readable | {:.0} ms |", ms(first));
    println!(
        "| Whole file indexed | {:.1} s ({:.0} MB/s) |",
        all.as_secs_f64(),
        size as f64 / 1e6 / all.as_secs_f64()
    );
    println!("| Size of the index | {:.1} MB |", table.index.size() as f64 / 1e6);
    println!(
        "| Jump to a random row | {:.2} ms on average, {:.1} ms at most |",
        ms(total / JUMPS as u32),
        ms(slowest)
    );
    memory()
}

/// Every so many lines, `edit` changes, removes or adds one.
const EDIT_EVERY: u64 = 1_000_003;

fn edit(from: &str, to: &str) -> Result {
    let mut input = BufReader::with_capacity(1 << 20, File::open(from)?);
    let mut out = BufWriter::with_capacity(1 << 20, File::create(to)?);
    let (mut line, mut number, mut edits) = (Vec::new(), 0u64, 0u64);
    while input.read_until(b'\n', &mut line)? > 0 {
        number += 1;
        if number.is_multiple_of(EDIT_EVERY) {
            match edits % 3 {
                0 => out.write_all(b"<record id=\"changed\"/>\n")?,
                1 => {}
                _ => {
                    out.write_all(&line)?;
                    out.write_all(b"<record id=\"added\"/>\n")?;
                }
            }
            edits += 1;
        } else {
            out.write_all(&line)?;
        }
        line.clear();
    }
    out.flush()?;
    println!("Made {to} with {edits} edits");
    Ok(())
}

fn compare(left: &Path, right: &Path) -> Result {
    let comparison = Comparison::start(left, right, Options::default())?;
    let took = loop {
        match comparison.took() {
            Some(took) => break took,
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    if let Some(error) = comparison.error() {
        return Err(error.into());
    }
    let size = comparison.size as f64;
    println!("| Measure | Result |\n| --- | --- |");
    println!("| Files compared | {:.1} GB and {:.1} GB |",
        std::fs::metadata(left)?.len() as f64 / 1e9,
        std::fs::metadata(right)?.len() as f64 / 1e9);
    println!("| Differences found | {} |", comparison.count());
    println!(
        "| Time | {:.1} s ({:.0} MB/s over both files) |",
        took.as_secs_f64(),
        size / 1e6 / took.as_secs_f64()
    );
    // As `edit` counts them. Read last, so that the system has not cached the
    // file for the comparison.
    let lines = {
        let mut count = 0u64;
        let mut input = BufReader::with_capacity(1 << 20, File::open(left)?);
        loop {
            let data = input.fill_buf()?;
            if data.is_empty() {
                break count;
            }
            count += memchr::memchr_iter(b'\n', data).count() as u64;
            let len = data.len();
            input.consume(len);
        }
    };
    if comparison.count() != lines / EDIT_EVERY {
        return Err(format!("{} edits were made", lines / EDIT_EVERY).into());
    }
    memory()
}

/// Changes 1000 rows all over the file, deletes one, and saves the result.
fn save(from: &Path, to: &Path) -> Result {
    const CHANGES: u64 = 1000;
    let open = |path: &Path| -> Result<Table> {
        let start = start_of(path)?;
        let place = start.path.last().ok_or("no table")?;
        let table = Table::open(path, place.offset, start.encoding)?;
        while !table.index.done() {
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(table)
    };
    let stamp = Stamp::of(from)?;
    let mut table = open(from)?;
    let rows = table.index.rows();
    let mut edits = Edits::default();
    let step = rows / CHANGES;
    for n in 0..CHANGES {
        let (found, at) = table.row(n * step).ok_or("a row is missing")?;
        let row = &found[at];
        let cell = row.cells.iter().find(|c| c.column == "name");
        edits.set_value(table.encoding(), row, cell, "name", &format!("New & {n}"))?;
    }
    let (found, at) = table.row(1).ok_or("a row is missing")?;
    edits.toggle_deleted(&found[at])?;

    let began = Instant::now();
    let saving = Saving::start(from, stamp, edits, to)?;
    while !saving.written() {
        std::thread::sleep(Duration::from_millis(5));
    }
    saving.finish(false)?;
    let took = began.elapsed();

    let mut table = open(to)?;
    if table.index.rows() != rows - 1 {
        return Err("the saved file has the wrong number of rows".into());
    }
    for n in 1..CHANGES {
        // One less, for the deleted row.
        let (found, at) = table.row(n * step - 1).ok_or("a row is missing")?;
        let value = Value::Text(format!("New & {n}"));
        if !found[at].cells.iter().any(|c| c.value == value) {
            return Err(format!("change {n} is not in the saved file").into());
        }
    }
    println!("| Measure | Result |\n| --- | --- |");
    println!(
        "| Saved with {CHANGES} changes | {:.1} s ({:.0} MB/s) |",
        took.as_secs_f64(),
        stamp.len as f64 / 1e6 / took.as_secs_f64()
    );
    memory()
}

/// What `make` writes.
const SCHEMA: &str = r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
<xs:element name="export"><xs:complexType><xs:sequence>
<xs:element name="records"><xs:complexType><xs:sequence>
<xs:element name="record" minOccurs="0" maxOccurs="unbounded"><xs:complexType><xs:sequence>
<xs:element name="name" type="xs:string"/><xs:element name="email" type="xs:string"/>
<xs:element name="city" type="xs:string"/>
<xs:element name="amount"><xs:complexType><xs:simpleContent><xs:extension base="xs:decimal">
<xs:attribute name="currency" type="xs:string"/>
</xs:extension></xs:simpleContent></xs:complexType></xs:element>
<xs:element name="note" type="xs:string"/>
<xs:element name="items"><xs:complexType><xs:sequence>
<xs:element name="item" maxOccurs="unbounded"><xs:complexType>
<xs:attribute name="sku" type="xs:string"/><xs:attribute name="count" type="xs:int"/>
</xs:complexType></xs:element>
</xs:sequence></xs:complexType></xs:element>
</xs:sequence><xs:attribute name="id" type="xs:unsignedLong" use="required"/></xs:complexType></xs:element>
</xs:sequence></xs:complexType></xs:element>
</xs:sequence></xs:complexType></xs:element>
</xs:schema>"#;

/// Checks the file, looks for a text that it lacks, and writes it with a text
/// replaced and in the opposite order. Needs room for two more such files.
fn tools(from: &Path, to: &Path) -> Result {
    let start = start_of(from)?;
    let place = start.path.last().ok_or("no table")?;
    let stamp = Stamp::of(from)?;
    println!("| Measure | Result |\n| --- | --- |");
    let report = |what: &str, began: Instant| {
        let took = began.elapsed().as_secs_f64();
        let speed = stamp.len as f64 / 1e6 / took;
        println!("| {what} | {took:.1} s ({speed:.0} MB/s) |");
    };

    let began = Instant::now();
    if let Some(problem) = check(from, start.encoding, &mut |_| true)? {
        return Err(format!("a mistake was found: {problem:?}").into());
    }
    report("Checked", began);

    let began = Instant::now();
    let matcher = Matcher::new("not in this file", false, false);
    let hit = find(from, start.encoding, place.offset, (None, false), &matcher, &mut |_| true)?;
    if hit.is_some() {
        return Err(format!("found what is not there: {hit:?}").into());
    }
    report("Searched", began);

    for (what, path) in [
        ("Searched by path and attribute", "//record[@id='none']"),
        ("Searched by path and value", "//record[city='Nowhere']/amount"),
    ] {
        let began = Instant::now();
        let mut search = Search::new(Wish::parse(path)?, start.encoding);
        if let Some(found) = search.next(from, &mut |_| true)? {
            return Err(format!("found what is not there: {found:?}").into());
        }
        report(what, began);
    }

    let schema = to.with_extension("bigfile.xsd");
    std::fs::write(&schema, SCHEMA)?;
    let began = Instant::now();
    let checked = validate(from, start.encoding, &schema, &mut |_| true)?;
    if let Some(problem) = checked.problems.first() {
        return Err(format!("it does not fit the schema: {problem:?}").into());
    }
    report("Checked against a schema", began);
    std::fs::remove_file(schema)?;

    let run = |tool: Tool| -> Result<u64> {
        let source = Source {
            path: from.to_owned(),
            stamp,
            edits: Edits::default(),
            table: place.offset,
            encoding: start.encoding,
        };
        let (saving, count) = source.start(tool, to)?;
        saving.finish(false)?;
        Ok(count.load(Ordering::Relaxed))
    };
    let first = |column: &str| -> Result<Value> {
        let mut table = Table::open(to, place.offset, start.encoding)?;
        while table.index.rows() == 0 && !table.index.done() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let (rows, at) = table.row(0).ok_or("no first row")?;
        let cell = rows[at].cells.iter().find(|c| c.column == column);
        Ok(cell.ok_or("the column is missing")?.value.clone())
    };

    let began = Instant::now();
    let rows = run(Tool::Replace {
        find: Matcher::new("customer ", false, false),
        with: "Client ".into(),
        column: Some("name".into()),
    })?;
    if first("name")? != Value::Text("Client 0".into()) {
        return Err("the text was not replaced".into());
    }
    report("Replaced a text in every row", began);
    std::fs::remove_file(to)?;

    let began = Instant::now();
    let sorted = run(Tool::Sort {
        column: "@id".into(),
        descending: true,
    })?;
    if sorted != rows || first("@id")? != Value::Text((rows - 1).to_string()) {
        return Err("the rows were not sorted".into());
    }
    if std::fs::metadata(to)?.len() != stamp.len {
        return Err("the sorted file has another size".into());
    }
    report("Sorted all rows", began);
    std::fs::remove_file(to)?;
    memory()
}

fn memory() -> Result {
    // Linux only: the most memory this process ever used.
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(line) = status.lines().find(|l| l.starts_with("VmHWM:"))
    {
        let kb: u64 = line.split_whitespace().nth(1).unwrap_or("0").parse()?;
        println!("| Most memory used | {} MB |", kb / 1024);
        if kb > 200 * 1024 {
            return Err("more than 200 MB of memory was used".into());
        }
    }
    Ok(())
}
