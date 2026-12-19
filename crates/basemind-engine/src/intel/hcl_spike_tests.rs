//! Golden tests of the `hcl-edit` Terraform reference spike over a small module tree.

use super::*;

const MAIN: &str = include_str!("../../../../tests/fixtures/intel/hcl_spike/root/main.tf");
const VARIABLES: &str = include_str!("../../../../tests/fixtures/intel/hcl_spike/root/variables.tf");
const NET_OUTPUTS: &str = include_str!("../../../../tests/fixtures/intel/hcl_spike/root/modules/net/outputs.tf");
const BROKEN: &str = include_str!("../../../../tests/fixtures/intel/hcl_spike/root/broken.tf");

fn files() -> Vec<SourceFile> {
    [
        ("root/main.tf", MAIN),
        ("root/variables.tf", VARIABLES),
        ("root/modules/net/outputs.tf", NET_OUTPUTS),
        ("root/broken.tf", BROKEN),
    ]
    .into_iter()
    .map(|(path, text)| SourceFile {
        path: path.to_string(),
        text: text.to_string(),
    })
    .collect()
}

/// The byte of `needle` inside the first `anchor` of `text`.
fn at(text: &str, anchor: &str, needle: &str) -> u32 {
    let start = text.find(anchor).expect("anchor");
    (start + anchor.find(needle).expect("needle")) as u32
}

/// The edge of `address` whose use starts at `use_start` of `use_file`.
fn edge<'a>(out: &'a SpikeOutput, use_file: &str, use_start: u32, address: &str) -> Vec<&'a SpikeEdge> {
    out.edges
        .iter()
        .filter(|edge| edge.use_file == use_file && edge.use_start == use_start && edge.address == address)
        .collect()
}

#[test]
fn a_var_reference_binds_to_the_variable_block_of_a_sibling_file() {
    let out = resolve(&files());
    let use_start = at(MAIN, "app-${var.region}", "region");
    let found = edge(&out, "root/main.tf", use_start, "var.region");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].def_file, "root/variables.tf");
    assert_eq!(found[0].def_start, at(VARIABLES, "variable \"region\"", "region"));
    assert_eq!(found[0].def_end, found[0].def_start + "region".len() as u32);
    assert_eq!(found[0].scope, EdgeScope::SameModule);
}

#[test]
fn a_local_reference_binds_to_its_attribute_in_the_same_file() {
    let out = resolve(&files());
    let found = edge(
        &out,
        "root/main.tf",
        at(MAIN, "${local.prefix}", "prefix"),
        "local.prefix",
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].def_start, at(MAIN, "  prefix =", "prefix"));
    assert_eq!(found[0].scope, EdgeScope::SameFile);
}

#[test]
fn resource_and_data_references_bind_to_the_last_label_of_their_block() {
    let out = resolve(&files());
    let resource = edge(
        &out,
        "root/main.tf",
        at(MAIN, "aws_s3_bucket.logs[", "logs"),
        "aws_s3_bucket.logs",
    );
    assert_eq!(resource.len(), 1);
    assert_eq!(
        resource[0].def_start,
        at(MAIN, "resource \"aws_s3_bucket\" \"logs\"", "logs")
    );
    let data = edge(
        &out,
        "root/main.tf",
        at(MAIN, "data.aws_ami.base.id", "base"),
        "data.aws_ami.base",
    );
    assert_eq!(data.len(), 1);
    assert_eq!(data[0].def_start, at(MAIN, "data \"aws_ami\" \"base\"", "base"));
}

#[test]
fn each_count_and_self_bind_to_the_enclosing_block() {
    let out = resolve(&files());
    let each = edge(&out, "root/main.tf", at(MAIN, "${each.key}", "each"), "each");
    assert_eq!(each.len(), 1);
    assert_eq!(each[0].def_start, at(MAIN, "  for_each =", "for_each"));
    let count = edge(&out, "root/main.tf", at(MAIN, "${count.index}", "count"), "count");
    assert_eq!(count.len(), 1);
    assert_eq!(count[0].def_start, at(MAIN, "  count  ", "count"));
    let this = edge(&out, "root/main.tf", at(MAIN, "Self = self.id", "self"), "self");
    assert_eq!(this.len(), 1);
    assert_eq!(
        this[0].def_start,
        at(MAIN, "resource \"aws_s3_bucket\" \"logs\"", "logs")
    );
}

#[test]
fn a_module_output_reference_binds_through_the_module_source_directory() {
    let out = resolve(&files());
    let module = edge(&out, "root/main.tf", at(MAIN, "module.net.vpc_id", "net"), "module.net");
    assert_eq!(
        module.len(),
        0,
        "module.net.vpc_id is one address for the output, not for the module"
    );
    let output = edge(
        &out,
        "root/main.tf",
        at(MAIN, "module.net.vpc_id", "vpc_id"),
        "module.net.vpc_id",
    );
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].def_file, "root/modules/net/outputs.tf");
    assert_eq!(output[0].def_start, at(NET_OUTPUTS, "output \"vpc_id\"", "vpc_id"));
    assert_eq!(output[0].scope, EdgeScope::ChildModule);
}

#[test]
fn an_undeclared_variable_is_unbound_and_a_syntax_error_is_reported() {
    let out = resolve(&files());
    assert_eq!(out.unbound.len(), 1);
    assert_eq!(out.unbound[0].address, "var.missing");
    assert_eq!(out.unbound[0].start, at(MAIN, "var.missing", "missing"));
    assert_eq!(out.parse_failures.len(), 1);
    assert_eq!(out.parse_failures[0].0, "root/broken.tf");
}

#[test]
fn the_per_file_facts_carry_exports_and_in_file_edges_in_the_engine_model() {
    let out = resolve(&files());
    let facts = &out.facts["root/main.tf"];
    let names: Vec<&str> = facts.exports.iter().map(|export| export.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "local.prefix",
            "aws_s3_bucket.logs",
            "aws_instance.web",
            "data.aws_ami.base",
            "module.net",
            "output.vpc",
            "output.bad"
        ]
    );
    assert!(facts.unbound.iter().any(|unbound| unbound.path == ["var", "region"]));
    assert!(
        facts
            .intra
            .iter()
            .any(|edge| edge.use_start == at(MAIN, "${local.prefix}", "prefix"))
    );
}

#[test]
fn normalize_resolves_dot_segments() {
    assert_eq!(normalize("a/b/./../c"), "a/c");
    assert_eq!(normalize("./m"), "m");
}
