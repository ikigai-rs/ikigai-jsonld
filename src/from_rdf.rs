//! JSON-LD 1.1 RDF serialization with the default RDF options.
//!
//! The node map and list conversion follow sections 8.4 and 8.5 of the JSON-LD 1.1 API.
//! The json-ld 0.21 serializer uses linked-data visitors, rather than the dataset-wide
//! node map and reference counting needed for section 8.4 list folding. It retains
//! literal-valued rdf:type properties. Values live in an arena so a list conversion
//! updates references even inside another list.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use oxrdf::{Dataset, GraphNameRef, NamedOrBlankNodeRef, TermRef};
use serde_json::{json, Map, Value};

const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const FIRST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#first";
const REST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest";
const NIL: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#nil";
const LIST: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#List";
const JSON: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON";
const STRING: &str = "http://www.w3.org/2001/XMLSchema#string";

/// A dataset could not be converted to bounded expanded JSON-LD.
#[derive(Debug)]
pub enum FromRdfError {
    /// An rdf:JSON literal is not valid JSON.
    InvalidJson(serde_json::Error),
    /// The expanded output or an rdf:JSON literal exceeds [`crate::MAX_JSON_NESTING`].
    NestingLimit,
    /// RDF 1.2 quoted triples are outside the JSON-LD 1.1 RDF data model.
    UnsupportedTerm,
    /// A directional language string could not be read from oxrdf’s literal formatting.
    /// This is retained as a fallback if that formatting changes.
    UnsupportedDirectionalLiteral(String),
}

impl fmt::Display for FromRdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson(e) => write!(f, "The dataset contains an invalid rdf:JSON literal: {e}. Supply valid JSON."),
            Self::UnsupportedDirectionalLiteral(lit) => write!(f, "The dataset contains the unsupported directional literal {lit}. Supply an RDF 1.1 language string without a direction."),
            Self::UnsupportedTerm => write!(f, "The dataset contains an RDF 1.2 quoted triple. Supply an RDF 1.1 dataset."),
            Self::NestingLimit => write!(f, "The dataset produces JSON nested deeper than {} (MAX_JSON_NESTING). Flatten the data.", crate::MAX_JSON_NESTING),
        }
    }
}
impl std::error::Error for FromRdfError {}

#[derive(Default)]
struct Node {
    types: BTreeSet<String>,
    properties: BTreeMap<String, Vec<usize>>,
    seen: BTreeMap<String, BTreeSet<String>>,
}
impl Node {
    fn is_empty(&self) -> bool {
        self.types.is_empty() && self.properties.is_empty()
    }
    fn is_list_node(&self) -> bool {
        self.properties.len() == 2
            && self.properties.get(FIRST).is_some_and(|v| v.len() == 1)
            && self.properties.get(REST).is_some_and(|v| v.len() == 1)
            && (self.types.is_empty() || (self.types.len() == 1 && self.types.contains(LIST)))
    }
}

#[derive(Clone, PartialEq)]
enum Item {
    Ref(String),
    Literal(Value),
    List(Vec<usize>),
}
#[derive(Clone)]
struct Usage {
    subject: String,
    property: String,
    value: usize,
}
type Nodes = BTreeMap<String, Node>;

fn id(node: NamedOrBlankNodeRef<'_>) -> String {
    match node {
        NamedOrBlankNodeRef::NamedNode(n) => n.as_str().to_owned(),
        NamedOrBlankNodeRef::BlankNode(b) => format!("_:{}", b.as_str()),
    }
}
fn object_id(term: TermRef<'_>) -> Option<String> {
    match term {
        TermRef::NamedNode(n) => Some(n.as_str().to_owned()),
        TermRef::BlankNode(b) => Some(format!("_:{}", b.as_str())),
        TermRef::Literal(_) => None,
        // TermRef::Triple exists only when oxrdf/rdf-12 is enabled.
        #[allow(unreachable_patterns)]
        _ => None,
    }
}
fn is_blank(id: &str) -> bool {
    id.starts_with("_:")
}

/// Convert an RDF dataset to expanded JSON-LD, using `useRdfType = false`,
/// `useNativeTypes = false`. RDF 1.2 directional language strings retain their direction.
///
/// JSON object keys are sorted lexicographically, including inside rdf:JSON values.
/// The JSON is compact, with no indentation: a dataset serves as a body, and indenting it about
/// doubles its size.
/// The returned UTF-8 JSON is byte-stable for the same dataset, including blank
/// node identifiers. Named graphs and RDF lists are represented according to JSON-LD 1.1.
/// The JSON nesting limit is [`crate::MAX_JSON_NESTING`]; flatten deeper data before calling.
pub fn from_rdf(dataset: &Dataset) -> Result<String, FromRdfError> {
    let mut graphs: BTreeMap<Option<String>, Nodes> = BTreeMap::new();
    graphs.entry(None).or_default();
    let mut arena = Vec::<Item>::new();
    // The spec tracks blank-node references across the entire dataset, not just one graph.
    let mut once: BTreeMap<String, Option<Usage>> = BTreeMap::new();
    let mut nil_usages: BTreeMap<Option<String>, Vec<Usage>> = BTreeMap::new();
    let mut quads: Vec<_> = dataset.iter().collect();
    // Reject RDF 1.2 quoted triples before formatting them for sorting.
    if quads.iter().any(|q| {
        !matches!(
            q.object,
            TermRef::NamedNode(_) | TermRef::BlankNode(_) | TermRef::Literal(_)
        )
    }) {
        return Err(FromRdfError::UnsupportedTerm);
    }
    quads.sort_by_cached_key(|q| q.to_string());
    for quad in quads {
        let graph = match quad.graph_name {
            GraphNameRef::DefaultGraph => None,
            GraphNameRef::NamedNode(n) => Some(n.as_str().to_owned()),
            GraphNameRef::BlankNode(b) => Some(format!("_:{}", b.as_str())),
        };
        if let Some(g) = &graph {
            graphs
                .entry(None)
                .or_default()
                .entry(g.clone())
                .or_default();
        }
        let subject = id(quad.subject);
        let predicate = quad.predicate.as_str().to_owned();
        let obj_id = object_id(quad.object);
        let nodes = graphs.entry(graph.clone()).or_default();
        nodes.entry(subject.clone()).or_default();
        if let Some(o) = &obj_id {
            nodes.entry(o.clone()).or_default();
        }
        if predicate == TYPE {
            if let Some(o) = obj_id {
                nodes.get_mut(&subject).unwrap().types.insert(o);
                continue;
            }
        }
        let item = match quad.object {
            TermRef::NamedNode(_) | TermRef::BlankNode(_) => {
                Item::Ref(object_id(quad.object).unwrap())
            }
            TermRef::Literal(lit) => {
                // `direction()` is feature-gated, even when a downstream crate enables it.
                // oxrdf formats directional literals as a quoted value followed by
                // `@language--direction`. Verify the whole suffix before reading it.
                let direction = if let Some(lang) = lit.language().filter(|_| {
                    lit.datatype().as_str()
                        == "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString"
                }) {
                    let formatted = lit.to_string();
                    if formatted.ends_with(&format!("@{lang}--ltr")) {
                        Some("ltr")
                    } else if formatted.ends_with(&format!("@{lang}--rtl")) {
                        Some("rtl")
                    } else {
                        return Err(FromRdfError::UnsupportedDirectionalLiteral(formatted));
                    }
                } else {
                    None
                };
                let mut v = Map::new();
                if lit.datatype().as_str() == JSON {
                    crate::check_json_nesting(lit.value().as_bytes(), "dataset")
                        .map_err(|_| FromRdfError::NestingLimit)?;
                    let mut value: Value =
                        serde_json::from_str(lit.value()).map_err(FromRdfError::InvalidJson)?;
                    value.sort_all_objects();
                    v.insert("@type".into(), Value::String("@json".into()));
                    v.insert("@value".into(), value);
                } else {
                    v.insert("@value".into(), Value::String(lit.value().to_owned()));
                    if let Some(lang) = lit.language() {
                        v.insert("@language".into(), Value::String(lang.to_owned()));
                        if let Some(direction) = direction {
                            v.insert("@direction".into(), Value::String(direction.to_owned()));
                        }
                    } else if lit.datatype().as_str() != STRING {
                        v.insert(
                            "@type".into(),
                            Value::String(lit.datatype().as_str().to_owned()),
                        );
                    }
                }
                Item::Literal(Value::Object(v))
            }
            // TermRef::Triple exists only when oxrdf/rdf-12 is enabled.
            #[allow(unreachable_patterns)]
            _ => return Err(FromRdfError::UnsupportedTerm),
        };
        // Canonical JSON makes equivalent rdf:JSON lexical forms share one key.
        let key = match &item {
            Item::Ref(id) => format!("R{id}"),
            Item::Literal(value) => {
                let mut value = value.clone();
                value.sort_all_objects();
                format!(
                    "L{}",
                    serde_json::to_string(&value).expect("JSON values serialize")
                )
            }
            Item::List(_) => unreachable!("lists are folded after quad processing"),
        };
        let node = nodes.get_mut(&subject).unwrap();
        if !node.seen.entry(predicate.clone()).or_default().insert(key) {
            continue;
        }
        let properties = node.properties.entry(predicate.clone()).or_default();
        let value = arena.len();
        arena.push(item);
        properties.push(value);
        let usage = Usage {
            subject,
            property: predicate,
            value,
        };
        if let Some(o) = object_id(quad.object) {
            if o == NIL {
                nil_usages.entry(graph).or_default().push(usage);
            } else if is_blank(&o) {
                use std::collections::btree_map::Entry;
                match once.entry(o) {
                    Entry::Vacant(e) => {
                        e.insert(Some(usage));
                    }
                    Entry::Occupied(mut e) => {
                        e.insert(None);
                    }
                }
            }
        }
    }
    for (name, usages) in nil_usages {
        let nodes = graphs.get_mut(&name).unwrap();
        for usage in usages {
            let mut usage = usage;
            let mut values = Vec::new();
            let mut list_nodes = Vec::new();
            loop {
                if usage.property != REST || !is_blank(&usage.subject) {
                    break;
                }
                let Some(node) = nodes.get(&usage.subject) else {
                    break;
                };
                if !node.is_list_node() {
                    break;
                }
                let Some(Some(next)) = once.get(&usage.subject) else {
                    break;
                };
                values.push(node.properties[FIRST][0]);
                list_nodes.push(usage.subject.clone());
                usage = next.clone();
            }
            values.reverse();
            arena[usage.value] = Item::List(values);
            for node in list_nodes {
                nodes.remove(&node);
            }
        }
    }
    let default = graphs.remove(&None).unwrap();
    let mut result = Vec::new();
    for (subject, node) in default {
        let graph = graphs.remove(&Some(subject.clone()));
        if node.is_empty() && graph.is_none() {
            continue;
        }
        let mut value = render_node(&subject, &node, &arena)?;
        if let Some(graph) = graph {
            let mut values = Vec::new();
            for (s, n) in graph {
                if !n.is_empty() {
                    values.push(Value::Object(render_node(&s, &n, &arena)?));
                }
            }
            value.insert("@graph".into(), Value::Array(values));
        }
        result.push(Value::Object(value));
    }
    let mut result = Value::Array(result);
    result.sort_all_objects();
    let output = serde_json::to_string(&result).expect("JSON values always serialize");
    crate::check_json_nesting(output.as_bytes(), "dataset")
        .map_err(|_| FromRdfError::NestingLimit)?;
    Ok(output)
}

fn render_node(id: &str, node: &Node, arena: &[Item]) -> Result<Map<String, Value>, FromRdfError> {
    let mut out = Map::new();
    out.insert("@id".into(), json!(id));
    if !node.types.is_empty() {
        out.insert("@type".into(), json!(node.types));
    }
    for (p, items) in &node.properties {
        let mut values = Vec::new();
        for &item in items {
            values.push(render_item(item, arena, 0)?);
        }
        out.insert(p.clone(), Value::Array(values));
    }
    Ok(out)
}
fn render_item(index: usize, arena: &[Item], depth: usize) -> Result<Value, FromRdfError> {
    if depth >= crate::MAX_JSON_NESTING / 2 {
        return Err(FromRdfError::NestingLimit);
    }
    match &arena[index] {
        Item::Ref(id) => Ok(json!({"@id": id})),
        Item::Literal(value) => Ok(value.clone()),
        Item::List(items) => {
            let values = items
                .iter()
                .map(|i| render_item(*i, arena, depth + 1))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"@list": values}))
        }
    }
}
