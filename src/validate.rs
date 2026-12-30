//! Checks a file against an XSD schema, while it is read once from start to end.

use crate::ahead::Ahead;
use crate::check::{Problem, Visitor, check_with};
use crate::fast::FastMap;
use crate::rows::{
    Encoding, attributes_in, decode, decoded, name_in, places_in, text_in,
};
use crate::scan::Kind;
use crate::schema::{
    ANYTHING, AttributeUse, Content, ElementId, Inside, Match, NameId, Schema, Scope, TypeId, load,
    resolve, scope_in,
};
use crate::simple::{built_in, quoted};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::rc::Rc;

/// Looking stops after so many problems.
const MOST: usize = 100;
/// How many states of contents are kept, which may be more for `maxOccurs="9999"`.
const KEPT: usize = 50_000;
const INSTANCE: &str = "http://www.w3.org/2001/XMLSchema-instance";

/// What was found.
#[derive(Debug, Default)]
pub struct Report {
    pub problems: Vec<Problem>,
    /// There may be more problems after these.
    pub stopped: bool,
    /// What the schema has that was not checked.
    pub notes: Vec<String>,
}

/// Checks the file at `path` against the schema at `schema`.
pub fn validate(
    path: &Path,
    encoding: Encoding,
    schema: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Report> {
    let schema = load(schema)?;
    let mut file = Ahead::new(File::open(path)?, u64::MAX)?;
    validate_from(&mut file, encoding, schema, progress)
}

fn validate_from(
    file: &mut dyn Read,
    encoding: Encoding,
    schema: Schema,
    progress: &mut dyn FnMut(u64) -> bool,
) -> io::Result<Report> {
    let mut validator = Validator::new(encoding, schema);
    let mistake = check_with(file, encoding, &mut validator, progress)?;
    let mut problems = validator.kept;
    problems.extend(mistake);
    Ok(Report {
        stopped: problems.len() >= MOST,
        problems,
        notes: validator.schema.notes,
    })
}

/// What the rest of an element may be, with a number to find it by.
struct Stage {
    id: u64,
    content: Content,
    may_end: bool,
}

/// What a child is, once its name is known.
#[derive(Clone, Copy)]
enum Child {
    Element(ElementId),
    /// Not described, but what is inside of it may be.
    Anything,
    Skip,
}

struct Frame {
    name: NameId,
    offset: u64,
    kind: TypeId,
    element: Option<ElementId>,
    scope: usize,
    /// None if the children are not checked, or not any more.
    stage: Option<Rc<Stage>>,
    /// Where its text starts in `texts`, if it has to be of a type.
    start: usize,
    /// It has a reference whose text is not known here.
    unknown: bool,
    /// It has text or children that it must not have, which was said already.
    said: bool,
    nil: bool,
}

/// What the name of an attribute stands for.
#[derive(Clone, Copy)]
enum Named {
    Own(NameId),
    /// It is for the check itself, such as `xsi:type`.
    Instance,
    /// It describes a prefix.
    Prefix,
}

/// The prefixes at some place, with the names that were seen there.
struct Known {
    scope: Scope,
    elements: FastMap<Vec<u8>, NameId>,
    attributes: FastMap<Vec<u8>, Named>,
}

impl Known {
    fn new(scope: Scope) -> Self {
        Self {
            scope,
            elements: FastMap::default(),
            attributes: FastMap::default(),
        }
    }
}

struct Validator {
    encoding: Encoding,
    schema: Schema,
    scopes: Vec<Known>,
    scope_ids: HashMap<Scope, usize>,
    frames: Vec<Frame>,
    /// The texts of the elements that are open, one after another.
    texts: String,
    /// The attributes of the element that is looked at. Kept for its memory.
    seen: Vec<NameId>,
    /// How deep it is in an element that is not checked.
    skip: u64,
    stages: HashMap<Content, Rc<Stage>>,
    /// What follows after a stage and a name.
    steps: FastMap<(u64, NameId), Option<(Rc<Stage>, Child)>>,
    /// The first stage of a type.
    starts: FastMap<TypeId, Rc<Stage>>,
    next_stage: u64,
    found: Vec<Problem>,
    kept: Vec<Problem>,
}

impl Validator {
    fn new(encoding: Encoding, schema: Schema) -> Self {
        Self {
            encoding,
            schema,
            scopes: vec![Known::new(Vec::new())],
            scope_ids: HashMap::from([(Vec::new(), 0)]),
            frames: Vec::new(),
            texts: String::new(),
            seen: Vec::new(),
            skip: 0,
            stages: HashMap::new(),
            steps: FastMap::default(),
            starts: FastMap::default(),
            next_stage: 0,
            found: Vec::new(),
            kept: Vec::new(),
        }
    }

    fn problem(&mut self, offset: u64, text: String) {
        if self.found.len() + self.kept.len() < MOST {
            self.found.push(Problem {
                offset,
                line: 0,
                text,
            });
        }
    }

    fn stage(&mut self, content: Content) -> Rc<Stage> {
        if let Some(stage) = self.stages.get(&content) {
            return Rc::clone(stage);
        }
        if self.stages.len() >= KEPT {
            // Numbers are not used again, so what is open goes on.
            self.stages.clear();
            self.steps.clear();
            self.starts.clear();
        }
        self.next_stage += 1;
        let stage = Rc::new(Stage {
            id: self.next_stage,
            may_end: content.may_end(),
            content: content.clone(),
        });
        self.stages.insert(content, Rc::clone(&stage));
        stage
    }

    fn start_of(&mut self, kind: TypeId) -> Option<Rc<Stage>> {
        if let Some(stage) = self.starts.get(&kind) {
            return Some(Rc::clone(stage));
        }
        let Inside::Elements { content, .. } = &self.schema.types[kind].inside else {
            return None;
        };
        let content = content.clone();
        let stage = self.stage(content);
        self.starts.insert(kind, Rc::clone(&stage));
        Some(stage)
    }

    fn step(&mut self, stage: &Stage, name: NameId) -> Option<(Rc<Stage>, Child)> {
        if let Some(known) = self.steps.get(&(stage.id, name)) {
            return known.clone();
        }
        let after = stage.content.after(name, &self.schema);
        let after = after.map(|(content, found)| {
            let child = match found {
                Match::Element(id) => Child::Element(id),
                Match::Any { skip: true } => Child::Skip,
                Match::Any { skip: false } => self.any(name),
            };
            (self.stage(content), child)
        });
        self.steps.insert((stage.id, name), after.clone());
        after
    }

    /// What a child is that nothing else is said about.
    fn any(&self, name: NameId) -> Child {
        match self.schema.global.get(&name) {
            Some(&id) => Child::Element(id),
            None => Child::Anything,
        }
    }

    /// Says that a child is not allowed there.
    fn unexpected(&mut self, name: NameId, stage: &Stage, parent: NameId, at: u64) {
        let mut names = Vec::new();
        stage.content.expected(&self.schema, &mut names);
        let name = self.schema.names.name(name);
        let parent = self.schema.names.name(parent);
        let mut text = format!("<{name}> is not allowed here.");
        let end = if stage.may_end {
            format!("the end of <{parent}>")
        } else {
            String::new()
        };
        names.truncate(6);
        names.extend((!end.is_empty()).then_some(end));
        if let Some((last, others)) = names.split_last() {
            text += " There can be ";
            if !others.is_empty() {
                text += &others.join(", ");
                text += " or ";
            }
            text += last;
            text += ".";
        }
        if names.iter().any(|n| *n == format!("<{name}>")) {
            text += " Its namespace is another one.";
        }
        self.problem(at, text);
    }

    /// The number of the prefixes that are valid inside of a tag.
    fn scope_of(&mut self, around: usize, attributes: &[(String, String)]) -> usize {
        let Some(scope) = scope_in(&self.scopes[around].scope, attributes) else {
            return around;
        };
        if let Some(&id) = self.scope_ids.get(&scope) {
            return id;
        }
        self.scopes.push(Known::new(scope.clone()));
        self.scope_ids.insert(scope, self.scopes.len() - 1);
        self.scopes.len() - 1
    }

    fn name_of(&mut self, scope: usize, raw: &[u8]) -> NameId {
        let known = &mut self.scopes[scope];
        if let Some(&id) = known.elements.get(raw) {
            return id;
        }
        let name = decode(self.encoding, raw);
        let (space, own) = resolve(&known.scope, &name, true);
        let id = self.schema.names.id(space, own);
        known.elements.insert(raw.to_vec(), id);
        id
    }

    fn named(&mut self, scope: usize, raw: &[u8]) -> Named {
        let known = &mut self.scopes[scope];
        if let Some(&named) = known.attributes.get(raw) {
            return named;
        }
        let name = decode(self.encoding, raw);
        let named = if name == "xmlns" || name.starts_with("xmlns:") {
            Named::Prefix
        } else {
            let (space, own) = resolve(&known.scope, &name, false);
            if space == INSTANCE {
                Named::Instance
            } else {
                Named::Own(self.schema.names.id(space, own))
            }
        };
        known.attributes.insert(raw.to_vec(), named);
        named
    }

    fn open(&mut self, tag: &[u8], at: u64, empty: bool) {
        let around = self.frames.last().map_or(0, |f| f.scope);
        let scope = if places_in(tag).any(|(name, _)| tag[name].starts_with(b"xmlns")) {
            let attributes = attributes_in(self.encoding, tag).into_iter();
            let attributes: Vec<_> = attributes.map(|a| (a.name, a.value)).collect();
            self.scope_of(around, &attributes)
        } else {
            around
        };
        let name = self.name_of(scope, name_in(tag));
        let child = self.child(name, at);
        let (kind, element) = match child {
            Child::Skip => {
                self.skip = u64::from(!empty);
                return;
            }
            Child::Anything => (ANYTHING, None),
            Child::Element(id) => (self.schema.elements[id].kind, Some(id)),
        };
        let (kind, nil) = self.instance(kind, element, scope, tag, at);
        self.attributes(kind, scope, tag, (name, at));
        let stage = self.start_of(kind);
        self.frames.push(Frame {
            name,
            offset: at,
            kind,
            element,
            scope,
            stage,
            start: self.texts.len(),
            unknown: false,
            said: false,
            nil,
        });
        if empty {
            self.close(at);
        }
    }

    /// Finds out what a new element is, by what is around it.
    fn child(&mut self, name: NameId, at: u64) -> Child {
        let Some(parent) = self.frames.last_mut() else {
            let child = self.any(name);
            if !matches!(child, Child::Element(_)) {
                let shown = self.schema.names.name(name);
                let text = format!("The schema does not describe <{shown}> as a root element.");
                self.problem(at, text);
            }
            return child;
        };
        let parent_name = parent.name;
        if let Some(stage) = parent.stage.clone().filter(|_| !parent.nil) {
            return match self.step(&stage, name) {
                Some((next, child)) => {
                    if let Some(parent) = self.frames.last_mut() {
                        parent.stage = Some(next);
                    }
                    child
                }
                None => {
                    self.unexpected(name, &stage, parent_name, at);
                    // What follows would only lead to more of the same.
                    if let Some(parent) = self.frames.last_mut() {
                        parent.stage = None;
                    }
                    self.any(name)
                }
            };
        }
        let is_text = matches!(self.schema.types[parent.kind].inside, Inside::Text(_));
        if (is_text || parent.nil) && !parent.said {
            parent.said = true;
            let parent = self.schema.names.name(parent_name);
            let shown = self.schema.names.name(name);
            let text = format!("<{shown}> is not allowed here, because <{parent}> has no elements.");
            self.problem(at, text);
        }
        self.any(name)
    }

    /// Looks at `xsi:type` and `xsi:nil`.
    fn instance(
        &mut self,
        mut kind: TypeId,
        element: Option<ElementId>,
        scope: usize,
        tag: &[u8],
        at: u64,
    ) -> (TypeId, bool) {
        let mut nil = false;
        for (name, value) in places_in(tag) {
            let name = &tag[name];
            // Most have no prefix at all.
            if !name.contains(&b':') || !matches!(self.named(scope, name), Named::Instance) {
                continue;
            }
            let name = decode(self.encoding, name);
            let own = name.split_once(':').map_or("", |(_, own)| own);
            let value = text_in(self.encoding, &tag[value]);
            if own == "nil" {
                nil = matches!(value.trim(), "true" | "1");
            } else if own == "type" {
                let (space, own) = resolve(&self.scopes[scope].scope, value.trim(), true);
                let id = self.schema.names.id(space, own);
                match self.schema.global_types.get(&id) {
                    Some(&id) => kind = id,
                    // Those of XSD itself are only looked at if they are used
                    // in the schema.
                    None if own == "anyType" || built_in(own).is_some() => kind = ANYTHING,
                    None => {
                        let text = format!("The schema does not have the type {}.", quoted(&value));
                        self.problem(at, text);
                        kind = ANYTHING;
                    }
                }
            }
        }
        if let Some(id) = element {
            let element = &self.schema.elements[id];
            let name = self.schema.names.name(element.name);
            let text = if element.is_abstract {
                Some(format!("<{name}> only stands for others, and can't be used itself."))
            } else if self.schema.types[kind].is_abstract {
                Some(format!("<{name}> needs an xsi:type, because its own is abstract."))
            } else if nil && !element.nillable {
                Some(format!("<{name}> can't be xsi:nil."))
            } else {
                None
            };
            if let Some(text) = text {
                self.problem(at, text);
            }
        }
        (kind, nil)
    }

    fn attributes(
        &mut self,
        kind: TypeId,
        scope: usize,
        tag: &[u8],
        (element, at): (NameId, u64),
    ) {
        if kind == ANYTHING {
            return;
        }
        let mut wrong = Vec::new();
        let mut seen = std::mem::take(&mut self.seen);
        seen.clear();
        for (name, value) in places_in(tag) {
            let name = &tag[name];
            let Named::Own(id) = self.named(scope, name) else {
                continue;
            };
            seen.push(id);
            let of = &self.schema.types[kind];
            match of.attributes.iter().find(|a| a.name == id) {
                Some(described) => {
                    if let Err(why) = right(described, &text_in(self.encoding, &tag[value])) {
                        let name = decode(self.encoding, name);
                        wrong.push(format!("The attribute {name}: {why}"));
                    }
                }
                None => {
                    let space = self.schema.names.space(id);
                    if !of.any_attribute.as_ref().is_some_and(|any| any.allows(space)) {
                        let element = self.schema.names.name(element);
                        let name = decode(self.encoding, name);
                        wrong.push(format!("<{element}> can't have the attribute {name}."));
                    }
                }
            }
        }
        for described in &self.schema.types[kind].attributes {
            if described.required && !seen.contains(&described.name) {
                let element = self.schema.names.name(element);
                let name = self.schema.names.name(described.name);
                wrong.push(format!("<{element}> needs the attribute {name}."));
            }
        }
        self.seen = seen;
        for text in wrong {
            self.problem(at, text);
        }
    }

    fn text(&mut self, bytes: &[u8], is_data: bool, at: u64) {
        let Some(frame) = self.frames.last_mut() else {
            return;
        };
        match &self.schema.types[frame.kind].inside {
            Inside::Anything => {}
            Inside::Text(_) => {
                // Most texts have neither, and are looked through only once.
                if memchr::memchr2(b'&', b'\r', bytes).is_none() {
                    self.texts.push_str(&decoded(self.encoding, bytes));
                    return;
                }
                let bytes = line_breaks(bytes);
                let bytes = bytes.as_ref();
                if is_data {
                    self.texts.push_str(&decoded(self.encoding, bytes));
                } else {
                    frame.unknown |= has_unknown(bytes);
                    self.texts.push_str(&text_in(self.encoding, bytes));
                }
            }
            Inside::Elements { mixed, .. } => {
                if !mixed && !frame.said && !bytes.trim_ascii().is_empty() {
                    frame.said = true;
                    let name = self.schema.names.name(frame.name);
                    let shown = decode(self.encoding, bytes.trim_ascii());
                    let text = format!("<{name}> can't have text of its own: {}.", quoted(&shown));
                    self.problem(at, text);
                }
            }
        }
    }

    /// `at` is where the closing tag is.
    fn close(&mut self, at: u64) {
        if let Some(frame) = self.frames.pop() {
            self.ends(&frame, at);
            self.texts.truncate(frame.start);
        }
    }

    fn ends(&mut self, frame: &Frame, at: u64) {
        let named = |all: &Schema| all.names.name(frame.name).to_owned();
        if frame.nil {
            if !self.texts[frame.start..].trim().is_empty() {
                let name = named(&self.schema);
                let text = format!("<{name}> is xsi:nil, so it has to be empty.");
                self.problem(frame.offset, text);
            }
            return;
        }
        if let Some(stage) = &frame.stage
            && !stage.may_end
        {
            let mut names = Vec::new();
            stage.content.expected(&self.schema, &mut names);
            names.truncate(6);
            let name = named(&self.schema);
            let text = format!("<{name}> ends too early. There has to be {}.", names.join(" or "));
            self.problem(at, text);
        }
        let Inside::Text(simple) = &self.schema.types[frame.kind].inside else {
            return;
        };
        if frame.unknown || frame.said {
            return;
        }
        let element = frame.element.map(|id| &self.schema.elements[id]);
        let fixed = element.and_then(|e| e.fixed.as_deref());
        let text = &self.texts[frame.start..];
        if text.is_empty() && (fixed.is_some() || element.is_some_and(|e| e.default)) {
            return;
        }
        let wrong = simple.check(text).err().or_else(|| {
            let fixed = fixed.filter(|fixed| !simple.equals(fixed, text))?;
            Some(format!("It has to be {}.", quoted(fixed)))
        });
        if let Some(why) = wrong {
            let text = format!("<{}>: {why}", named(&self.schema));
            self.problem(frame.offset, text);
        }
    }
}

fn right(described: &AttributeUse, value: &str) -> Result<(), String> {
    let same = |fixed: &str| match &described.simple {
        Some(simple) => simple.equals(fixed, value),
        None => fixed == value,
    };
    if let Some(simple) = &described.simple {
        simple.check(value)?;
    }
    match &described.fixed {
        Some(fixed) if !same(fixed) => Err(format!("It has to be {}.", quoted(fixed))),
        _ => Ok(()),
    }
}

/// Whether a text has a reference that only the file itself explains.
fn has_unknown(text: &[u8]) -> bool {
    memchr::memchr_iter(b'&', text).any(|at| {
        let rest = &text[at + 1..];
        let known = ["amp;", "lt;", "gt;", "quot;", "apos;", "#"];
        !known.iter().any(|name| rest.starts_with(name.as_bytes()))
    })
}

impl Visitor for Validator {
    fn token(&mut self, kind: Kind, text: &[u8], tag: &[u8], at: u64) {
        if self.skip > 0 {
            match kind {
                Kind::Open => self.skip += 1,
                Kind::Close => self.skip -= 1,
                _ => {}
            }
            return;
        }
        if !text.is_empty() {
            self.text(text, false, at - text.len() as u64);
        }
        match kind {
            Kind::Open => self.open(tag, at, false),
            Kind::Empty => self.open(tag, at, true),
            Kind::Close => self.close(at),
            Kind::CData => {
                let inside = &tag["<![CDATA[".len()..tag.len() - "]]>".len()];
                self.text(inside, true, at);
            }
            Kind::Other => {}
        }
    }

    fn found(&mut self) -> &mut [Problem] {
        &mut self.found
    }

    fn keep(&mut self) {
        self.kept.append(&mut self.found);
    }

    fn is_over(&self) -> bool {
        self.kept.len() >= MOST
    }
}

/// A line break is one letter, however the file writes it.
fn line_breaks(bytes: &[u8]) -> Cow<'_, [u8]> {
    if memchr::memchr(b'\r', bytes).is_none() {
        return Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    for (n, &byte) in bytes.iter().enumerate() {
        if byte != b'\r' {
            out.push(byte);
        } else if bytes.get(n + 1) != Some(&b'\n') {
            out.push(b'\n');
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r###"<?xml version="1.0"?>
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns="urn:shop" targetNamespace="urn:shop"
    elementFormDefault="qualified">
  <xs:include schemaLocation="NAME-types.xsd"/>
  <xs:element name="shop">
    <xs:complexType>
      <xs:sequence>
        <xs:element name="name" type="xs:string" minOccurs="0"/>
        <xs:element ref="order" maxOccurs="unbounded"/>
        <xs:any namespace="##other" processContents="lax" minOccurs="0"/>
      </xs:sequence>
    </xs:complexType>
  </xs:element>
  <xs:element name="order" type="Order"/>
  <xs:element name="express" type="Order" substitutionGroup="order"/>
  <xs:complexType name="Base">
    <xs:sequence>
      <xs:element name="city" type="City"/>
      <xs:element name="total" minOccurs="0" nillable="true">
        <xs:complexType>
          <xs:simpleContent>
            <xs:extension base="Price">
              <xs:attribute name="currency" type="xs:NCName" use="required"/>
            </xs:extension>
          </xs:simpleContent>
        </xs:complexType>
      </xs:element>
    </xs:sequence>
    <xs:attribute name="id" type="xs:positiveInteger" use="required"/>
  </xs:complexType>
  <xs:complexType name="Order">
    <xs:complexContent>
      <xs:extension base="Base">
        <xs:choice minOccurs="0" maxOccurs="2">
          <xs:element name="phone" type="xs:token"/>
          <xs:element name="mail" type="xs:token"/>
        </xs:choice>
        <xs:attribute name="kind" fixed="a"/>
      </xs:extension>
    </xs:complexContent>
  </xs:complexType>
  <xs:complexType name="Special">
    <xs:complexContent>
      <xs:extension base="Order">
        <xs:sequence><xs:element name="extra"/></xs:sequence>
      </xs:extension>
    </xs:complexContent>
  </xs:complexType>
</xs:schema>"###;

    /// Without a namespace of its own, so it takes over that of the other file.
    const TYPES: &str = r#"<schema xmlns="http://www.w3.org/2001/XMLSchema">
  <simpleType name="City">
    <restriction base="string"><pattern value="\p{Lu}.*"/><maxLength value="10"/></restriction>
  </simpleType>
  <simpleType name="Price">
    <restriction base="decimal"><minInclusive value="0"/><fractionDigits value="2"/></restriction>
  </simpleType>
</schema>"#;

    /// Checks a shop with `inside`. Every call needs another `name`.
    fn report(name: &str, inside: &str) -> Report {
        let folder = std::env::temp_dir();
        let name = format!("xml-editor-schema-{}-{name}", std::process::id());
        let (schema, types) = (
            folder.join(format!("{name}.xsd")),
            folder.join(format!("{name}-types.xsd")),
        );
        std::fs::write(&schema, SCHEMA.replace("NAME", &name)).unwrap();
        std::fs::write(&types, TYPES).unwrap();
        let loaded = load(&schema).unwrap();
        std::fs::remove_file(&schema).unwrap();
        std::fs::remove_file(&types).unwrap();
        let xml = format!(
            "<shop xmlns='urn:shop' xmlns:xsi='{INSTANCE}'\n xsi:schemaLocation='urn:shop s.xsd'>\n{inside}</shop>"
        );
        validate_from(&mut xml.as_bytes(), Encoding::Utf8, loaded, &mut |_| true).unwrap()
    }

    #[test]
    fn accepts_what_is_right() {
        let all = report(
            "right",
            "<name/><order id='1'><city>Linz</city></order>\
             <order id='2' kind='a'><city>Wien</city><total currency='EUR'> 1.50 </total>\
             <mail>a</mail><phone/></order><!-- x -->\
             <express id='3'><city><![CDATA[Graz]]></city><total currency='EUR' xsi:nil='true'/></express>\
             <s:order xmlns:s='urn:shop' id='4' xsi:type='s:Special'><s:city>Ulm</s:city>\
             <s:extra a='b'>x<y/></s:extra></s:order>\
             <other xmlns='urn:other'><a b='c'/></other>",
        );
        assert!(all.problems.is_empty() && all.notes.is_empty(), "{all:?}");
    }

    #[test]
    fn finds_what_is_wrong() {
        const CITY: &str = "<city>Linz</city>";
        for (n, (inside, expect)) in [
            (String::new(), "ends too early. There has to be <name> or <order>"),
            (format!("<order>{CITY}</order>"), "needs the attribute id"),
            (format!("<order id='0'>{CITY}</order>"), "out of range"),
            (format!("<order id='1' x='2'>{CITY}</order>"), "can't have the attribute x"),
            (format!("<order id='1' kind='b'>{CITY}</order>"), "has to be “a”"),
            ("<order id='1'/>".into(), "There has to be <city>"),
            (format!("<order id='1'>{CITY}{CITY}</order>"), "<city> is not allowed here"),
            (format!("<order id='1'>x{CITY}</order>"), "can't have text of its own: “x”"),
            ("<order id='1'><city>linz</city></order>".into(), "does not have the form"),
            ("<order id='1'><city>Klagenfurt-Land</city></order>".into(), "longer than 10"),
            ("<order id='1'><city>Li<b/>nz</city></order>".into(), "has no elements"),
            (
                format!("<order id='1'>{CITY}<total currency='EUR'>1.234</total></order>"),
                "more than 2 digits",
            ),
            (
                format!("<order id='1'>{CITY}<mail/><phone/><mail/></order>"),
                "There can be the end of <order>",
            ),
            (format!("<order id='1'>{CITY}</order><name/>"), "<name> is not allowed here"),
            (format!("<order id='1' xsi:nil='1'>{CITY}</order>"), "can't be xsi:nil"),
            (format!("<order id='1' xsi:type='No'>{CITY}</order>"), "does not have the type"),
            (format!("<order id='1'>{CITY}</order><b"), "starts a tag"),
        ]
        .into_iter()
        .enumerate()
        {
            let found = report(&format!("wrong-{n}"), &inside).problems;
            let first = found.first().unwrap_or_else(|| panic!("{inside} is wrong"));
            assert!(first.text.contains(expect), "{inside}: {}", first.text);
            assert!(first.line >= 3 || n == 0, "{inside}: line {}", first.line);
        }
    }

    #[test]
    fn a_group_can_be_inside_of_itself() {
        const NESTED: &str = r#"<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:group name="g"><xs:sequence><xs:element name="section" minOccurs="0"><xs:complexType>
    <xs:group ref="g"/><xs:attribute name="id"/></xs:complexType></xs:element></xs:sequence></xs:group>
  <xs:element name="book"><xs:complexType><xs:group ref="g"/></xs:complexType></xs:element>
</xs:schema>"#;
        let name = format!("xml-editor-schema-{}-nested.xsd", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::write(&path, NESTED).unwrap();
        let check = |xml: &str| {
            let loaded = load(&path).unwrap();
            let mut xml = xml.as_bytes();
            let report = validate_from(&mut xml, Encoding::Utf8, loaded, &mut |_| true);
            report.unwrap().problems.len()
        };
        assert_eq!(check("<book><section><section id='1'><section/></section></section></book>"), 0);
        assert_eq!(check("<book><section><section><other/></section></section></book>"), 1);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn line_breaks_are_one_letter() {
        assert_eq!(*line_breaks(b"a\r\nb\rc\n"), *b"a\nb\nc\n");
    }

    #[test]
    fn stops_after_many_problems() {
        let many = report("many", &"<order id='1'/>".repeat(1000));
        assert_eq!((many.problems.len(), many.stopped), (MOST, true));
    }
}
