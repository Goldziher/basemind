//! The declarations a Terraform file exports and the references it leaves unbound.

use super::tests::grammar_unavailable;
use super::unbound::MAX_UNBOUND_PER_FILE;
use super::*;

fn facts(lang: LangId, src: &str) -> Option<FileResolvedRefs> {
    if grammar_unavailable(lang) {
        return None;
    }
    Some(resolve_stackgraph(lang, src.as_bytes()).unwrap_or_else(|| panic!("{lang} resolution failed for {src:?}")))
}

fn export_names(refs: &FileResolvedRefs) -> Vec<&str> {
    let mut names: Vec<&str> = refs.exports.iter().map(|export| export.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn unbound_paths(refs: &FileResolvedRefs) -> Vec<String> {
    refs.unbound
        .iter()
        .map(|reference| reference.qualified_name())
        .collect()
}

const DECLARATIONS: &str = "variable \"region\" {}\n\
    locals {\n  zone = \"a\"\n  tag  = \"b\"\n}\n\
    module \"net\" {\n  source = \"./net\"\n}\n\
    output \"id\" {\n  value = 1\n}\n\
    resource \"aws_vpc\" \"main\" {}\n\
    data \"aws_ami\" \"base\" {}\n\
    provider \"aws\" {}\n";

#[test]
fn every_declaration_of_a_terraform_file_is_an_export_named_by_its_address() {
    for lang in ["terraform", "hcl"] {
        let Some(refs) = facts(lang, DECLARATIONS) else {
            return;
        };
        assert_eq!(
            export_names(&refs),
            [
                "aws_vpc.main",
                "data.aws_ami.base",
                "local.tag",
                "local.zone",
                "module.net",
                "output.id",
                "var.region"
            ],
            "{lang}"
        );
    }
}

#[test]
fn an_export_is_anchored_on_the_definition_the_rules_bind_to() {
    let src = "variable \"x\" {}\noutput \"o\" {\n  value = var.x\n}\n";
    let Some(refs) = facts("terraform", src) else {
        return;
    };
    let declared = src.find("x\"").unwrap() as u32;
    assert_eq!(
        refs.exports
            .iter()
            .find(|export| export.name == "var.x")
            .map(|export| export.name_start),
        Some(declared)
    );
    assert!(
        refs.intra.iter().any(|edge| edge.def_start == declared),
        "the in-file use binds to the same byte: {:?}",
        refs.intra
    );
    assert!(refs.unbound.is_empty(), "a reference bound in the file is not unbound");
}

#[test]
fn a_reference_with_no_declaration_in_the_file_is_unbound_with_its_address() {
    let src = "resource \"aws_vpc\" \"main\" {\n  a = var.cidr\n  b = local.tags\n  c = aws_subnet.private.id\n  \
               d = data.aws_ami.base.id\n  e = module.net.vpc_id\n  f = aws_vpc.main.id\n}\n";
    let Some(refs) = facts("terraform", src) else {
        return;
    };
    assert_eq!(
        unbound_paths(&refs),
        [
            "var.cidr",
            "local.tags",
            "aws_subnet.private",
            "data.aws_ami.base",
            "module.net",
            "module.net.vpc_id"
        ]
    );
    let output = refs.unbound.last().unwrap();
    assert_eq!(&src[output.start as usize..output.end as usize], "vpc_id");
}

#[test]
fn a_module_output_is_unbound_even_when_the_module_block_is_in_the_file() {
    let src = "module \"net\" {\n  source = \"./net\"\n}\noutput \"o\" {\n  value = module.net.vpc_id\n}\n";
    let Some(refs) = facts("terraform", src) else {
        return;
    };
    assert_eq!(unbound_paths(&refs), ["module.net.vpc_id"]);
}

#[test]
fn iterators_and_built_in_roots_are_not_unbound_references() {
    let src = "resource \"aws_instance\" \"a\" {\n  for_each = var.items\n  x = each.value\n  y = self.id\n  \
               z = [for s in var.items : s.id]\n  w = path.module\n  c = count.index\n  t = terraform.workspace\n}\n";
    let Some(refs) = facts("terraform", src) else {
        return;
    };
    assert_eq!(unbound_paths(&refs), ["var.items", "var.items"]);
}

#[test]
fn a_file_past_the_bound_keeps_the_first_references_and_is_marked_incomplete() {
    let mut src = String::from("output \"o\" {\n  value = [\n");
    for index in 0..MAX_UNBOUND_PER_FILE + 5 {
        src.push_str(&format!("    var.v{index},\n"));
    }
    src.push_str("  ]\n}\n");
    let Some(refs) = facts("terraform", &src) else {
        return;
    };
    assert_eq!(refs.unbound.len(), MAX_UNBOUND_PER_FILE);
    assert_eq!(refs.degraded_reason, Some(DegradedReason::NodeCap));
    assert_eq!(refs.unbound[0].qualified_name(), "var.v0");
}

#[test]
fn a_file_under_the_bound_is_not_degraded() {
    let Some(refs) = facts("terraform", "output \"o\" {\n  value = var.a\n}\n") else {
        return;
    };
    assert_eq!((refs.unbound.len(), refs.degraded_reason), (1, None));
}

#[test]
fn a_language_without_a_reader_records_no_unbound_references() {
    let Some(refs) = facts("python", "def f():\n    return missing\n") else {
        return;
    };
    assert!(refs.unbound.is_empty());
}
