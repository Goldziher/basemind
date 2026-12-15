//! Agreement of the protoc-style resolution with strict `protox` compilation.
//!
//! The fixtures under `tests/fixtures/intel/proto_agree` import only each other and the bundled
//! well-known files, so `protox::compile` accepts them. For every file, the set of qualified names
//! its type references, extendees and rpc types resolve to through [`proto_facts`] and [`bind`] must
//! equal the set `protox` resolves, which follows protoc's `LookupSymbol`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use prost_types::{DescriptorProto, FileDescriptorProto};

use super::*;
use crate::intel::proto_facts;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/intel/proto_agree");
const FILES: [&str; 3] = [
    "agree/base/types.proto",
    "agree/v1/shared.proto",
    "agree/v1/service.proto",
];

fn names(set: &[&str]) -> BTreeSet<String> {
    set.iter().map(|name| (*name).to_string()).collect()
}

fn message_names(message: &DescriptorProto, out: &mut BTreeSet<String>) {
    for field in message.field.iter().chain(&message.extension) {
        out.extend(
            [field.type_name(), field.extendee()]
                .into_iter()
                .filter(|name| !name.is_empty())
                .map(trim_dot),
        );
    }
    for nested in &message.nested_type {
        message_names(nested, out);
    }
}

fn trim_dot(name: &str) -> String {
    name.trim_start_matches('.').to_string()
}

/// The qualified names the strict compiler resolved the references of `file` to.
fn strict_names(file: &FileDescriptorProto) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for message in &file.message_type {
        message_names(message, &mut out);
    }
    for field in &file.extension {
        out.extend(
            [field.type_name(), field.extendee()]
                .into_iter()
                .filter(|name| !name.is_empty())
                .map(trim_dot),
        );
    }
    for method in file.service.iter().flat_map(|service| &service.method) {
        out.extend([method.input_type(), method.output_type()].map(trim_dot));
    }
    out
}

fn strict() -> BTreeMap<String, BTreeSet<String>> {
    let set = protox::compile(FILES, [ROOT]).expect("the agreement fixtures compile under strict protox");
    set.file
        .iter()
        .map(|file| (file.name().to_string(), strict_names(file)))
        .collect()
}

#[test]
fn every_reference_resolves_to_the_name_strict_protox_resolves_it_to() {
    let sources: Vec<(&str, String)> = FILES
        .iter()
        .map(|rel| {
            (
                *rel,
                std::fs::read_to_string(Path::new(ROOT).join(rel)).expect("fixture"),
            )
        })
        .collect();
    let facts: Vec<(&str, FileResolvedRefs)> = sources
        .iter()
        .map(|(rel, text)| (*rel, proto_facts::resolve(text.as_bytes()).expect("facts")))
        .collect();
    let visible: Vec<Arc<DeclaringFile>> = facts
        .iter()
        .map(|(rel, refs)| {
            Arc::new(DeclaringFile {
                path: (*rel).to_string(),
                exports: refs.exports.clone(),
            })
        })
        .collect();
    let declared = |path: &str, start: u32| -> String {
        visible
            .iter()
            .find(|file| file.path == path)
            .and_then(|file| file.exports.iter().find(|export| export.name_start == start))
            .map(|export| export.name.clone())
            .expect("a joined edge lands on an export")
    };

    let strict = strict();
    for (rel, refs) in &facts {
        let mut ours: BTreeSet<String> = refs.intra.iter().map(|edge| declared(rel, edge.def_start)).collect();
        ours.extend(
            bind(&refs.unbound, &visible)
                .iter()
                .map(|edge| declared(&edge.def, edge.def_start)),
        );
        assert_eq!(Some(&ours), strict.get(*rel), "{rel}");
    }
    assert_eq!(
        strict["agree/v1/service.proto"],
        names(&[
            "agree.base.Extendable",
            "agree.base.Money",
            "agree.base.Outer.Inner.Mode",
            "agree.v1.Request",
            "agree.v1.Request.Local.Deep",
            "agree.v1.Shared",
        ])
    );
}
