use std::path::Path;

use super::*;
use crate::intel::resolver::SpecifierResolver;

fn import(constant: &str) -> ImportEdge {
    ImportEdge {
        local: constant.to_string(),
        specifier: constant.to_string(),
        imported: Some(constant.to_string()),
        is_type: false,
        local_start: 0,
        module_only: false,
    }
}

fn write(root: &Path, rel: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "").unwrap();
}

fn resolver() -> RubyResolver {
    RubyResolver::with_roots(vec!["app/models".to_string(), "lib".to_string()])
}

fn resolve(root: &Path, importer: &str, constant: &str) -> (Option<String>, ProbeSet) {
    let mut probes = ProbeSet::default();
    let hit = resolver()
        .resolve(root, importer, &import(constant), &mut probes)
        .map(|rel| rel.as_str().unwrap().to_string());
    (hit, probes)
}

#[test]
fn a_nested_constant_resolves_to_its_file_under_the_first_root_that_has_it() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "lib/billing/invoice.rb");
    write(dir.path(), "app/models/billing/invoice.rb");
    let (hit, probes) = resolve(dir.path(), "app/controllers/invoices_controller.rb", "Billing::Invoice");
    assert_eq!(hit.as_deref(), Some("app/models/billing/invoice.rb"));
    assert!(probes.contains("app/models/billing/invoice.rb"));
}

#[test]
fn an_acronym_constant_resolves_through_its_underscored_file() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "lib/html_parser/node.rb");
    let (hit, _) = resolve(dir.path(), "app/models/page.rb", "HTMLParser::Node");
    assert_eq!(hit.as_deref(), Some("lib/html_parser/node.rb"));
}

#[test]
fn an_acronym_override_spelling_resolves_through_its_lowercase_file() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "lib/oauth/client.rb");
    let (hit, _) = resolve(dir.path(), "app/models/page.rb", "OAuth::Client");
    assert_eq!(hit.as_deref(), Some("lib/oauth/client.rb"));
}

#[test]
fn a_constant_nested_in_its_namespace_file_resolves_to_that_file() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "app/models/billing.rb");
    let (hit, probes) = resolve(dir.path(), "app/models/order.rb", "Billing::Plan");
    assert_eq!(hit.as_deref(), Some("app/models/billing.rb"));
    assert!(
        probes.contains("app/models/billing/plan.rb"),
        "the full path is probed first"
    );
}

#[test]
fn a_gem_constant_resolves_to_none_and_its_probes_are_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let (hit, probes) = resolve(dir.path(), "app/models/order.rb", "ActiveRecord::Base");
    assert_eq!(hit, None);
    assert!(probes.contains("app/models/active_record/base.rb"));
}

#[test]
fn a_constant_defined_by_the_importer_itself_resolves_to_none() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "app/models/order.rb");
    let (hit, _) = resolve(dir.path(), "app/models/order.rb", "Order");
    assert_eq!(hit, None);
}

#[test]
fn a_leading_double_colon_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "lib/shapes.rb");
    let (hit, _) = resolve(dir.path(), "app/models/order.rb", "::Shapes");
    assert_eq!(hit.as_deref(), Some("lib/shapes.rb"));
}

#[test]
fn the_specifier_resolver_selects_the_ruby_resolver_for_ruby() {
    assert!(SpecifierResolver::supports("ruby"));
    assert!(matches!(
        SpecifierResolver::for_language("ruby"),
        Some(SpecifierResolver::Ruby(_))
    ));
}
