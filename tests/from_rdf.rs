use ikigai_jsonld::from_rdf;
use oxrdf::Dataset;
use oxrdfio::{RdfFormat, RdfParser};
use serde_json::Value;

fn dataset(input: &str, format: RdfFormat) -> Dataset {
    RdfParser::from_format(format)
        .for_slice(input.as_bytes())
        .map(Result::unwrap)
        .collect()
}

// RDF sets and JSON-LD property values are unordered; @list and @json arrays are ordered.
fn normalize(value: &mut Value, ordered: bool) {
    match value {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if key != "@value" {
                    normalize(value, key == "@list");
                }
            }
        }
        Value::Array(values) => {
            for value in values.iter_mut() {
                normalize(value, false);
            }
            if !ordered {
                values.sort_by_cached_key(|v| v.to_string());
            }
        }
        _ => (),
    }
}

#[test]
fn w3c_from_rdf_default_options() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/w3c-from-rdf");
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(root.join("fromRdf-manifest.jsonld")).unwrap())
            .unwrap();
    for test in manifest["sequence"].as_array().unwrap() {
        let name = test["@id"].as_str().unwrap();
        let input = std::fs::read_to_string(root.join(test["input"].as_str().unwrap())).unwrap();
        let data = dataset(&input, RdfFormat::NQuads);
        let result = from_rdf(&data);
        if test.get("expectErrorCode").is_some() {
            assert!(result.is_err(), "{name}");
            continue;
        }
        let result = result.unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(result, from_rdf(&data).unwrap(), "{name}: unstable");
        let mut actual: Value = serde_json::from_str(&result).unwrap();
        let mut expected: Value = serde_json::from_slice(
            &std::fs::read(root.join(test["expect"].as_str().unwrap())).unwrap(),
        )
        .unwrap();
        actual.sort_all_objects();
        expected.sort_all_objects();
        normalize(&mut actual, false);
        normalize(&mut expected, false);
        assert_eq!(actual, expected, "{name}");
    }
}

#[cfg(feature = "processor")] // compacts the result
#[test]
fn rdf_type_objects_and_compaction() {
    use ikigai_core::{ArgRef, Capability, Iri, Kernel, Request, Verb};
    use std::sync::Arc;
    let data = dataset(
        r#"
        <urn:s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://xmlns.com/foaf/0.1/Person> .
        <urn:s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> _:class .
        <urn:s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> "literal" .
    "#,
        RdfFormat::NQuads,
    );
    let expanded = from_rdf(&data).unwrap();
    let value: Value = serde_json::from_str(&expanded).unwrap();
    assert_eq!(
        value[0]["@type"],
        serde_json::json!(["_:class", "http://xmlns.com/foaf/0.1/Person"])
    );
    assert_eq!(
        value[0]["http://www.w3.org/1999/02/22-rdf-syntax-ns#type"],
        serde_json::json!([{"@value": "literal"}])
    );
    let kernel = Kernel::new(Arc::new(ikigai_jsonld::space()));
    let request = Request::new(Verb::Source, Iri::parse("urn:jsonld:compact").unwrap())
        .with_arg("content", ArgRef::Inline(expanded.into_bytes()))
        .with_arg(
            "context",
            ArgRef::Inline(br#"{"@context":{"foaf":"http://xmlns.com/foaf/0.1/"}}"#.to_vec()),
        );
    let result = futures::executor::block_on(kernel.issue(request, &Capability::root())).unwrap();
    let compacted: Value = serde_json::from_slice(&result.bytes).unwrap();
    assert!(compacted["@type"]
        .as_array()
        .unwrap()
        .contains(&Value::String("foaf:Person".into())));

    let one_type = dataset("<urn:s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://xmlns.com/foaf/0.1/Person> .", RdfFormat::NQuads);
    let request = Request::new(Verb::Source, Iri::parse("urn:jsonld:compact").unwrap())
        .with_arg(
            "content",
            ArgRef::Inline(from_rdf(&one_type).unwrap().into_bytes()),
        )
        .with_arg(
            "context",
            ArgRef::Inline(br#"{"@context":{"foaf":"http://xmlns.com/foaf/0.1/"}}"#.to_vec()),
        );
    let result = futures::executor::block_on(kernel.issue(request, &Capability::root())).unwrap();
    let compacted: Value = serde_json::from_slice(&result.bytes).unwrap();
    assert_eq!(compacted["@type"], "foaf:Person");
}

#[test]
fn dataset_order_does_not_change_bytes() {
    let lines: Vec<String> = (0..30)
        .map(|i| format!("<urn:s{}> <urn:p> \"{}\" .", i % 5, i))
        .collect();
    let forward = dataset(&lines.join("\n"), RdfFormat::NQuads);
    let reverse = dataset(
        &lines.into_iter().rev().collect::<Vec<_>>().join("\n"),
        RdfFormat::NQuads,
    );
    let expected = from_rdf(&forward).unwrap();
    for _ in 0..20 {
        assert_eq!(from_rdf(&reverse).unwrap(), expected);
    }
}

#[test]
fn nesting_bound_rejects_deep_json_literals_and_nested_lists() {
    // A deeply nested but valid literal below the output bound still succeeds.
    let within = format!("{}0{}", "[".repeat(55), "]".repeat(55));
    let nq = format!(
        "<urn:s> <urn:p> \"{}\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON> .",
        within
    );
    assert!(from_rdf(&dataset(&nq, RdfFormat::NQuads)).is_ok());
    let literal = format!("{}0{}", "[".repeat(70), "]".repeat(70));
    let nq = format!(
        "<urn:s> <urn:p> \"{}\"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON> .",
        literal
    );
    assert!(matches!(
        from_rdf(&dataset(&nq, RdfFormat::NQuads)),
        Err(ikigai_jsonld::FromRdfError::NestingLimit)
    ));
    let mut turtle = String::from("@prefix ex: <urn:> . ex:s ex:p ");
    turtle.push_str(&"( ".repeat(40));
    turtle.push_str("ex:v ");
    turtle.push_str(&") ".repeat(40));
    turtle.push('.');
    assert!(matches!(
        from_rdf(&dataset(&turtle, RdfFormat::Turtle)),
        Err(ikigai_jsonld::FromRdfError::NestingLimit)
    ));
}

#[test]
fn fixed_key_order_across_serde_features() {
    let data = dataset("<urn:s> <urn:p> \"hello\"@en .\n<urn:s> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <urn:T> .", RdfFormat::NQuads);
    assert_eq!(
        from_rdf(&data).unwrap(),
        r#"[{"@id":"urn:s","@type":["urn:T"],"urn:p":[{"@language":"en","@value":"hello"}]}]"#
    );
}

#[test]
fn equivalent_json_literals_are_deduplicated() {
    let data = dataset(
        r#"<urn:s> <urn:p> "{\"b\":2,\"a\":1}"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON> .
<urn:s> <urn:p> "{ \"a\": 1, \"b\": 2 }"^^<http://www.w3.org/1999/02/22-rdf-syntax-ns#JSON> ."#,
        RdfFormat::NQuads,
    );
    let output: Value = serde_json::from_str(&from_rdf(&data).unwrap()).unwrap();
    assert_eq!(output[0]["urn:p"].as_array().unwrap().len(), 1);
}

#[test]
fn directional_language_literals_are_preserved() {
    let data = dataset("<urn:s> <urn:p> \"مرحبا\"@ar--rtl .\n<urn:s> <urn:p> \"مرحبا\"@ar--ltr .\n<urn:s> <urn:p> \"مرحبا\"@ar .", RdfFormat::NQuads);
    let output: Value = serde_json::from_str(&from_rdf(&data).unwrap()).unwrap();
    let values = output[0]["urn:p"].as_array().unwrap();
    assert_eq!(values.len(), 3);
    for expected in [
        serde_json::json!({"@value":"مرحبا", "@language":"ar"}),
        serde_json::json!({"@value":"مرحبا", "@language":"ar", "@direction":"ltr"}),
        serde_json::json!({"@value":"مرحبا", "@language":"ar", "@direction":"rtl"}),
    ] {
        assert!(values.contains(&expected), "{values:?}");
    }
}

#[cfg(feature = "processor")] // compacts the result
#[test]
fn directional_round_trip_and_compaction() {
    use ikigai_core::{ArgRef, Capability, Iri, Kernel, Request, Verb};
    use std::sync::Arc;
    let data = dataset(
        "<urn:s> <urn:p> \"مرحبا\"@ar--rtl .\n<urn:s> <urn:p> \"hello\"@en--ltr .",
        RdfFormat::NQuads,
    );
    let expanded = from_rdf(&data).unwrap();
    let round_trip: Dataset = oxjsonld::JsonLdParser::new()
        .for_slice(expanded.as_bytes())
        .map(Result::unwrap)
        .collect();
    assert_eq!(round_trip, data);
    let kernel = Kernel::new(Arc::new(ikigai_jsonld::space()));
    for context in [
        r#"{"@context":{"p":"urn:p"}}"#,
        r#"{"@context":{"p":{"@id":"urn:p","@language":"ar","@direction":"rtl"}}}"#,
    ] {
        let request = Request::new(Verb::Source, Iri::parse("urn:jsonld:compact").unwrap())
            .with_arg("content", ArgRef::Inline(expanded.as_bytes().to_vec()))
            .with_arg("context", ArgRef::Inline(context.as_bytes().to_vec()));
        let result =
            futures::executor::block_on(kernel.issue(request, &Capability::root())).unwrap();
        let parsed: Dataset = oxjsonld::JsonLdParser::new()
            .for_slice(&result.bytes)
            .map(Result::unwrap)
            .collect();
        assert_eq!(parsed, data, "{}", String::from_utf8_lossy(&result.bytes));
    }
}

#[test]
fn nested_list_limit_and_error_sentence() {
    let make = |n: usize| {
        format!(
            "@prefix ex: <urn:> . ex:s ex:p {}ex:v {}.",
            "( ".repeat(n),
            ") ".repeat(n)
        )
    };
    let within = from_rdf(&dataset(&make(30), RdfFormat::Turtle)).unwrap();
    assert!(ikigai_jsonld::check_json_nesting(within.as_bytes(), "dataset").is_ok());
    let error = from_rdf(&dataset(&make(31), RdfFormat::Turtle)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "The dataset produces JSON nested deeper than 64 (MAX_JSON_NESTING). Flatten the data."
    );
}

#[test]
fn quoted_triples_are_refused() {
    let data = dataset(
        "<urn:s> <urn:p> <<( <urn:a> <urn:b> <urn:c> )>> .",
        RdfFormat::NQuads,
    );
    assert!(matches!(
        from_rdf(&data),
        Err(ikigai_jsonld::FromRdfError::UnsupportedTerm)
    ));
}
