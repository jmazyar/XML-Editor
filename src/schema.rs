//! Reads XSD schemas, and turns them into what [`crate::validate`] needs.
//!
//! What a schema says beyond this is listed in `notes`, and never leads to a
//! complaint about a file.

use crate::rows::{Encoding, attributes_in, decode, encoding_of, name_in};
use crate::scan::{Kind, Scanner};
use crate::simple::{Rule, Simple, Space, Variety, built_in, pattern};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const XSD: &str = "http://www.w3.org/2001/XMLSchema";
const XML: &str = "http://www.w3.org/XML/1998/namespace";

pub(crate) type NameId = usize;
pub(crate) type TypeId = usize;
pub(crate) type ElementId = usize;

/// The type of anything.
pub(crate) const ANYTHING: TypeId = 0;

/// Names with their namespaces, as numbers.
#[derive(Default)]
pub(crate) struct Names {
    ids: HashMap<String, NameId>,
    all: Vec<(String, String)>,
}

impl Names {
    pub fn id(&mut self, space: &str, name: &str) -> NameId {
        let key = format!("{space} {name}");
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        self.all.push((space.to_owned(), name.to_owned()));
        self.ids.insert(key, self.all.len() - 1);
        self.all.len() - 1
    }

    pub fn space(&self, id: NameId) -> &str {
        &self.all[id].0
    }

    pub fn name(&self, id: NameId) -> &str {
        &self.all[id].1
    }
}

/// The namespaces of the prefixes where an element is.
pub(crate) type Scope = Vec<(String, String)>;

/// The namespace and the name that `name` stands for. A name without a prefix
/// is in the default namespace, if that `counts`.
pub(crate) fn resolve<'a>(scope: &'a Scope, name: &'a str, counts: bool) -> (&'a str, &'a str) {
    let (prefix, own) = name.split_once(':').unwrap_or(("", name));
    if prefix == "xml" {
        return (XML, own);
    }
    if prefix.is_empty() && !counts {
        return ("", own);
    }
    let found = scope.iter().rev().find(|(p, _)| p == prefix);
    (found.map_or("", |(_, space)| space.as_str()), own)
}

/// The scope inside of a tag, if it is another one than around it.
pub(crate) fn scope_in(around: &Scope, attributes: &[(String, String)]) -> Option<Scope> {
    let mut scope: Option<Scope> = None;
    for (name, value) in attributes {
        let prefix = match name.strip_prefix("xmlns") {
            Some("") => "",
            Some(rest) => match rest.strip_prefix(':') {
                Some(prefix) => prefix,
                None => continue,
            },
            None => continue,
        };
        let scope = scope.get_or_insert_with(|| around.clone());
        scope.retain(|(p, _)| p != prefix);
        scope.push((prefix.to_owned(), value.clone()));
    }
    scope
}

/// An element of a schema file.
#[derive(Debug)]
struct Node {
    space: String,
    name: String,
    attributes: Vec<(String, String)>,
    scope: Arc<Scope>,
    children: Vec<Arc<Node>>,
}

impl Node {
    fn get(&self, name: &str) -> Option<&str> {
        let found = self.attributes.iter().find(|(n, _)| n == name);
        found.map(|(_, value)| value.as_str())
    }

    fn is(&self, name: &str) -> bool {
        self.space == XSD && self.name == name
    }

    fn is_true(&self, name: &str) -> bool {
        matches!(self.get(name).map(str::trim), Some("true" | "1"))
    }

    fn child(&self, names: &[&str]) -> Option<&Arc<Node>> {
        self.children.iter().find(|c| names.iter().any(|n| c.is(n)))
    }
}

/// Reads the elements of a small XML file. Names without a prefix are in the
/// namespace `default`, unless the file says something else.
fn read(bytes: &[u8], default: &str) -> Result<Node, String> {
    if crate::convert::utf16_order(bytes).is_some() {
        return Err("It is in UTF-16. Save it in UTF-8 first.".into());
    }
    let encoding: Encoding = encoding_of(bytes).map_err(|e| e.to_string())?;
    let outside: Arc<Scope> = Arc::new(vec![(String::new(), default.to_owned())]);
    let mut open: Vec<Node> = Vec::new();
    let mut root = None;
    let _ = Scanner::new(0).feed(bytes, |token| {
        if matches!(token.kind, Kind::Open | Kind::Empty) {
            let tag = &bytes[token.start as usize..token.end as usize];
            let attributes: Vec<(String, String)> = attributes_in(encoding, tag)
                .into_iter()
                .map(|a| (a.name, a.value))
                .collect();
            let around = open.last().map_or_else(|| Arc::clone(&outside), |n| Arc::clone(&n.scope));
            let scope = match scope_in(&around, &attributes) {
                Some(scope) => Arc::new(scope),
                None => around,
            };
            let name = decode(encoding, name_in(tag));
            let (space, name) = resolve(&scope, &name, true);
            open.push(Node {
                space: space.to_owned(),
                name: name.to_owned(),
                attributes,
                scope: Arc::clone(&scope),
                children: Vec::new(),
            });
        }
        if matches!(token.kind, Kind::Close | Kind::Empty)
            && let Some(node) = open.pop()
        {
            match open.last_mut() {
                Some(parent) => parent.children.push(Arc::new(node)),
                None => {
                    root = Some(node);
                    return ControlFlow::Break(());
                }
            }
        }
        ControlFlow::Continue(())
    });
    root.ok_or_else(|| "It is not a complete XML file.".into())
}

/// Which namespaces `xs:any` allows, and how what it stands for is checked.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Wildcard {
    /// Those in `spaces`, or all but those if false.
    only: bool,
    spaces: Vec<String>,
    /// What is inside is not looked at.
    pub skip: bool,
}

impl Wildcard {
    fn new(node: &Node, target: &str) -> Self {
        let (only, spaces) = match node.get("namespace").unwrap_or("##any").trim() {
            "##any" => (false, Vec::new()),
            "##other" => (false, vec![target.to_owned(), String::new()]),
            list => {
                let spaces = list.split_whitespace().map(|space| match space {
                    "##targetNamespace" => target.to_owned(),
                    "##local" => String::new(),
                    space => space.to_owned(),
                });
                (true, spaces.collect())
            }
        };
        Self {
            only,
            spaces,
            skip: node.get("processContents") == Some("skip"),
        }
    }

    pub fn allows(&self, space: &str) -> bool {
        self.spaces.iter().any(|s| s == space) == self.only
    }
}

/// What the children of an element may be, from some point on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Content {
    /// Nothing more.
    End,
    /// Something that is not described, so that anything is right from here on.
    Unknown,
    Element(ElementId),
    Any(Arc<Wildcard>),
    Sequence(Arc<(Content, Content)>),
    Choice(Arc<Vec<Content>>),
    /// So many times: at least, and at most.
    Repeat(Arc<Content>, u32, Option<u32>),
    /// Each of them, in any order.
    All(Arc<Vec<Content>>),
}

pub(crate) enum Match {
    Element(ElementId),
    Any { skip: bool },
}

fn sequence(first: Content, then: Content) -> Content {
    match (first, then) {
        (Content::End, one) | (one, Content::End) => one,
        (Content::Unknown, _) => Content::Unknown,
        // Always in the same order, so that equal ones are recognized.
        (Content::Sequence(parts), then) => {
            let (a, b) = (parts.0.clone(), parts.1.clone());
            Content::Sequence(Arc::new((a, sequence(b, then))))
        }
        parts => Content::Sequence(Arc::new(parts)),
    }
}

fn repeat(what: Content, min: u32, max: Option<u32>) -> Content {
    match (what, min, max) {
        (Content::End, ..) | (_, _, Some(0)) => Content::End,
        (one, 1, Some(1)) => one,
        (what, ..) => Content::Repeat(Arc::new(what), min, max),
    }
}

impl Content {
    /// Whether it may end here.
    pub fn may_end(&self) -> bool {
        match self {
            Self::End | Self::Unknown => true,
            Self::Element(_) | Self::Any(_) => false,
            Self::Sequence(parts) => parts.0.may_end() && parts.1.may_end(),
            Self::Choice(parts) => parts.iter().any(Self::may_end),
            Self::Repeat(what, min, _) => *min == 0 || what.may_end(),
            Self::All(parts) => parts.iter().all(Self::may_end),
        }
    }

    /// What may follow after a child of this name, and what the child is.
    pub fn after(&self, name: NameId, schema: &Schema) -> Option<(Self, Match)> {
        match self {
            Self::End => None,
            Self::Unknown => Some((Self::Unknown, Match::Any { skip: true })),
            Self::Element(id) => {
                let own = schema.elements[*id].name == name;
                let found = own.then_some(*id);
                let found = found.or_else(|| schema.members.get(&(*id, name)).copied())?;
                Some((Self::End, Match::Element(found)))
            }
            Self::Any(wildcard) => wildcard
                .allows(schema.names.space(name))
                .then_some((Self::End, Match::Any { skip: wildcard.skip })),
            Self::Sequence(parts) => match parts.0.after(name, schema) {
                Some((rest, found)) => Some((sequence(rest, parts.1.clone()), found)),
                None if parts.0.may_end() => parts.1.after(name, schema),
                None => None,
            },
            Self::Choice(parts) => parts.iter().find_map(|part| part.after(name, schema)),
            Self::Repeat(what, min, max) => {
                let (rest, found) = what.after(name, schema)?;
                let more = repeat(
                    (**what).clone(),
                    min.saturating_sub(1),
                    max.map(|max| max.saturating_sub(1)),
                );
                Some((sequence(rest, more), found))
            }
            Self::All(parts) => {
                let mut all = parts.iter().enumerate();
                let (at, (rest, found)) =
                    all.find_map(|(n, part)| part.after(name, schema).map(|after| (n, after)))?;
                let mut left = parts.to_vec();
                if rest == Self::End {
                    left.remove(at);
                } else {
                    left[at] = rest;
                }
                let left = if left.is_empty() {
                    Self::End
                } else {
                    Self::All(Arc::new(left))
                };
                Some((left, found))
            }
        }
    }

    /// The names that may come next.
    pub fn expected(&self, schema: &Schema, out: &mut Vec<String>) {
        let mut add = |name: &str| {
            let name = format!("<{name}>");
            if !out.contains(&name) {
                out.push(name);
            }
        };
        match self {
            Self::End | Self::Unknown => {}
            Self::Element(id) => add(schema.names.name(schema.elements[*id].name)),
            Self::Any(_) => add("any element"),
            Self::Sequence(parts) => {
                parts.0.expected(schema, out);
                if parts.0.may_end() {
                    parts.1.expected(schema, out);
                }
            }
            Self::Choice(parts) | Self::All(parts) => {
                parts.iter().for_each(|part| part.expected(schema, out));
            }
            Self::Repeat(what, ..) => what.expected(schema, out),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Inside {
    /// Not described. Elements that the schema knows are checked anyway.
    Anything,
    Text(Arc<Simple>),
    Elements { content: Content, mixed: bool },
}

#[derive(Clone, Debug)]
pub(crate) struct AttributeUse {
    pub name: NameId,
    /// None for any value.
    pub simple: Option<Arc<Simple>>,
    pub required: bool,
    pub fixed: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Type {
    pub inside: Inside,
    pub attributes: Vec<AttributeUse>,
    pub any_attribute: Option<Wildcard>,
    /// It can only be the base of others.
    pub is_abstract: bool,
}

impl Type {
    fn anything() -> Self {
        Self {
            inside: Inside::Anything,
            attributes: Vec::new(),
            any_attribute: Some(Wildcard {
                only: false,
                spaces: Vec::new(),
                skip: true,
            }),
            is_abstract: false,
        }
    }

    fn text(simple: Arc<Simple>) -> Self {
        Self {
            inside: Inside::Text(simple),
            attributes: Vec::new(),
            any_attribute: None,
            is_abstract: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Element {
    pub name: NameId,
    pub kind: TypeId,
    pub nillable: bool,
    pub is_abstract: bool,
    pub fixed: Option<String>,
    /// The value of an empty element.
    pub default: bool,
}

/// A schema that is ready for checking.
pub(crate) struct Schema {
    pub names: Names,
    pub elements: Vec<Element>,
    pub types: Vec<Type>,
    /// Those that can be the root element.
    pub global: HashMap<NameId, ElementId>,
    pub global_types: HashMap<NameId, TypeId>,
    /// The elements that can stand for another one, by its number.
    members: HashMap<(ElementId, NameId), ElementId>,
    /// What is not checked.
    pub notes: Vec<String>,
}

/// A schema file.
struct Source {
    target: String,
    elements_qualified: bool,
    attributes_qualified: bool,
}

/// Where something is described: its element, and the number of its file.
type Place = (Arc<Node>, usize);

#[derive(Clone)]
enum State {
    Waiting(Arc<Node>, usize),
    Working,
    Done,
}

/// What may be described at the top of a schema.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Top {
    Element,
    Type,
    Group,
    AttributeGroup,
    Attribute,
}

struct Builder {
    schema: Schema,
    sources: Vec<Source>,
    top: HashMap<(Top, NameId), Place>,
    states: Vec<State>,
    built_in: HashMap<String, TypeId>,
    /// The types without a name, by the address of their node. A group that is
    /// used inside of itself, by such a type, would never end without this. The
    /// nodes are kept, so that no address is used twice.
    inline: HashMap<usize, (Arc<Node>, TypeId)>,
    /// The groups that are being read, to notice those inside of themselves.
    groups: Vec<NameId>,
    read: HashSet<(PathBuf, String)>,
}

/// The parts of a type that are read from several places.
#[derive(Default)]
struct Attributes {
    uses: Vec<AttributeUse>,
    prohibited: Vec<NameId>,
    any: Option<Wildcard>,
}

/// Reads a schema and the files it refers to.
pub(crate) fn load(path: &Path) -> io::Result<Schema> {
    let mut builder = Builder {
        schema: Schema {
            names: Names::default(),
            elements: Vec::new(),
            types: vec![Type::anything()],
            global: HashMap::new(),
            global_types: HashMap::new(),
            members: HashMap::new(),
            notes: Vec::new(),
        },
        sources: Vec::new(),
        top: HashMap::new(),
        states: vec![State::Done],
        built_in: HashMap::new(),
        inline: HashMap::new(),
        groups: Vec::new(),
        read: HashSet::new(),
    };
    let wrong = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
    builder
        .file(path, None)
        .map_err(|why| wrong(format!("{}: {why}", path.display())))?;
    builder.all();
    if builder.schema.global.is_empty() {
        return Err(wrong("The schema does not describe any element.".into()));
    }
    Ok(builder.schema)
}

impl Builder {
    fn note(&mut self, text: impl Into<String>) {
        let text = text.into();
        if !self.schema.notes.contains(&text) {
            self.schema.notes.push(text);
        }
    }

    /// Reads a file. One that is included without a namespace of its own takes
    /// over that of the file around it.
    fn file(&mut self, path: &Path, around: Option<&str>) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let mut root = read(&bytes, "")?;
        if !root.is("schema") {
            return Err("It is not an XSD schema.".into());
        }
        if let (None, Some(around)) = (root.get("targetNamespace"), around) {
            root = read(&bytes, around)?;
        }
        let target = root.get("targetNamespace").or(around).unwrap_or("").to_owned();
        let real = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        if !self.read.insert((real, target.clone())) {
            return Ok(());
        }
        let qualified = |name| root.get(name) == Some("qualified");
        self.sources.push(Source {
            target: target.clone(),
            elements_qualified: qualified("elementFormDefault"),
            attributes_qualified: qualified("attributeFormDefault"),
        });
        let source = self.sources.len() - 1;
        for node in &root.children {
            if node.space != XSD {
                continue;
            }
            let kind = match node.name.as_str() {
                "include" | "import" | "redefine" | "override" => {
                    if matches!(node.name.as_str(), "redefine" | "override") {
                        self.note("Changes to the types of other files (redefine, override).");
                    }
                    let around = (node.name != "import").then_some(target.as_str());
                    if let Some(location) = node.get("schemaLocation") {
                        self.other_file(path, location, around);
                    }
                    continue;
                }
                "element" => Top::Element,
                "simpleType" | "complexType" => Top::Type,
                "group" => Top::Group,
                "attributeGroup" => Top::AttributeGroup,
                "attribute" => Top::Attribute,
                _ => continue,
            };
            if let Some(name) = node.get("name") {
                let id = self.schema.names.id(&target, name.trim());
                let place = (Arc::clone(node), source);
                self.top.entry((kind, id)).or_insert(place);
            }
        }
        Ok(())
    }

    fn other_file(&mut self, from: &Path, location: &str, around: Option<&str>) {
        let local = location.trim().strip_prefix("file://").unwrap_or(location.trim());
        if local.contains("://") {
            // The app does not go online by itself.
            self.note(format!("What {local} describes, because it is not on this computer."));
            return;
        }
        let path = from.parent().unwrap_or(Path::new("")).join(local.replace("%20", " "));
        if let Err(why) = self.file(&path, around) {
            self.note(format!("What {local} describes, which could not be read: {why}"));
        }
    }

    /// Reads everything that can be used by a file.
    fn all(&mut self) {
        let named: Vec<(Top, NameId)> = self.top.keys().copied().collect();
        for (kind, name) in named {
            match kind {
                Top::Element => {
                    let id = self.element(name);
                    self.schema.global.insert(name, id);
                }
                Top::Type => {
                    self.named_type(name);
                }
                _ => {}
            }
        }
        let mut next = 0;
        while next < self.states.len() {
            self.finish(next);
            next += 1;
        }
        self.substitutes();
    }

    /// Notes which elements can stand for which others.
    fn substitutes(&mut self) {
        let mut heads: HashMap<NameId, Vec<NameId>> = HashMap::new();
        for ((kind, name), (node, _)) in &self.top {
            if *kind == Top::Element
                && let Some(list) = node.get("substitutionGroup")
            {
                for head in list.split_whitespace() {
                    let (space, own) = resolve(&node.scope, head, true);
                    let head = self.schema.names.id(space, own);
                    heads.entry(*name).or_default().push(head);
                }
            }
        }
        for &member in heads.keys() {
            let mut seen: Vec<NameId> = vec![member];
            let mut at = 0;
            while at < seen.len() {
                for head in heads.get(&seen[at]).into_iter().flatten() {
                    if !seen.contains(head) {
                        seen.push(*head);
                    }
                }
                at += 1;
            }
            let global = &self.schema.global;
            for head in &seen[1..] {
                if let (Some(&head), Some(&id)) = (global.get(head), global.get(&member)) {
                    self.schema.members.insert((head, member), id);
                }
            }
        }
    }

    fn name_of(&mut self, node: &Node, name: &str) -> (NameId, bool) {
        let (space, own) = resolve(&node.scope, name.trim(), true);
        (self.schema.names.id(space, own), space == XSD)
    }

    fn new_type(&mut self, state: State) -> TypeId {
        self.schema.types.push(Type::anything());
        self.states.push(state);
        self.states.len() - 1
    }

    /// The type of this name, which may be read later.
    fn named_type(&mut self, name: NameId) -> TypeId {
        if let Some(&id) = self.schema.global_types.get(&name) {
            return id;
        }
        let id = match self.top.get(&(Top::Type, name)).cloned() {
            Some((node, source)) => self.new_type(State::Waiting(node, source)),
            None => {
                let missing = self.schema.names.name(name).to_owned();
                self.note(format!("The type {missing}, which is not described."));
                ANYTHING
            }
        };
        self.schema.global_types.insert(name, id);
        id
    }

    fn type_for(&mut self, node: &Node, name: &str) -> TypeId {
        let (id, is_own) = self.name_of(node, name);
        // The schema of XSD itself describes these as well.
        if !is_own || self.top.contains_key(&(Top::Type, id)) {
            return self.named_type(id);
        }
        let own = self.schema.names.name(id).to_owned();
        if let Some(&id) = self.built_in.get(&own) {
            return id;
        }
        if matches!(own.as_str(), "ID" | "IDREF" | "IDREFS") {
            self.note("Whether values are unique, or refer to others (ID, IDREF).");
        }
        let id = match built_in(&own) {
            Some(simple) => {
                let id = self.new_type(State::Done);
                self.schema.types[id] = Type::text(Arc::new(simple));
                id
            }
            None => {
                if own != "anyType" {
                    self.note(format!("The type {own}, which XSD does not have."));
                }
                ANYTHING
            }
        };
        self.built_in.insert(own, id);
        id
    }

    /// Reads a type now, if it is still waiting.
    fn finish(&mut self, id: TypeId) {
        match self.states[id].clone() {
            State::Done => {}
            State::Working => self.note("Types that are made from themselves."),
            State::Waiting(node, source) => {
                self.states[id] = State::Working;
                let read = if node.is("simpleType") {
                    self.simple_type(&node, source).map_or_else(Type::anything, Type::text)
                } else {
                    self.complex_type(&node, source)
                };
                self.schema.types[id] = read;
                self.states[id] = State::Done;
            }
        }
    }

    fn finished(&mut self, id: TypeId) -> Type {
        self.finish(id);
        self.schema.types[id].clone()
    }

    fn simple_for(&mut self, node: &Node, name: &str) -> Option<Arc<Simple>> {
        let id = self.type_for(node, name);
        match self.finished(id).inside {
            Inside::Text(simple) => Some(simple),
            _ => None,
        }
    }

    /// None if it is not known what is allowed.
    fn simple_type(&mut self, node: &Node, source: usize) -> Option<Arc<Simple>> {
        if let Some(list) = node.child(&["list"]) {
            let item = match (list.get("itemType"), list.child(&["simpleType"])) {
                (Some(name), _) => self.simple_for(list, name)?,
                (None, inner) => self.simple_type(&Arc::clone(inner?), source)?,
            };
            return Some(Arc::new(Simple {
                variety: Variety::List(item),
                space: Space::Collapse,
                rules: Vec::new(),
            }));
        }
        if let Some(union) = node.child(&["union"]) {
            let mut types = Vec::new();
            for name in union.get("memberTypes").unwrap_or("").split_whitespace() {
                types.push(self.simple_for(union, name)?);
            }
            for inner in union.children.iter().filter(|c| c.is("simpleType")) {
                types.push(self.simple_type(inner, source)?);
            }
            return Some(Arc::new(Simple {
                variety: Variety::Union(types),
                space: Space::Keep,
                rules: Vec::new(),
            }));
        }
        let restriction = node.child(&["restriction"])?;
        let base = match (restriction.get("base"), restriction.child(&["simpleType"])) {
            (Some(name), _) => self.simple_for(restriction, name)?,
            (None, inner) => self.simple_type(&Arc::clone(inner?), source)?,
        };
        Some(self.restricted(&base, restriction))
    }

    /// `base` with the rules in `node`.
    fn restricted(&mut self, base: &Arc<Simple>, node: &Node) -> Arc<Simple> {
        let mut simple = Simple::clone(base);
        let (mut patterns, mut values, mut all_known) = (Vec::new(), Vec::new(), true);
        for rule in node.children.iter().filter(|c| c.space == XSD) {
            let value = rule.get("value").unwrap_or("");
            let number = value.trim().parse::<u64>().ok();
            let bound = |holds, words| Some(Rule::Bound(value.trim().to_owned(), holds, words));
            let rule = match rule.name.as_str() {
                "pattern" => {
                    match pattern(value) {
                        Some(pattern) => patterns.push(pattern),
                        None => {
                            all_known = false;
                            self.note(format!("The pattern {value}, which is not supported."));
                        }
                    }
                    None
                }
                "enumeration" => {
                    values.push(value.to_owned());
                    None
                }
                "whiteSpace" => {
                    simple.space = match value {
                        "collapse" => Space::Collapse,
                        "replace" => Space::Replace,
                        _ => simple.space,
                    };
                    None
                }
                "length" => number.map(Rule::Length),
                "minLength" => number.map(Rule::MinLength),
                "maxLength" => number.map(Rule::MaxLength),
                "totalDigits" => number.map(Rule::Digits),
                "fractionDigits" => number.map(Rule::Fraction),
                "minInclusive" => bound(Ordering::is_ge as fn(Ordering) -> bool, "at least"),
                "maxInclusive" => bound(Ordering::is_le as fn(Ordering) -> bool, "at most"),
                "minExclusive" => bound(Ordering::is_gt as fn(Ordering) -> bool, "more than"),
                "maxExclusive" => bound(Ordering::is_lt as fn(Ordering) -> bool, "less than"),
                "assertion" | "explicitTimezone" => {
                    self.note("Rules of XSD 1.1 (assertion, explicitTimezone).");
                    None
                }
                _ => None,
            };
            simple.rules.extend(rule);
        }
        // With one that is not known, any value could be right.
        if !patterns.is_empty() && all_known {
            simple.rules.push(Rule::Patterns(patterns));
        }
        if !values.is_empty() {
            simple.rules.push(Rule::Values(values));
        }
        Arc::new(simple)
    }

    fn complex_type(&mut self, node: &Node, source: usize) -> Type {
        let mut attributes = Attributes::default();
        let mut read = if let Some(simple) = node.child(&["simpleContent"]) {
            self.derived(&Arc::clone(simple), source, false)
        } else if let Some(complex) = node.child(&["complexContent"]) {
            let mixed = complex.get("mixed").map_or(node.is_true("mixed"), |_| {
                complex.is_true("mixed")
            });
            self.derived(&Arc::clone(complex), source, mixed)
        } else {
            let content = self.content_in(node, source);
            self.attributes(node, source, &mut attributes);
            attributes.uses.retain(|a| !attributes.prohibited.contains(&a.name));
            Type {
                inside: Inside::Elements {
                    content,
                    mixed: node.is_true("mixed"),
                },
                attributes: attributes.uses,
                any_attribute: attributes.any,
                is_abstract: false,
            }
        };
        if node.child(&["assert", "openContent"]).is_some() {
            self.note("Rules of XSD 1.1 (assert, openContent).");
        }
        read.is_abstract = node.is_true("abstract");
        read
    }

    /// A type that adds to another one, or allows less. `node` is its content.
    fn derived(&mut self, node: &Node, source: usize, mixed: bool) -> Type {
        let Some(change) = node.child(&["extension", "restriction"]).cloned() else {
            return Type::anything();
        };
        let extends = change.is("extension");
        let base = match change.get("base") {
            Some(name) => {
                let id = self.type_for(&change, name);
                self.finished(id)
            }
            None => Type::anything(),
        };
        let mut attributes = Attributes::default();
        self.attributes(&change, source, &mut attributes);
        let inside = match base.inside {
            Inside::Text(simple) if extends => Inside::Text(simple),
            Inside::Text(simple) => {
                let inner = change.child(&["simpleType"]).cloned();
                let simple = match inner {
                    Some(inner) => self.simple_type(&inner, source).unwrap_or(simple),
                    None => simple,
                };
                Inside::Text(self.restricted(&simple, &change))
            }
            // Text among elements can be restricted to a simple type.
            Inside::Elements { .. } | Inside::Anything if node.is("simpleContent") => {
                let inner = change.child(&["simpleType"]).cloned();
                match inner.and_then(|inner| self.simple_type(&inner, source)) {
                    Some(simple) => Inside::Text(self.restricted(&simple, &change)),
                    None => Inside::Anything,
                }
            }
            Inside::Anything if extends => Inside::Anything,
            Inside::Elements {
                content,
                mixed: base_mixed,
            } if extends => {
                let own = self.content_in(&change, source);
                Inside::Elements {
                    content: sequence(content, own),
                    mixed: mixed || base_mixed,
                }
            }
            Inside::Elements { .. } | Inside::Anything => Inside::Elements {
                content: self.content_in(&change, source),
                mixed,
            },
        };
        // Those of the base type stay, unless they are described again.
        for old in base.attributes {
            let again = attributes.uses.iter().any(|a| a.name == old.name);
            if !again {
                attributes.uses.push(old);
            }
        }
        attributes.uses.retain(|a| !attributes.prohibited.contains(&a.name));
        Type {
            inside,
            attributes: attributes.uses,
            any_attribute: if extends {
                attributes.any.or(base.any_attribute)
            } else {
                attributes.any
            },
            is_abstract: false,
        }
    }

    /// The elements in a type or a group.
    fn content_in(&mut self, node: &Node, source: usize) -> Content {
        let found = node.child(&["sequence", "choice", "all", "group"]).cloned();
        found.map_or(Content::End, |found| self.particle(&found, source))
    }

    fn particle(&mut self, node: &Node, source: usize) -> Content {
        let number = |name: &str| node.get(name).and_then(|n| n.trim().parse::<u32>().ok());
        let min = number("minOccurs").unwrap_or(1);
        // None for "unbounded", or for more than can be counted.
        let max = match node.get("maxOccurs") {
            Some(max) => max.trim().parse::<u32>().ok(),
            None => Some(1),
        };
        let mut parts = Vec::new();
        if matches!(node.name.as_str(), "sequence" | "choice" | "all") {
            for child in &node.children {
                let is_part = ["element", "group", "choice", "sequence", "any"]
                    .iter()
                    .any(|name| child.is(name));
                if is_part {
                    parts.push(self.particle(child, source));
                }
            }
        }
        let what = match node.name.as_str() {
            "element" => Content::Element(self.element_in(node, source)),
            "any" => {
                if node.get("notNamespace").or(node.get("notQName")).is_some() {
                    self.note("Rules of XSD 1.1 (notNamespace, notQName).");
                }
                Content::Any(Arc::new(Wildcard::new(node, &self.sources[source].target)))
            }
            "group" => self.group(node),
            "sequence" => parts.into_iter().rev().fold(Content::End, |then, first| {
                sequence(first, then)
            }),
            // Only of one part that can be left out, it can be left out.
            "choice" if parts.is_empty() => Content::End,
            "choice" => Content::Choice(Arc::new(parts)),
            "all" => {
                parts.retain(|part| *part != Content::End);
                if parts.is_empty() {
                    Content::End
                } else {
                    Content::All(Arc::new(parts))
                }
            }
            _ => Content::End,
        };
        repeat(what, min, max)
    }

    fn group(&mut self, node: &Node) -> Content {
        let Some(name) = node.get("ref") else {
            return Content::End;
        };
        let (id, _) = self.name_of(node, name);
        let found = self.top.get(&(Top::Group, id)).cloned();
        let Some((found, source)) = found.filter(|_| !self.groups.contains(&id)) else {
            self.note(format!("The group {name}, which is not described."));
            return Content::Unknown;
        };
        self.groups.push(id);
        let content = self.content_in(&found, source);
        self.groups.pop();
        content
    }

    /// An element inside of a type.
    fn element_in(&mut self, node: &Node, source: usize) -> ElementId {
        if let Some(name) = node.get("ref") {
            let (id, _) = self.name_of(node, name);
            return self.element(id);
        }
        let qualified = match node.get("form") {
            Some(form) => form == "qualified",
            None => self.sources[source].elements_qualified,
        };
        let space = if qualified {
            self.sources[source].target.clone()
        } else {
            String::new()
        };
        let name = self.schema.names.id(&space, node.get("name").unwrap_or("").trim());
        self.schema.elements.push(Element {
            name,
            kind: ANYTHING,
            nillable: false,
            is_abstract: false,
            fixed: None,
            default: false,
        });
        let id = self.schema.elements.len() - 1;
        self.describe(id, node, source);
        id
    }

    /// The element of this name at the top of a schema.
    fn element(&mut self, name: NameId) -> ElementId {
        if let Some(&id) = self.schema.global.get(&name) {
            return id;
        }
        self.schema.elements.push(Element {
            name,
            kind: ANYTHING,
            nillable: true,
            is_abstract: false,
            fixed: None,
            default: false,
        });
        let id = self.schema.elements.len() - 1;
        match self.top.get(&(Top::Element, name)).cloned() {
            Some((node, source)) => {
                self.schema.global.insert(name, id);
                self.describe(id, &node, source);
            }
            None => {
                let missing = self.schema.names.name(name).to_owned();
                self.note(format!("The element {missing}, which is not described."));
            }
        }
        id
    }

    fn describe(&mut self, id: ElementId, node: &Node, source: usize) {
        let inner = node.child(&["simpleType", "complexType"]).cloned();
        let kind = if let Some(name) = node.get("type") {
            self.type_for(node, name)
        } else if let Some(inner) = inner {
            let at = Arc::as_ptr(&inner) as usize;
            match self.inline.get(&at) {
                Some((_, known)) => *known,
                None => {
                    let new = self.new_type(State::Waiting(Arc::clone(&inner), source));
                    self.inline.insert(at, (inner, new));
                    new
                }
            }
        } else if let Some(head) = node.get("substitutionGroup") {
            let head = head.split_whitespace().next().unwrap_or("");
            let (head, _) = self.name_of(node, head);
            let head = self.element(head);
            self.schema.elements[head].kind
        } else {
            ANYTHING
        };
        if node.child(&["key", "keyref", "unique"]).is_some() {
            self.note("Whether values are unique, or refer to others (key, keyref, unique).");
        }
        if node.child(&["alternative"]).is_some() {
            self.note("Rules of XSD 1.1 (alternative).");
        }
        let element = &mut self.schema.elements[id];
        element.kind = kind;
        element.nillable = node.is_true("nillable");
        element.is_abstract = node.is_true("abstract");
        element.fixed = node.get("fixed").map(str::to_owned);
        element.default = node.get("default").is_some();
    }

    /// The attributes in a type or a group of them.
    fn attributes(&mut self, node: &Node, source: usize, out: &mut Attributes) {
        for child in node.children.iter().filter(|c| c.space == XSD) {
            match child.name.as_str() {
                "attribute" => self.attribute(child, source, out),
                "anyAttribute" => {
                    out.any = Some(Wildcard::new(child, &self.sources[source].target));
                }
                "attributeGroup" => {
                    let Some(name) = child.get("ref") else {
                        continue;
                    };
                    let (id, _) = self.name_of(child, name);
                    let found = self.top.get(&(Top::AttributeGroup, id)).cloned();
                    match found.filter(|_| !self.groups.contains(&id)) {
                        Some((group, source)) => {
                            self.groups.push(id);
                            self.attributes(&group, source, out);
                            self.groups.pop();
                        }
                        None => {
                            self.note(format!("The attributes {name}, which are not described."));
                            out.any = Type::anything().any_attribute;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn attribute(&mut self, node: &Node, source: usize, out: &mut Attributes) {
        let (name, described) = if let Some(name) = node.get("ref") {
            let (id, _) = self.name_of(node, name);
            (id, self.top.get(&(Top::Attribute, id)).cloned())
        } else {
            let qualified = match node.get("form") {
                Some(form) => form == "qualified",
                None => self.sources[source].attributes_qualified,
            };
            let space = if qualified {
                self.sources[source].target.clone()
            } else {
                String::new()
            };
            (self.schema.names.id(&space, node.get("name").unwrap_or("").trim()), None)
        };
        if node.get("use") == Some("prohibited") {
            out.prohibited.push(name);
            return;
        }
        let simple = match &described {
            Some((node, source)) => self.type_of_attribute(node, *source),
            None => self.type_of_attribute(node, source),
        };
        let fixed = node.get("fixed").map(str::to_owned);
        let general = described.and_then(|(node, _)| node.get("fixed").map(str::to_owned));
        out.uses.push(AttributeUse {
            name,
            simple,
            required: node.get("use") == Some("required"),
            fixed: fixed.or(general),
        });
    }

    fn type_of_attribute(&mut self, node: &Node, source: usize) -> Option<Arc<Simple>> {
        match (node.get("type"), node.child(&["simpleType"]).cloned()) {
            (Some(name), _) => self.simple_for(node, name),
            (None, Some(inner)) => self.simple_type(&inner, source),
            (None, None) => None,
        }
    }
}
