//! The committed JSON Schema is the one the message types describe.
#![cfg(feature = "schemars")]

const COMMITTED: &str = include_str!("../schemas/component-protocol.json");

#[test]
fn the_committed_schema_matches_the_messages() {
    assert_eq!(
        basemind_component_protocol::json_schema(),
        COMMITTED,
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
