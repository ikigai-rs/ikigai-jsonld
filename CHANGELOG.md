# Changelog

## 0.6.3

- A crate that only writes JSON-LD can take `from_rdf` alone, with `default-features = false`.
  The `json-ld` crate, the `urn:jsonld:*` operators, `space`, `SPACE_ID`, `PinnedContextLoader`
  and `MAX_CONTEXT_DEPENDENCY_DEPTH` are now the `processor` feature, which is on by default. A
  consumer that already sets `default-features = false` and uses any of them must add
  `features = ["processor"]`.
- `from_rdf` writes compact JSON instead of indented JSON, which is about half the size for
  ordinary data. The document means the same; its bytes differ from 0.6.2, so an ETag or digest
  taken from them changes once. The operators still write indented JSON.
- No persisted state changes and nothing to migrate.

## 0.6.2

- Convert RDF 1.2 directional language strings to JSON-LD value objects with
  `@direction`; datasets containing them were previously refused. No persisted
  state changes and nothing to migrate.

## 0.6.1

- Add a deterministic RDF dataset to expanded JSON-LD conversion for Rust callers.
  IRI and blank-node `rdf:type` objects become `@type`; literal objects remain
  properties. No persisted state changes.

## 0.6.0

- The module moved to ikigai-core 0.5.7, which enables clean reuse by default.

## 0.5.3

- Add an opt-in offline loader with SHA-256-pinned VC Data Model 2.0, Open Badges
  3.0.3, and Multikey contexts. The `urn:jsonld:*` endpoints retain their existing
  loader. No persisted state changes and nothing to migrate.

## 0.5.2

- Invalid `base` values on all four JSON-LD operations and invalid `face` values on `prune` that previously selected a default now return an error naming the argument. Omitted arguments still use the same defaults. No persisted state changes.
