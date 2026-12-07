//! The committed JSON Schema is the one the message types describe.
#![cfg(feature = "schemars")]

const COMMITTED: &str = include_str!("../schemas/component-protocol.json");

#[test]
fn the_committed_schema_matches_the_messages() {
    // Compare parsed documents, not bytes: `poly fmt` reformats the committed JSON.
    let generated: serde_json::Value =
        serde_json::from_str(&basemind_component_protocol::json_schema()).expect("the generated schema parses");
    let committed: serde_json::Value = serde_json::from_str(COMMITTED).expect("the committed schema parses");
    assert_eq!(
        generated, committed,
        "the protocol messages changed; regenerate the schema with \
         `cargo test -p basemind-component-protocol --features schemars --test schema -- --ignored regenerate`"
    );
}

#[test]
#[ignore = "regenerates the committed schema"]
fn regenerate() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schemas/component-protocol.json");
    std::fs::write(path, basemind_component_protocol::json_schema()).expect("write the schema");
}
