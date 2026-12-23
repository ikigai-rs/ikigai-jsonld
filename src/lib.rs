//! `ikigai-jsonld` — JSON-LD operators as ikigai resources.
//!
//! `urn:jsonld:expand` / `:flatten` / `:compact` run the JSON-LD 1.1 API algorithms over a
//! piped `content` document, via the `json-ld` crate with a **static, no-network context
//! loader** (`NoLoader`). They're `application/ld+json → application/ld+json`
//! *transformations* (not media-type conversions), so they're plain operation endpoints, not
//! transreptors: `expand`/`flatten` are auto-invocable (content only); `compact` is
//! parameterized by a `context`. (Framing is not in the underlying crate; the layers
//! "shape a graph by root" need is served by SPARQL `CONSTRUCT` for now.)
//!
//! Rust callers can opt into `PinnedContextLoader` to use bundled credential contexts offline.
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
//!
//! # The converter alone
//!
//! [`from_rdf`] needs none of that tree. The `processor` feature, on by default, holds the
//! `json-ld` crate, `space` and `PinnedContextLoader`; `default-features = false` leaves
//! [`from_rdf`] and [`check_json_nesting`].

#![forbid(unsafe_code)]

mod depth;
mod from_rdf;
pub use depth::{check_json_nesting, JSON_LD_STACK, MAX_JSON_NESTING};
pub use from_rdf::{from_rdf, FromRdfError};

#[cfg(feature = "processor")]
mod context_depth;
#[cfg(feature = "processor")]
mod operators;
#[cfg(feature = "processor")]
mod pinned;
#[cfg(feature = "processor")]
mod prune;
#[cfg(feature = "processor")]
pub use context_depth::MAX_CONTEXT_DEPENDENCY_DEPTH;
#[cfg(feature = "processor")]
pub use operators::{space, SPACE_ID};
#[cfg(feature = "processor")]
pub use pinned::PinnedContextLoader;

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
