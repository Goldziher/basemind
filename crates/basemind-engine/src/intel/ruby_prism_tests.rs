use std::path::Path;

use super::*;
use crate::intel::resolve::resolve_file;

fn offset(source: &str, needle: &str) -> u32 {
    u32::try_from(
        source
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} is not in the source")),
    )
    .unwrap()
}

fn export_names(refs: &FileResolvedRefs) -> Vec<&str> {
    refs.exports.iter().map(|export| export.name.as_str()).collect()
}

fn imports_at(refs: &FileResolvedRefs, start: u32) -> Vec<(&str, Option<&str>)> {
    refs.imports
        .iter()
        .filter(|import| import.local_start == start)
        .map(|import| (import.specifier.as_str(), import.imported.as_deref()))
        .collect()
}

#[test]
fn definitions_are_exports_keyed_by_their_fully_qualified_name() {
    let source = "module Billing\n  RATE = 2\n  class Invoice\n    def total; end\n    def self.build; end\n    attr_reader :id\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(
        export_names(&refs),
        [
            "Billing",
            "Billing::RATE",
            "Billing::Invoice",
            "Billing::Invoice#total",
            "Billing::Invoice.build",
            "Billing::Invoice#id",
        ]
    );
    assert_eq!(refs.exports[0].name_start, offset(source, "Billing"));
    assert_eq!(refs.engine, Some(ResolveEngine::Prism));
}

#[test]
fn a_compact_class_path_nests_under_the_enclosing_module() {
    let source = "module App\n  class Billing::Plan\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(export_names(&refs), ["App", "App::Billing::Plan"]);
}

#[test]
fn an_absolute_class_path_ignores_the_enclosing_module() {
    let source = "module App\n  class ::Plan\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(export_names(&refs), ["App", "Plan"]);
}

#[test]
fn a_class_reopened_in_the_file_is_exported_once_and_binds_to_its_first_definition() {
    let source = "class Account\nend\nclass Account\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(export_names(&refs), ["Account"]);
    let second = u32::try_from(source.rfind("Account").unwrap()).unwrap();
    assert_eq!(
        refs.intra,
        [ResolvedEdge {
            use_start: second,
            use_end: second + 7,
            def_start: 6,
            def_end: 13,
        }]
    );
}

#[test]
fn a_class_definition_is_also_an_import_of_its_own_name_for_the_join_across_files() {
    let source = "module App\n  class Job\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(
        imports_at(&refs, offset(source, "Job")),
        [("App::Job", Some("App::Job"))]
    );
}

#[test]
fn an_unknown_constant_imports_each_lexical_candidate_innermost_first() {
    let source = "module App\n  class Job\n    def run\n      Mailer.deliver\n    end\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    let specifiers: Vec<&str> = imports_at(&refs, offset(source, "Mailer"))
        .into_iter()
        .map(|(specifier, _)| specifier)
        .collect();
    assert_eq!(specifiers, ["App::Job::Mailer", "App::Mailer", "Mailer"]);
}

#[test]
fn a_scoped_constant_imports_its_prefix_and_its_full_path() {
    let source = "x = Billing::Invoice\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(
        imports_at(&refs, offset(source, "Billing")),
        [("Billing", Some("Billing"))]
    );
    assert_eq!(
        imports_at(&refs, offset(source, "Invoice")),
        [("Billing::Invoice", Some("Billing::Invoice"))]
    );
}

#[test]
fn a_core_constant_the_file_does_not_define_is_not_an_import() {
    let source = "class A\n  def f\n    Hash.new\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert!(imports_at(&refs, offset(source, "Hash")).is_empty());
}

#[test]
fn a_core_constant_the_file_defines_binds_to_the_definition() {
    let source = "class Hash\nend\nHash.new\n";
    let refs = resolve(source.as_bytes()).unwrap();
    let used = u32::try_from(source.rfind("Hash").unwrap()).unwrap();
    assert!(
        refs.intra
            .iter()
            .any(|edge| edge.use_start == used && edge.def_start == 6)
    );
}

#[test]
fn a_call_on_a_class_with_an_external_superclass_imports_the_method_of_both() {
    let source = "class Child < Base\n  def run\n    setup\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert_eq!(
        imports_at(&refs, offset(source, "setup")),
        [("Child", Some("Child#setup")), ("Base", Some("Base#setup"))]
    );
}

#[test]
fn a_call_a_file_binds_in_the_file_has_no_import() {
    let source = "class Child < Base\n  def run\n    setup\n  end\n  def setup; end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    let call = offset(source, "setup\n  end");
    assert!(imports_at(&refs, call).is_empty());
    assert!(refs.intra.iter().any(|edge| edge.use_start == call));
}

#[test]
fn kernel_calls_are_not_method_lookups() {
    let source = "class A < Base\n  def run\n    puts 1\n    raise 'x'\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    assert!(imports_at(&refs, offset(source, "puts")).is_empty());
    assert!(imports_at(&refs, offset(source, "raise")).is_empty());
}

#[test]
fn a_mixin_the_file_does_not_define_is_searched_for_the_method_through_an_import() {
    let source = "class A\n  include Helpers\n  def run\n    format_name\n  end\nend\n";
    let refs = resolve(source.as_bytes()).unwrap();
    let specifiers = imports_at(&refs, offset(source, "format_name"));
    assert_eq!(
        specifiers,
        [
            ("A", Some("A#format_name")),
            ("A::Helpers", Some("A::Helpers#format_name")),
            ("Helpers", Some("Helpers#format_name")),
        ]
    );
}

#[test]
fn a_file_prism_rejects_degrades_to_the_tree_sitter_facts() {
    let source = b"def run(\n";
    assert_eq!(resolve(source).unwrap_err(), DegradedReason::Error);
    let refs = resolve_file("ruby", Path::new("bad.rb"), source, true);
    assert_eq!(refs.degraded_reason, Some(DegradedReason::Error));
    assert_ne!(refs.engine, Some(ResolveEngine::Prism));
}

#[test]
fn a_non_utf8_file_is_reported_as_such() {
    assert_eq!(resolve(b"x = '\xff'\n").unwrap_err(), DegradedReason::NonUtf8);
}

#[test]
fn resolve_file_uses_prism_only_when_precise_resolution_is_on() {
    let source = b"class A\nend\nA.new\n";
    let precise = resolve_file("ruby", Path::new("a.rb"), source, true);
    assert_eq!(
        (precise.engine, precise.degraded_reason),
        (Some(ResolveEngine::Prism), None)
    );
    let coarse = resolve_file("ruby", Path::new("a.rb"), source, false);
    assert_ne!(coarse.engine, Some(ResolveEngine::Prism));
}

#[test]
fn the_cache_stamp_follows_the_engine_choice() {
    assert_ne!(stamp_for(true), 0);
    assert_eq!(stamp_for(false), 0);
}
