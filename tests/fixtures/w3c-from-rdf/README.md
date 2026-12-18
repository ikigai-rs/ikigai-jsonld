# JSON-LD 1.1 from-RDF test fixtures

These files and manifest entries are from the W3C JSON-LD API test suite as
bundled in `json-ld` 0.21.4 (`tests/json-ld-api/tests/fromRdf` and
`fromRdf-manifest.jsonld`), available at
<https://github.com/w3c/json-ld-api/tree/main/tests/fromRdf>. The manifest is
filtered to the default-option RDF and JSON-LD 1.1 list and JSON literal cases;
the entries and fixture bytes are otherwise unchanged. It includes di01–di04,
which use rdfDirection null. This includes every
fixture in that bundle with an `rdf:type` predicate and `useRdfType` false.
See LICENSE.md for the W3C test suite license.
