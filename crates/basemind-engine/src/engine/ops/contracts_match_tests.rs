//! The contract matching over plain facts: stub constructors, method names, links, ambiguity and the
//! two kinds of orphan.

use super::*;

fn site(path: &str, line: u32) -> ContractSite {
    ContractSite {
        path: RelPath::from(path),
        line,
    }
}

fn provider(package: &str, service: &str, method: &str, path: &str, line: u32) -> Provider {
    Provider {
        id: format!("grpc::{package}.{service}/{method}"),
        service: service.to_string(),
        method: method.to_string(),
        site: site(path, line),
    }
}

fn call(callee: &str, line: u32) -> CallRef {
    CallRef {
        callee: callee.to_string(),
        start_byte: 0,
        line,
        column: 0,
    }
}

fn file(path: &str, language: &str, grpc_import: bool, calls: &[(&str, u32)]) -> ConsumerFile {
    ConsumerFile {
        path: RelPath::from(path),
        language: language.to_string(),
        grpc_import,
        calls: calls.iter().map(|(callee, line)| call(callee, *line)).collect(),
        text_stubs: Vec::new(),
    }
}

fn billing() -> Vec<Provider> {
    vec![
        provider("acme.billing.v1", "Billing", "Create", "billing.proto", 4),
        provider("acme.billing.v1", "Billing", "Watch", "billing.proto", 5),
    ]
}

#[test]
fn stub_constructors_follow_each_language_convention() {
    let cases = [
        ("go", "NewBillingClient", Some("Billing")),
        ("go", "BillingClient", None),
        ("go", "NewClient", None),
        ("python", "BillingStub", Some("Billing")),
        ("python", "BillingClient", None),
        ("typescript", "BillingClient", Some("Billing")),
        ("tsx", "BillingStub", Some("Billing")),
        ("javascript", "BillingClient", Some("Billing")),
        ("javascript", "Client", None),
        ("typescript", "billingClient", None),
        ("rust", "BillingClient", None),
    ];
    for (language, callee, want) in cases {
        assert_eq!(stub_service(language, callee), want, "{language} {callee}");
    }
}

#[test]
fn method_names_match_exactly_or_by_a_lowered_first_letter() {
    assert!(same_method("Create", "Create"));
    assert!(same_method("Create", "create"));
    assert!(!same_method("Create", "CREATE"));
    assert!(!same_method("Create", "Created"));
    assert!(!same_method("Create", ""));
    assert!(!same_method("create", "Create"));
}

#[test]
fn generated_code_is_recognised_by_suffix() {
    for path in ["gen/billing_grpc.pb.go", "gen/billing_pb2_grpc.py", "web/billing_pb.ts"] {
        assert!(is_generated(path), "{path}");
    }
    for path in ["cmd/main.go", "app/client.py", "src/billing.ts"] {
        assert!(!is_generated(path), "{path}");
    }
}

#[test]
fn a_call_in_a_file_with_the_stub_links_to_its_rpc() {
    let files = [file(
        "cmd/main.go",
        "go",
        true,
        &[("NewBillingClient", 10), ("Create", 12), ("Create", 30)],
    )];
    let linked = link(&billing(), &files);
    assert_eq!(linked.links.len(), 1);
    assert_eq!(linked.links[0].id, "grpc::acme.billing.v1.Billing/Create");
    assert_eq!(linked.links[0].provider, site("billing.proto", 4));
    assert_eq!(
        linked.links[0].consumers,
        vec![site("cmd/main.go", 12), site("cmd/main.go", 30)]
    );
    assert!(linked.ambiguous.is_empty());
    assert!(linked.orphan_consumers.is_empty());
}

#[test]
fn a_call_without_a_stub_in_its_file_links_to_nothing() {
    let files = [file("cmd/main.go", "go", true, &[("Create", 12)])];
    let linked = link(&billing(), &files);
    assert!(linked.links.is_empty());
    assert_eq!(linked.orphan_providers.len(), 2);
}

#[test]
fn a_provider_no_call_reaches_is_an_orphan_with_its_stub_files() {
    let files = [file(
        "app/client.py",
        "python",
        true,
        &[("BillingStub", 3), ("Create", 4)],
    )];
    let linked = link(&billing(), &files);
    assert_eq!(linked.orphan_providers.len(), 1);
    let orphan = &linked.orphan_providers[0];
    assert_eq!(orphan.id, "grpc::acme.billing.v1.Billing/Watch");
    assert_eq!(orphan.provider, site("billing.proto", 5));
    assert_eq!(orphan.stub_files, vec![RelPath::from("app/client.py")]);
}

#[test]
fn a_javascript_stub_calls_a_method_by_its_lowered_name() {
    let files = [file(
        "web/app.ts",
        "typescript",
        true,
        &[("BillingClient", 2), ("create", 5)],
    )];
    let linked = link(&billing(), &files);
    assert_eq!(linked.links.len(), 1);
    assert_eq!(linked.links[0].consumers, vec![site("web/app.ts", 5)]);
}

#[test]
fn a_stub_of_an_undeclared_service_is_an_orphan_consumer_only_with_a_grpc_import() {
    let files = [
        file("a/with.go", "go", true, &[("NewOrdersClient", 7)]),
        file("a/without.go", "go", false, &[("NewRedisClient", 8)]),
    ];
    let linked = link(&billing(), &files);
    assert_eq!(
        linked.orphan_consumers,
        vec![OrphanConsumer {
            service: "Orders".to_string(),
            evidence: site("a/with.go", 7),
        }]
    );
}

#[test]
fn services_of_one_name_in_two_packages_make_a_call_ambiguous_and_never_pick() {
    let providers = vec![
        provider("acme.v1", "Billing", "Create", "v1/billing.proto", 4),
        provider("acme.v2", "Billing", "Create", "v2/billing.proto", 4),
    ];
    let files = [file(
        "cmd/main.go",
        "go",
        true,
        &[("NewBillingClient", 1), ("Create", 2)],
    )];
    let linked = link(&providers, &files);
    assert!(linked.links.is_empty());
    assert!(linked.orphan_providers.is_empty(), "both candidates are reached");
    assert_eq!(linked.ambiguous.len(), 1);
    let ambiguous = &linked.ambiguous[0];
    assert_eq!(ambiguous.consumer, site("cmd/main.go", 2));
    assert_eq!(ambiguous.method, "Create");
    let ids: Vec<&str> = ambiguous.candidates.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["grpc::acme.v1.Billing/Create", "grpc::acme.v2.Billing/Create"]);
}

#[test]
fn two_stubs_in_one_file_sharing_a_method_name_make_the_call_ambiguous() {
    let providers = vec![
        provider("acme.v1", "Billing", "Create", "billing.proto", 4),
        provider("acme.v1", "Orders", "Create", "orders.proto", 4),
    ];
    let files = [file(
        "cmd/main.go",
        "go",
        true,
        &[("NewBillingClient", 1), ("NewOrdersClient", 2), ("Create", 3)],
    )];
    let linked = link(&providers, &files);
    assert_eq!(linked.ambiguous.len(), 1);
    assert_eq!(linked.ambiguous[0].candidates.len(), 2);
}

#[test]
fn one_id_declared_in_two_files_is_linked_in_both_and_not_ambiguous() {
    let providers = vec![
        provider("acme.v1", "Billing", "Create", "a/billing.proto", 4),
        provider("acme.v1", "Billing", "Create", "b/billing.proto", 4),
    ];
    let files = [file(
        "cmd/main.go",
        "go",
        true,
        &[("NewBillingClient", 1), ("Create", 2)],
    )];
    let linked = link(&providers, &files);
    assert!(linked.ambiguous.is_empty());
    assert_eq!(linked.links.len(), 2);
}

#[test]
fn a_proto_with_no_package_has_an_unqualified_id() {
    let providers = vec![Provider {
        id: "grpc::Billing/Create".to_string(),
        service: "Billing".to_string(),
        method: "Create".to_string(),
        site: site("billing.proto", 3),
    }];
    let files = [file(
        "cmd/main.go",
        "go",
        true,
        &[("NewBillingClient", 1), ("Create", 2)],
    )];
    assert_eq!(link(&providers, &files).links[0].id, "grpc::Billing/Create");
}

#[test]
fn a_rpc_is_called_by_its_name_its_lower_camel_name_or_its_snake_case_name() {
    for callee in ["CreateInvoice", "createInvoice", "create_invoice"] {
        assert!(calls_method("CreateInvoice", callee), "{callee}");
    }
    for callee in ["createinvoice", "create_Invoice", "VoidInvoice", "create_invoices"] {
        assert!(!calls_method("CreateInvoice", callee), "{callee}");
    }
}

#[test]
fn java_and_rust_stubs_read_from_the_text_link_their_calls() {
    let mut java = file("svc/Client.java", "java", true, &[("create", 12)]);
    java.text_stubs = vec![("Billing".to_string(), 8)];
    let mut rust = file("svc/client.rs", "rust", true, &[("watch", 20)]);
    rust.text_stubs = vec![("Billing".to_string(), 15)];
    let linked = link(&billing(), &[java, rust]);
    assert_eq!(linked.links.len(), 2);
    assert!(linked.orphan_consumers.is_empty());
}
