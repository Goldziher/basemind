use super::*;

fn last(symbol: &str) -> Option<(String, DescriptorKind)> {
    last_descriptor(symbol)
}

#[test]
fn a_type_a_term_and_a_method_name_their_last_descriptor() {
    assert_eq!(
        last("scip-go gomod example.com/m v1 pkg/Foo#"),
        Some(("Foo".to_string(), DescriptorKind::Type))
    );
    assert_eq!(
        last("scip-go gomod example.com/m v1 pkg/Foo#bar."),
        Some(("bar".to_string(), DescriptorKind::Term))
    );
    assert_eq!(
        last("scip-java maven g v1 com/acme/Foo#run(+1)."),
        Some(("run".to_string(), DescriptorKind::Method))
    );
}

#[test]
fn parameters_type_parameters_macros_and_meta_parse() {
    assert_eq!(
        last("scip-x m p v f().(arg)"),
        Some(("arg".to_string(), DescriptorKind::Parameter))
    );
    assert_eq!(
        last("scip-x m p v Foo#[T]"),
        Some(("T".to_string(), DescriptorKind::TypeParameter))
    );
    assert_eq!(last("scip-x m p v m!"), Some(("m".to_string(), DescriptorKind::Macro)));
    assert_eq!(
        last("scip-x m p v Foo#x:"),
        Some(("x".to_string(), DescriptorKind::Meta))
    );
}

#[test]
fn a_backtick_quoted_name_keeps_its_spaces_and_a_doubled_backtick() {
    assert_eq!(
        last("scip-x m p v `a b`#"),
        Some(("a b".to_string(), DescriptorKind::Type))
    );
    assert_eq!(
        last("scip-x m p v `a``b`."),
        Some(("a`b".to_string(), DescriptorKind::Term))
    );
}

#[test]
fn doubled_spaces_in_the_header_do_not_split_fields() {
    assert_eq!(
        last("scip-x m my  pkg v1 Foo#"),
        Some(("Foo".to_string(), DescriptorKind::Type))
    );
}

#[test]
fn locals_and_malformed_symbols_have_no_descriptor() {
    assert!(is_local("local 12"));
    assert_eq!(last("local 12"), None);
    assert_eq!(last(""), None);
    assert_eq!(last("scip-x m p v"), None);
    assert_eq!(last("scip-x m p v Foo"), None);
    assert_eq!(last("scip-x m p v `open#"), None);
    assert_eq!(last("scip-x m p v f(a"), None);
}

#[test]
fn only_spelled_descriptors_are_checkable_in_source() {
    assert!(DescriptorKind::Type.is_spelled_in_source());
    assert!(DescriptorKind::Method.is_spelled_in_source());
    assert!(!DescriptorKind::Namespace.is_spelled_in_source());
    assert!(!DescriptorKind::Meta.is_spelled_in_source());
}
