//! The declarations, imports and unbound references a Go file records.

use super::tests::grammar_unavailable;
use super::*;

fn facts(src: &str) -> Option<FileResolvedRefs> {
    if grammar_unavailable("go") {
        return None;
    }
    Some(resolve_stackgraph("go", src.as_bytes()).unwrap_or_else(|| panic!("go resolution failed for {src:?}")))
}

fn export_names(refs: &FileResolvedRefs) -> Vec<&str> {
    let mut names: Vec<&str> = refs.exports.iter().map(|export| export.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn unbound_names(refs: &FileResolvedRefs) -> Vec<String> {
    refs.unbound
        .iter()
        .map(|reference| reference.qualified_name())
        .collect()
}

#[test]
fn every_top_level_declaration_is_an_export_and_a_method_is_named_by_its_type() {
    let src = "package p\n\n\
        func Run() {}\n\
        func init() {}\n\
        type Store struct{}\n\
        type (\n\tAlias = Store\n\tKind int\n)\n\
        func (s Store) Get() {}\n\
        func (s *Store) Put() {}\n\
        func (b Box[T]) Open() {}\n\
        func (b *Box[T]) Close() {}\n\
        var limit, _ = 1, 2\n\
        var (\n\tfirst int\n\tsecond = 3\n)\n\
        const Max = 4\n\
        func local() { type inner int; var hidden int; _ = hidden }\n";
    let Some(refs) = facts(src) else { return };
    assert_eq!(
        export_names(&refs),
        [
            "Alias",
            "Box.Close",
            "Box.Open",
            "Kind",
            "Max",
            "Run",
            "Store",
            "Store.Get",
            "Store.Put",
            "first",
            "limit",
            "local",
            "second"
        ]
    );
}

#[test]
fn an_export_is_anchored_on_the_definition_the_rules_bind_to() {
    let Some(refs) = facts("package p\n\nfunc f() {}\n\nfunc g() { f() }\n") else {
        return;
    };
    let f = refs.exports.iter().find(|export| export.name == "f").unwrap();
    assert_eq!(refs.intra.len(), 1);
    assert_eq!(refs.intra[0].def_start, f.name_start);
}

#[test]
fn the_package_clause_is_recorded() {
    for (src, package) in [("package p\n", "p"), ("package p_test\n\nfunc F() {}\n", "p_test")] {
        let Some(refs) = facts(src) else { return };
        assert_eq!(refs.package, package, "{src:?}");
    }
}

#[test]
fn an_import_binds_its_alias_or_the_package_name_of_its_path() {
    let src = "package p\n\nimport (\n\t\"fmt\"\n\tbb \"x/b\"\n\t. \"x/dot\"\n\t_ \"embed\"\n\t\"github.com/acme/widget/v2\"\n\t\"gopkg.in/yaml.v3\"\n)\n";
    let Some(refs) = facts(src) else { return };
    let seen: Vec<(&str, &str, bool)> = refs
        .imports
        .iter()
        .map(|import| (import.local.as_str(), import.specifier.as_str(), import.module_only))
        .collect();
    assert_eq!(
        seen,
        [
            ("fmt", "fmt", false),
            ("bb", "x/b", false),
            ("", "x/dot", true),
            ("", "embed", true),
            ("widget", "github.com/acme/widget/v2", false),
            ("yaml", "gopkg.in/yaml.v3", false),
        ]
    );
}

#[test]
fn names_no_rule_binds_are_unbound_and_a_qualified_name_goes_through_its_import() {
    let src = "package p\n\nimport \"fmt\"\nimport bb \"x/b\"\n\n\
        func run(s T) {\n\
        \thelper()\n\
        \tfmt.Println(bb.New(), T.Get(s), nil, len(\"x\"))\n\
        \tv := Config{Name: \"n\"}\n\
        \t_ = v\n\
        }\n";
    let Some(refs) = facts(src) else { return };
    assert_eq!(
        unbound_names(&refs),
        ["T", "helper", "fmt.Println", "bb.New", "T.Get", "T", "Config"]
    );
}

#[test]
fn a_struct_field_key_is_no_reference_and_a_map_key_is() {
    let Some(refs) = facts("package p\n\nvar m = map[string]int{key: val}\nvar s = S{Field: val2}\n") else {
        return;
    };
    assert_eq!(unbound_names(&refs), ["key", "val", "S", "val2"]);
}

#[test]
fn a_name_a_sibling_declares_is_unbound_where_the_file_declares_its_own() {
    let Some(refs) = facts("package p\n\nfunc a() { b(); c() }\n\nfunc c() {}\n") else {
        return;
    };
    assert_eq!(unbound_names(&refs), ["b"]);
}
