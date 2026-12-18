#[test]
fn oxjsonld_emits_rdf_type_property() {
    use oxrdf::{vocab::rdf, GraphNameRef, NamedNodeRef, QuadRef};
    let mut s = oxjsonld::JsonLdSerializer::new().for_writer(Vec::new());
    s.serialize_quad(QuadRef::new(
        NamedNodeRef::new("urn:s").unwrap(),
        rdf::TYPE,
        NamedNodeRef::new("http://xmlns.com/foaf/0.1/Person").unwrap(),
        GraphNameRef::DefaultGraph,
    ))
    .unwrap();
    let output = String::from_utf8(s.finish().unwrap()).unwrap();
    println!("{output}");
    assert!(output.contains("http://www.w3.org/1999/02/22-rdf-syntax-ns#type"));
    assert!(!output.contains("@type"));
}
