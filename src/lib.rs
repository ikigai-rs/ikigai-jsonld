//! `ikigai-jsonld` — JSON-LD operators as ikigai resources.
//!
//! `urn:jsonld:expand` / `:flatten` / `:compact` run the JSON-LD 1.1 API algorithms over a
//! piped `content` document, via the `json-ld` crate with a **static, no-network context
//! loader** ([`NoLoader`]). They're `application/ld+json → application/ld+json`
//! *transformations* (not media-type conversions), so they're plain operation endpoints, not
//! transreptors: `expand`/`flatten` are auto-invocable (content only); `compact` is
//! parameterized by a `context`. (Framing is not in the underlying crate; the layers
//! "shape a graph by root" need is served by SPARQL `CONSTRUCT` for now.)
//!
//! Rust callers can opt into [`PinnedContextLoader`] to use bundled credential contexts offline.
//!
//! The ops are async in `json-ld`, but with `NoLoader` they do **no I/O** — they complete in
//! a single poll — so each drives that future with `now_or_never` (poll once, take the result,
//! never park). Wasm-safe by construction (no executor, no blocking); a clean error if a future
//! ever unexpectedly pends. `expand`/`flatten` are therefore plain synchronous endpoints.
//!
//! `compact` is a genuinely `async` endpoint, because its `context` may be **a resource**: a
//! value starting with `{`/`[` is inline JSON, anything else is an IRI resolved through the
//! kernel (`inv.source`, or `urn:httpGet` for http(s)) — so the context that shapes a
//! compaction is itself addressable (the trust-boundary egress-filter framing), and the
//! result inherits the context's golden thread (cacheable, invalidated when it changes). The
//! one `await` is that resolution; the `json-ld` compaction stays single-poll afterward.
//!
//! Every answer is `.cacheable()`, so each is a function of its input alone, byte for byte:
//! `flatten` sorts its nodes by `@id` (json-ld's `ordered`), since its node map is a `HashMap`
//! whose order changes per computation (ledger #1564; `tests/determinism.rs`).
//!
//! `prune` is `compact` with an allowlist: expand, remove every property, type and datatype
//! the `context` does not define (a prefix is not a term), drop nodes left empty, compact.
//! It refuses a context with `@vocab`, and its `face=report` lists what was removed. The
//! trust-boundary egress filter, ledger #1180; the rules are in `prune`'s notes.
//!
//! Every document (and `compact`'s and `prune`'s inline or resolved `context`) is bounded in JSON nesting
//! before json-ld sees it, since json-ld's algorithms recurse once per nested object and
//! array, and natively the work runs on a thread sized for that bound ([`MAX_JSON_NESTING`],
//! `depth`'s notes, ledger #1042). A document nested deeper is refused as a typed
//! `InvalidArgument` naming the argument that carried it.
//!
//! Flat contexts can recurse through term definitions too; `context_depth` bounds potential
//! dependency chains, including scoped definitions, before context processing.
//!
//! Heavy dependency (the `json-ld` tree), so this is a standalone crate meant to be
//! lazy-loaded as a WASM module — the ikigai-xslt playbook — keeping it out of the host's
//! core wasm bundle.

#![forbid(unsafe_code)]

mod context_depth;
mod depth;
mod from_rdf;
pub use context_depth::MAX_CONTEXT_DEPENDENCY_DEPTH;
pub use from_rdf::{from_rdf, FromRdfError};
mod pinned;
mod prune;
pub use depth::{check_json_nesting, JSON_LD_STACK, MAX_JSON_NESTING};
pub use pinned::PinnedContextLoader;

use async_trait::async_trait;
use contextual::WithContext;
use futures::future::FutureExt;
use ikigai_core::{
    space_iri, ArgRef, ArgSpec, Description, Endpoint, EndpointSpace, Error, Exact, FnEndpoint,
    Invocation, Iri, ReprType, Representation, Request, Result, Verb,
};
use json_ld::syntax::{Parse, Print, TryFromJson};
use json_ld::{IriBuf, JsonLdProcessor, NoLoader, RemoteContextReference, RemoteDocument};

/// Read optional text, using caller-facing guidance for arguments that are not inline.
fn optional_text<'a>(inv: &'a Invocation<'_>, name: &str) -> Result<Option<&'a str>> {
    inv.optional_str(name).map_err(|error| match error {
        Error::InvalidArgument { name, detail } => {
            let detail = match inv.request.args.get(&name) {
                Some(ArgRef::Content(_)) => {
                    "A body was supplied. Pass the value as inline text.".into()
                }
                Some(ArgRef::Reference(_)) => {
                    "A reference was supplied. Pass the value as inline text.".into()
                }
                _ => format!("The value is {detail}. Pass it as UTF-8 text."),
            };
            Error::InvalidArgument { name, detail }
        }
        other => other,
    })
}

/// Parse `content` (JSON-LD bytes) into a `RemoteDocument`, with an optional base IRI.
fn parse_doc(content: &[u8], base: Option<&str>) -> Result<RemoteDocument<IriBuf>> {
    let text = std::str::from_utf8(content)
        .map_err(|e| Error::Endpoint(format!("JSON-LD input is not UTF-8: {e}")))?;
    let (value, _) = json_ld::syntax::Value::parse_str(text)
        .map_err(|e| Error::Endpoint(format!("JSON-LD parse error: {e}")))?;
    context_depth::check(&value, "content", false)?;
    let base_iri = match base {
        Some(b) => Some(
            IriBuf::new(b.to_string())
                .map_err(|_| Error::InvalidArgument {
                    name: "base".into(),
                    detail: "The value is not an absolute IRI. Use an absolute IRI such as https://example.org/.".into(),
                })?,
        ),
        None => None,
    };
    Ok(RemoteDocument::new(base_iri, None, value))
}

/// An `application/ld+json` representation from a printed JSON string.
fn repr(json: String) -> Representation {
    Representation::new(
        ReprType::new("application/ld+json").with_param("charset", "utf-8"),
        json.into_bytes(),
    )
    .cacheable()
}

fn expand(inv: &Invocation<'_>) -> Result<Representation> {
    // Core's typed refusal, unchanged: `MissingArgument` when absent, `InvalidArgument` when
    // not inline, so a caller can tell its own omission from a failure here.
    let content = inv.inline_arg("content")?;
    check_json_nesting(content, "content")?;
    let base = optional_text(inv, "base")?;
    depth::on_json_ld_stack(|| expand_doc(content, base))
}

fn expand_doc(content: &[u8], base: Option<&str>) -> Result<Representation> {
    let doc = parse_doc(content, base)?;
    let loader = NoLoader;
    let expanded = doc
        .expand(&loader)
        .now_or_never()
        .ok_or_else(|| Error::Endpoint("JSON-LD expand did not complete synchronously".into()))?
        .map_err(|e| Error::Endpoint(format!("JSON-LD expand failed: {e}")))?;
    // ExpandedDocument prints only with a vocabulary; `()` is the no-op vocabulary (IRIs are
    // IriBuf), and `.with(&())` wraps it as a plain `Print`-able value.
    Ok(repr(expanded.with(&()).pretty_print().to_string()))
}

fn flatten(inv: &Invocation<'_>) -> Result<Representation> {
    // Core's typed refusal, unchanged: `MissingArgument` when absent, `InvalidArgument` when
    // not inline, so a caller can tell its own omission from a failure here.
    let content = inv.inline_arg("content")?;
    check_json_nesting(content, "content")?;
    let base = optional_text(inv, "base")?;
    depth::on_json_ld_stack(|| flatten_doc(content, base))
}

fn flatten_doc(content: &[u8], base: Option<&str>) -> Result<Representation> {
    let doc = parse_doc(content, base)?;
    let loader = NoLoader;
    let mut generator = json_ld::rdf_types::generator::Blank::new();
    // `ordered` is what makes this a function of its input (ledger #1564). json-ld collects
    // the flattened nodes in a `HashMap` keyed by node id, and with `ordered` off it emits them
    // in that map's iteration order, which `std`'s per-map random seed changes from one
    // computation to the next (24 orders in 24 runs over a document of ten blank nodes). On,
    // it sorts every graph's nodes by id, the spec's `ordered` flattening. It touches nothing
    // else: flattening always expands unordered, and the labels `_:0`, `_:1`, … are minted in
    // the expanded document's own (insertion) order, so they were stable already.
    let options = json_ld::Options {
        ordered: true,
        ..Default::default()
    };
    let flattened = doc
        .flatten_using(&mut generator, &loader, options)
        .now_or_never()
        .ok_or_else(|| Error::Endpoint("JSON-LD flatten did not complete synchronously".into()))?
        .map_err(|e| Error::Endpoint(format!("JSON-LD flatten failed: {e}")))?;
    Ok(repr(flattened.pretty_print().to_string()))
}

/// Is `s` an inline JSON-LD context (`{…}` / `[…]`) rather than a resource reference? A bare
/// `urn:`/`http(s)` IRI is the by-reference case; an object or array literal is inline.
fn is_inline_context(s: &str) -> bool {
    matches!(s.trim_start().chars().next(), Some('{') | Some('['))
}

/// Resolve a `context` reference through the kernel — `urn:`/`file:` directly via `inv.source`,
/// http(s) via the `urn:httpGet` module — recording it as a dependency so the compaction is
/// cacheable and invalidates when the context resource changes. (Mirrors the xslt module's
/// stylesheet/src resolution.)
async fn resolve_context(inv: &Invocation<'_>, uri: &str) -> Result<Representation> {
    if uri.starts_with("http://") || uri.starts_with("https://") {
        let get = Iri::parse("urn:httpGet").expect("urn:httpGet is a valid IRI");
        let request = Request::new(Verb::Source, get)
            .with_arg("url", ArgRef::Inline(uri.as_bytes().to_vec()));
        inv.issue(request).await
    } else {
        let iri = Iri::parse(uri)
            .map_err(|e| Error::Endpoint(format!("bad context IRI `{uri}`: {e}")))?;
        inv.source(&iri).await
    }
}

/// Parse already-loaded context bytes: either a bare context value (`{"name": …}`) or a context
/// *document* (`{"@context": {…}}`), unwrapped to its `@context` value. Returns that JSON value
/// and the JSON-LD context it parses as.
fn parse_context(
    context_bytes: &[u8],
) -> Result<(json_ld::syntax::Value, json_ld::syntax::Context)> {
    let ctx_text = std::str::from_utf8(context_bytes)
        .map_err(|e| Error::Endpoint(format!("context is not UTF-8: {e}")))?;
    let (ctx_value, _) = json_ld::syntax::Value::parse_str(ctx_text)
        .map_err(|e| Error::Endpoint(format!("context parse error: {e}")))?;
    let context_value = match ctx_value.as_object().and_then(|o| o.get("@context").next()) {
        Some(inner) => inner.clone(),
        None => ctx_value,
    };
    context_depth::check(&context_value, "context", true)?;
    let context = json_ld::syntax::Context::try_from_json(context_value.clone())
        .map_err(|e| Error::Endpoint(format!("invalid JSON-LD context: {e}")))?;
    Ok((context_value, context))
}

/// Compact `content` against `context_bytes` (already-loaded JSON-LD context bytes). Sync: the
/// `json-ld` compaction is single-poll under `NoLoader`, and no `json-ld` value crosses an await.
/// Both are bounded in nesting already; this runs on the sized thread.
fn compact_doc(content: &[u8], context_bytes: &[u8], base: Option<&str>) -> Result<Representation> {
    let doc = parse_doc(content, base)?;
    let (_, context) = parse_context(context_bytes)?;
    let remote_ctx = RemoteContextReference::Loaded(RemoteDocument::new(None, None, context));

    let loader = NoLoader;
    let compacted = doc
        .compact(remote_ctx, &loader)
        .now_or_never()
        .ok_or_else(|| Error::Endpoint("JSON-LD compact did not complete synchronously".into()))?
        .map_err(|e| Error::Endpoint(format!("JSON-LD compact failed: {e}")))?;
    Ok(repr(compacted.pretty_print().to_string()))
}

/// `urn:jsonld:compact` — an async endpoint, since its `context` may be a resource to resolve
/// (inline `{…}` JSON is used directly). See the module docs.
struct CompactEndpoint;

#[async_trait]
impl Endpoint for CompactEndpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        // Typed refusals from core (`MissingArgument`/`InvalidArgument`), as in `expand`.
        let content = inv.inline_arg("content")?.to_vec();
        let context_arg = inv.inline_str("context")?;
        let base = optional_text(inv, "base")?;
        // Bound the document before anything is resolved for it.
        check_json_nesting(&content, "content")?;

        // Inline JSON used directly; anything else is a resource reference resolved through the
        // kernel (the one await — no json-ld value is live across it, so the future stays Send).
        let context_bytes = if is_inline_context(context_arg) {
            context_arg.as_bytes().to_vec()
        } else {
            resolve_context(inv, context_arg).await?.bytes
        };
        // A context nests too (scoped contexts recurse), inline or resolved; either way it
        // arrived through `context`.
        check_json_nesting(&context_bytes, "context")?;
        depth::on_json_ld_stack(|| compact_doc(&content, &context_bytes, base))
    }

    fn name(&self) -> &str {
        "jsonld-compact"
    }

    fn describe(&self) -> Description {
        Description::new("jsonld-compact")
            .title("JSON-LD compact")
            .summary(
                "Compact a JSON-LD document against a supplied context — short terms, and the \
                 basis of the trust-boundary egress filter.",
            )
            .verb(Verb::Source)
            .verb(Verb::Meta)
            .input(content_input())
            .input(
                // A union — inline JSON or a resource IRI — has no ArgSpec spelling:
                // `xsd:anyURI` would tell `urn:kernel:validate` that `{…}` is malformed.
                // `xsd:string` is the type of what the wire carries; `is_inline_context`
                // decides which half a value is.
                ArgSpec::new("context")
                    .summary("the JSON-LD context: inline JSON ({…}) or a resolvable resource IRI")
                    .class(XSD_STRING),
            )
            .input(base_input())
            .output("application/ld+json")
    }
}

/// `urn:jsonld:prune`: expand, remove everything `context` does not define, compact. The
/// trust-boundary egress filter (ledger #1180); see `prune`'s notes for the rules. Async for the
/// same reason as compact: `context` may be a resource.
struct PruneEndpoint;

#[async_trait]
impl Endpoint for PruneEndpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        // Typed refusals from core (`MissingArgument`/`InvalidArgument`), as in `expand`.
        let content = inv.inline_arg("content")?.to_vec();
        let context_arg = inv.inline_str("context")?;
        let base = optional_text(inv, "base")?;
        let face = prune::Face::parse(optional_text(inv, "face")?)?;
        check_json_nesting(&content, "content")?;
        let context_bytes = if is_inline_context(context_arg) {
            context_arg.as_bytes().to_vec()
        } else {
            resolve_context(inv, context_arg).await?.bytes
        };
        check_json_nesting(&context_bytes, "context")?;
        depth::on_json_ld_stack(|| prune::prune_doc(&content, &context_bytes, base, face))
    }

    fn name(&self) -> &str {
        "jsonld-prune"
    }

    fn describe(&self) -> Description {
        Description::new("jsonld-prune")
            .title("JSON-LD prune")
            .summary(
                "Keep only what a context defines: expand, drop every property, reverse \
                 property, type and datatype that is not a term of the context (a prefix is not \
                 a term), drop nodes left empty, compact. Refuses a context with @vocab. The \
                 trust-boundary egress filter; face=report lists what was dropped.",
            )
            .verb(Verb::Source)
            .verb(Verb::Meta)
            .input(content_input())
            .input(
                ArgSpec::new("context")
                    .summary(
                        "the allowlist context, with no @vocab: inline JSON ({…}) or a \
                         resolvable resource IRI",
                    )
                    .class(XSD_STRING),
            )
            .input(base_input())
            .input(
                ArgSpec::new("face")
                    .summary("document (the pruned document) or report (what was dropped, as JSON)")
                    .class(XSD_STRING)
                    .one_of(prune::Face::NAMES)
                    .default_value("document"),
            )
            .output("application/ld+json")
            .output("application/json")
    }
}

/// The XSD datatypes the inputs declare — an agent (and `urn:kernel:validate`) reads the
/// `class` to form a call.
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
const XSD_ANY_URI: &str = "http://www.w3.org/2001/XMLSchema#anyURI";

/// `content`: a JSON-LD document. `xsd:string` is the type of what the wire carries (a
/// piped value, an MCP argument); the value's own shape — a document that parses as JSON-LD
/// — is a constraint no ArgSpec can state.
fn content_input() -> ArgSpec {
    ArgSpec::new("content")
        .summary("the JSON-LD document — usually piped in")
        .class(XSD_STRING)
}
fn base_input() -> ArgSpec {
    ArgSpec::new("base")
        .summary("optional base IRI for relative references")
        .class(XSD_ANY_URI)
        .optional()
}

/// The name [`space`] claims: `urn:iki:space:jsonld`.
pub const SPACE_ID: &str = "urn:iki:space:jsonld";

/// The space binding `urn:jsonld:expand` / `:flatten` / `:compact` / `:prune`, named [`SPACE_ID`].
///
/// Configuration-free (no parameters, nothing read while building it), so the name is a true
/// claim: every call holds the same four doors. It goes on LAST, because binding another door
/// drops it: a host that extends this space holds different doors and must name its own.
pub fn space() -> EndpointSpace {
    EndpointSpace::new()
        .bind(
            Exact::new("urn:jsonld:expand"),
            FnEndpoint::new("jsonld-expand", |inv: &Invocation<'_>| expand(inv)).with_description(
                Description::new("jsonld-expand")
                    .title("JSON-LD expand")
                    .summary("Expand a JSON-LD document to its fully-explicit (no-context) form.")
                    .verb(Verb::Source)
                    .verb(Verb::Meta)
                    .input(content_input())
                    .input(base_input())
                    .output("application/ld+json"),
            ),
        )
        .bind(
            Exact::new("urn:jsonld:flatten"),
            FnEndpoint::new("jsonld-flatten", |inv: &Invocation<'_>| flatten(inv))
                .with_description(
                    Description::new("jsonld-flatten")
                        .title("JSON-LD flatten")
                        .summary("Flatten a JSON-LD document: every node moved to the top level.")
                        .verb(Verb::Source)
                        .verb(Verb::Meta)
                        .input(content_input())
                        .input(base_input())
                        .output("application/ld+json"),
                ),
        )
        .bind(Exact::new("urn:jsonld:compact"), CompactEndpoint)
        .bind(Exact::new("urn:jsonld:prune"), PruneEndpoint)
        .named(space_iri("jsonld"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use ikigai_core::{ArgRef, Capability, Iri, Kernel, Request};
    use std::sync::Arc;

    const DOC: &str = r#"{"@context":{"name":"http://xmlns.com/foaf/0.1/name"},
        "@id":"http://example.org/ada","name":"Ada"}"#;

    fn run(iri: &str, content: &str, extra: &[(&str, &str)]) -> Result<Representation> {
        let kernel = Kernel::new(Arc::new(space()));
        let mut req = Request::new(Verb::Source, Iri::parse(iri).unwrap())
            .with_arg("content", ArgRef::Inline(content.as_bytes().to_vec()));
        for &(k, v) in extra {
            req = req.with_arg(k, ArgRef::Inline(v.as_bytes().to_vec()));
        }
        block_on(kernel.issue(req, &Capability::root()))
    }

    #[test]
    fn expand_makes_iris_explicit() {
        let rep = run("urn:jsonld:expand", DOC, &[]).unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        assert!(body.contains("http://xmlns.com/foaf/0.1/name"), "{body}");
        assert!(body.contains("Ada"));
        assert_eq!(rep.repr_type.media_type, "application/ld+json");
    }

    #[test]
    fn flatten_produces_a_node_list() {
        let rep = run("urn:jsonld:flatten", DOC, &[]).unwrap();
        assert!(String::from_utf8(rep.bytes).unwrap().contains("Ada"));
    }

    #[test]
    fn compact_shortens_against_a_context() {
        let ctx = r#"{"@context":{"name":"http://xmlns.com/foaf/0.1/name"}}"#;
        let rep = run("urn:jsonld:compact", DOC, &[("context", ctx)]).unwrap();
        let body = String::from_utf8(rep.bytes).unwrap();
        assert!(
            body.contains("\"name\""),
            "compacted to the short term: {body}"
        );
        assert!(body.contains("Ada"));
    }

    #[test]
    fn compact_resolves_a_context_reference() {
        // A `context=<iri>` that isn't inline JSON is sourced through the kernel — the
        // context is itself a resource. Bind one alongside the jsonld space and compact
        // against it by IRI.
        use ikigai_core::{Fallback, FnEndpoint, Space};
        const CTX: &str = r#"{"@context":{"name":"http://xmlns.com/foaf/0.1/name"}}"#;
        let context_space = EndpointSpace::new().bind(
            Exact::new("urn:data:test-context"),
            FnEndpoint::new("test-context", |_inv: &Invocation<'_>| {
                Ok(Representation::new(
                    ReprType::new("application/ld+json"),
                    CTX.as_bytes().to_vec(),
                ))
            }),
        );
        let root = Fallback::new(vec![
            Arc::new(space()) as Arc<dyn Space>,
            Arc::new(context_space) as Arc<dyn Space>,
        ]);
        let kernel = Kernel::new(Arc::new(root));
        let req = Request::new(Verb::Source, Iri::parse("urn:jsonld:compact").unwrap())
            .with_arg("content", ArgRef::Inline(DOC.as_bytes().to_vec()))
            .with_arg(
                "context",
                ArgRef::Inline("urn:data:test-context".as_bytes().to_vec()),
            );
        let body = String::from_utf8(
            block_on(kernel.issue(req, &Capability::root()))
                .unwrap()
                .bytes,
        )
        .unwrap();
        assert!(
            body.contains("\"name\""),
            "compacted via context resource: {body}"
        );
        assert!(body.contains("Ada"));
    }

    /// A required input left out is refused as a typed `MissingArgument` naming it, never an
    /// untyped endpoint error: the caller's omission, not this module's failure
    /// (ikigai-conformance 0.8.0's REQUIRED check).
    #[test]
    fn a_missing_required_input_is_a_typed_missing_argument() {
        let kernel = Kernel::new(Arc::new(space()));
        const CTX: &str = r#"{"@context":{"name":"http://xmlns.com/foaf/0.1/name"}}"#;
        // (endpoint, the arguments given, the required one left out)
        type Case = (
            &'static str,
            &'static [(&'static str, &'static str)],
            &'static str,
        );
        let cases: [Case; 6] = [
            ("urn:jsonld:expand", &[], "content"),
            ("urn:jsonld:flatten", &[], "content"),
            ("urn:jsonld:compact", &[("context", CTX)], "content"),
            ("urn:jsonld:compact", &[("content", DOC)], "context"),
            ("urn:jsonld:prune", &[("context", CTX)], "content"),
            ("urn:jsonld:prune", &[("content", DOC)], "context"),
        ];
        for (iri, args, missing) in cases {
            let mut req = Request::new(Verb::Source, Iri::parse(iri).unwrap());
            for &(k, v) in args {
                req = req.with_arg(k, ArgRef::Inline(v.as_bytes().to_vec()));
            }
            match block_on(kernel.issue(req, &Capability::root())) {
                Err(Error::MissingArgument(name)) => assert_eq!(name, missing, "{iri}"),
                other => {
                    panic!("{iri} without `{missing}`: expected MissingArgument, got {other:?}")
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// This library *as* a dynamically-loadable WASM module (`--features module`):
// `wasm_module!` emits the cdylib glue (a `invoke_session` entry + the `hostCall`
// import + the !Send→Send bridge) over our `space()`, so a host can lazy-fetch
// `ikigai_jsonld.wasm` and resolve `urn:jsonld:*` against it — the heavy json-ld
// tree kept out of the host's wasm. The whole module is one macro line:
//   cargo build --release --lib --features module --target wasm32-unknown-unknown
// ---------------------------------------------------------------------------
#[cfg(feature = "module")]
ikigai_module::wasm_module!(crate::space);

/// Surface a Rust panic in the browser console (module builds only).
#[cfg(feature = "module")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn __module_start() {
    console_error_panic_hook::set_once();
}
