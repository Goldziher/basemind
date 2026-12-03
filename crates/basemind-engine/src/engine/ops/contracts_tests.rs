//! `code_contracts` over a scanned repository: proto providers read from outlines, Go, Python and
//! TypeScript consumers read from call rows, orphans of both kinds, ambiguity, scope and limits.

use std::sync::Arc;

use super::*;

const BILLING_PROTO: &str = "syntax = \"proto3\";
package acme.billing.v1;
message Invoice { string id = 1; }
service Billing {
  rpc Create(Invoice) returns (Invoice);
  rpc Void(Invoice) returns (Invoice);
  rpc Audit(Invoice) returns (Invoice);
}
";

const ORDERS_PROTO: &str = "syntax = \"proto3\";
package acme.orders.v1;
message Order { string id = 1; }
service Orders {
  rpc Place(Order) returns (Order);
}
";

const BILLING_V2_PROTO: &str = "syntax = \"proto3\";
package acme.billing.v2;
message Invoice { string id = 1; }
service Billing {
  rpc Create(Invoice) returns (Invoice);
}
";

const GO_CLIENT: &str = "package main

import (
	\"google.golang.org/grpc\"
	pb \"example.com/gen/billing\"
)

func run(cc *grpc.ClientConn) {
	client := pb.NewBillingClient(cc)
	client.Void(ctx, req)
	other := pb.NewLedgerClient(cc)
	other.Post(ctx, req)
}
";

const PY_CLIENT: &str = "import grpc
import billing_pb2_grpc

def run(channel):
    stub = billing_pb2_grpc.BillingStub(channel)
    stub.Create(request)
";

const TS_CLIENT: &str = "import { OrdersClient } from \"./orders_grpc_pb\";
import * as grpc from \"@grpc/grpc-js\";

const client = new OrdersClient(\"host\", grpc.credentials.createInsecure());
client.place(order, () => {});
";

const NOT_GRPC: &str = "package main

func run() {
	cache := NewRedisClient()
	cache.Get(key)
}
";

fn write(root: &std::path::Path, rel: &str, body: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, body).expect("write");
}

fn scanned_workspace(root: &std::path::Path) -> Workspace {
    crate::store::init_isolated_cache();
    let store = crate::store::Store::open(root, crate::store::VIEW_WORKING).expect("store");
    let ws = Workspace::new(
        store,
        root.to_path_buf(),
        Arc::new(crate::config::Config::with_defaults()),
        None,
        Arc::new(crate::git_cache::GitCache::open(root, 1, false).expect("git cache")),
        None,
        crate::engine::workspace::OpenOptions {
            background: false,
            read_only: false,
            forwards_writes: false,
            lazy_cache: false,
            history_sync: None,
            #[cfg(feature = "memory")]
            memory_owner: |_| "owner".to_string(),
        },
    );
    ws.rescan(None, crate::scanner::EmbedMode::Deferred, false)
        .expect("scan");
    ws
}

fn fixture(extra: &[(&str, &str)]) -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    write(root, "proto/billing.proto", BILLING_PROTO);
    write(root, "proto/orders.proto", ORDERS_PROTO);
    write(root, "cmd/main.go", GO_CLIENT);
    write(root, "app/client.py", PY_CLIENT);
    write(root, "web/client.ts", TS_CLIENT);
    write(root, "cache/main.go", NOT_GRPC);
    write(
        root,
        "gen/billing_pb2_grpc.py",
        "class BillingStub:\n    def Audit(self): pass\n",
    );
    for (rel, body) in extra {
        write(root, rel, body);
    }
    write(root, "basemind.toml", "");
    let ws = scanned_workspace(root);
    (dir, ws)
}

fn report(ws: &Workspace, check: bool) -> ContractsResponse {
    ws.code_contracts(ContractsParams {
        check: Some(check),
        ..ContractsParams::default()
    })
    .expect("contracts")
}

fn link_ids(report: &ContractsResponse) -> Vec<&str> {
    report
        .links
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|link| link.id.as_str())
        .collect()
}

#[test]
fn providers_are_the_rpcs_of_every_proto_service_under_a_canonical_id() {
    let (_dir, ws) = fixture(&[]);
    let report = report(&ws, false);
    assert_eq!(report.counts.providers, 4);
    assert_eq!(
        link_ids(&report),
        [
            "grpc::acme.billing.v1.Billing/Create",
            "grpc::acme.billing.v1.Billing/Void",
            "grpc::acme.orders.v1.Orders/Place",
        ]
    );
}

#[test]
fn consumers_in_go_python_and_typescript_link_with_their_evidence() {
    let (_dir, ws) = fixture(&[]);
    let report = report(&ws, false);
    let links = report.links.expect("links");
    let by_id = |id: &str| links.iter().find(|link| link.id == id).expect(id);
    let void = by_id("grpc::acme.billing.v1.Billing/Void");
    assert_eq!(void.provider.path, RelPath::from("proto/billing.proto"));
    assert_eq!(void.provider.line, 6);
    assert_eq!(void.consumers.len(), 1);
    assert_eq!(void.consumers[0].path, RelPath::from("cmd/main.go"));
    assert_eq!(void.consumers[0].line, 10);
    assert_eq!(
        by_id("grpc::acme.billing.v1.Billing/Create").consumers[0].path,
        RelPath::from("app/client.py")
    );
    assert_eq!(
        by_id("grpc::acme.orders.v1.Orders/Place").consumers[0].path,
        RelPath::from("web/client.ts")
    );
}

#[test]
fn a_provider_no_client_calls_is_an_orphan_and_generated_stubs_do_not_count() {
    let (_dir, ws) = fixture(&[]);
    let report = report(&ws, true);
    assert_eq!(report.orphan_providers.len(), 1);
    let orphan = &report.orphan_providers[0];
    assert_eq!(orphan.id, "grpc::acme.billing.v1.Billing/Audit");
    assert_eq!(orphan.provider.path, RelPath::from("proto/billing.proto"));
    assert_eq!(
        orphan.stub_files,
        vec![RelPath::from("app/client.py"), RelPath::from("cmd/main.go")]
    );
}

#[test]
fn a_stub_of_an_undeclared_service_is_an_orphan_consumer_but_a_plain_client_is_not() {
    let (_dir, ws) = fixture(&[]);
    let report = report(&ws, true);
    assert_eq!(report.orphan_consumers.len(), 1);
    assert_eq!(report.orphan_consumers[0].service, "Ledger");
    assert_eq!(report.orphan_consumers[0].evidence.path, RelPath::from("cmd/main.go"));
    assert_eq!(report.orphan_consumers[0].evidence.line, 11);
}

#[test]
fn check_leaves_the_matched_links_out_and_the_counts_hold() {
    let (_dir, ws) = fixture(&[]);
    let checked = report(&ws, true);
    assert!(checked.links.is_none());
    assert_eq!(checked.counts, report(&ws, false).counts);
    assert_eq!(checked.counts.linked, 3);
}

#[test]
fn one_service_name_in_two_packages_is_ambiguous_for_a_call_both_declare() {
    let (_dir, ws) = fixture(&[("proto/billing_v2.proto", BILLING_V2_PROTO)]);
    let report = report(&ws, true);
    assert_eq!(report.ambiguous.len(), 1);
    let ambiguous = &report.ambiguous[0];
    assert_eq!(ambiguous.consumer.path, RelPath::from("app/client.py"));
    assert_eq!(ambiguous.method, "Create");
    let ids: Vec<&str> = ambiguous.candidates.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "grpc::acme.billing.v1.Billing/Create",
            "grpc::acme.billing.v2.Billing/Create"
        ]
    );
    assert!(
        report
            .orphan_providers
            .iter()
            .all(|orphan| !orphan.id.ends_with("/Create")),
        "an ambiguous call still reaches both"
    );
}

#[test]
fn path_scopes_the_findings_and_limit_cuts_each_list() {
    let (_dir, ws) = fixture(&[]);
    let scoped = ws
        .code_contracts(ContractsParams {
            check: Some(true),
            path: Some("cmd/".to_string()),
            ..ContractsParams::default()
        })
        .expect("scoped");
    assert!(scoped.orphan_providers.is_empty());
    assert_eq!(scoped.orphan_consumers.len(), 1);

    let cut = ws
        .code_contracts(ContractsParams {
            limit: Some(1),
            ..ContractsParams::default()
        })
        .expect("cut");
    assert_eq!(cut.links.expect("links").len(), 1);
    assert_eq!(cut.omitted.get("links"), Some(&2));
}

#[test]
fn a_limit_out_of_range_is_refused() {
    let (_dir, ws) = fixture(&[]);
    for limit in [0, LIMIT_MAX + 1] {
        let refused = ws.code_contracts(ContractsParams {
            limit: Some(limit),
            ..ContractsParams::default()
        });
        assert!(refused.is_err(), "limit {limit}");
    }
}

#[test]
fn a_repository_without_proto_files_has_no_providers() {
    let dir = tempfile::tempdir().expect("tempdir");
    write(dir.path(), "cmd/main.go", GO_CLIENT);
    write(dir.path(), "basemind.toml", "");
    let ws = scanned_workspace(dir.path());
    let report = report(&ws, true);
    assert_eq!(report.counts.providers, 0);
    assert!(report.orphan_providers.is_empty());
    assert_eq!(report.orphan_consumers.len(), 2);
}
