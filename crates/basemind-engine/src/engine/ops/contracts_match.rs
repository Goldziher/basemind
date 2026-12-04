//! The matching behind `basemind code contracts` (#685), over plain facts so it needs no index.
//!
//! A provider is an `rpc` of a `.proto` service, named `grpc::pkg.Svc/Method`. A consumer is a call
//! of that method name in a file that constructs a generated stub of the service
//! (`NewBillingClient` in Go, `BillingStub` in Python, `new BillingClient` in TypeScript and
//! JavaScript, `BillingGrpc.newBlockingStub` in Java, `BillingClient::new` in Rust). The stub and the call are paired by file, not by data flow: the index holds no
//! receiver types, so a method of another receiver with the same name in such a file is linked too.
//!
//! A call that reaches the methods of more than one distinct contract is ambiguous and is listed with
//! every candidate, never resolved to one. A stub of a service no indexed `.proto` file declares is an
//! orphan consumer only when its file also imports a gRPC module, since `NewRedisClient` is not a stub.

use ahash::AHashMap;

use crate::engine::refs::calls_scan::CallRef;
use crate::engine::types::contracts::{
    AmbiguousConsumer, ContractCandidate, ContractLink, ContractSite, OrphanConsumer, OrphanProvider,
};
use crate::extract::{FileMapL1, Symbol, SymbolKind};
use crate::path::RelPath;

/// The prefix of a contract id of a gRPC method.
const GRPC_SCHEME: &str = "grpc::";

/// Suffixes of generated gRPC code: the stubs and messages a `.proto` file generates are not clients.
const GENERATED_SUFFIXES: &[&str] = &[
    ".pb.go",
    "_pb2.py",
    "_pb2_grpc.py",
    "_pb2.pyi",
    "_pb.js",
    "_pb.d.ts",
    "_pb.ts",
    "_grpc_pb.js",
    "_grpc_pb.d.ts",
    ".pb.ts",
    "_connect.ts",
    "Grpc.java",
];

/// One `rpc` of an indexed `.proto` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Provider {
    /// `grpc::pkg.Svc/Method`, or `grpc::Svc/Method` in a file with no `package`.
    pub id: String,
    /// The service's own name, which a stub constructor spells.
    pub service: String,
    pub method: String,
    pub site: ContractSite,
}

/// A source file that constructs at least one stub, with what the matching reads of it.
#[derive(Debug, Clone)]
pub(super) struct ConsumerFile {
    pub path: RelPath,
    pub language: String,
    /// The file imports a module whose name holds `grpc`.
    pub grpc_import: bool,
    pub calls: Vec<CallRef>,
    /// Stub constructors read from the text, for a language whose call rows do not name the service
    /// (Java, Rust), as `(service, line)`.
    pub text_stubs: Vec<(String, u32)>,
}

/// What [`link`] found, each list in a stable order.
#[derive(Debug, Default)]
pub(super) struct Linked {
    pub links: Vec<ContractLink>,
    pub ambiguous: Vec<AmbiguousConsumer>,
    pub orphan_providers: Vec<OrphanProvider>,
    pub orphan_consumers: Vec<OrphanConsumer>,
}

/// A stub constructor in a file.
struct Stub<'a> {
    service: &'a str,
    line: u32,
}

/// Whether `path` is code a `.proto` file generates.
pub(super) fn is_generated(path: &str) -> bool {
    GENERATED_SUFFIXES.iter().any(|suffix| path.ends_with(suffix))
}

/// The service a stub constructor named `callee` builds in `language`, or `None` when `callee` is
/// no stub constructor there.
pub(super) fn stub_service<'a>(language: &str, callee: &'a str) -> Option<&'a str> {
    let service = match language {
        "go" => callee.strip_prefix("New")?.strip_suffix("Client")?,
        "python" => callee.strip_suffix("Stub")?,
        "typescript" | "tsx" | "javascript" => callee.strip_suffix("Client").or_else(|| callee.strip_suffix("Stub"))?,
        _ => return None,
    };
    service.starts_with(char::is_uppercase).then_some(service)
}

/// The `rpc`s of one `.proto` file's outline, each under the service holding it.
pub(super) fn providers_of(path: &RelPath, outline: &FileMapL1) -> Vec<Provider> {
    let headed = |symbol: &Symbol, kind: SymbolKind, head: &str| {
        symbol.kind == kind && symbol.signature.as_deref().is_some_and(|sig| sig.starts_with(head))
    };
    let package = outline
        .symbols
        .iter()
        .find(|symbol| headed(symbol, SymbolKind::Namespace, "package "))
        .map(|symbol| symbol.name.as_str());
    let services: Vec<&Symbol> = outline
        .symbols
        .iter()
        .filter(|symbol| headed(symbol, SymbolKind::Interface, "service "))
        .collect();
    outline
        .symbols
        .iter()
        .filter(|symbol| headed(symbol, SymbolKind::Method, "rpc "))
        .filter_map(|rpc| {
            let service = services
                .iter()
                .find(|service| service.start_byte <= rpc.start_byte && rpc.end_byte <= service.end_byte)?;
            let qualified = match package {
                Some(package) => format!("{package}.{}", service.name),
                None => service.name.clone(),
            };
            Some(Provider {
                id: format!("{GRPC_SCHEME}{qualified}/{}", rpc.name),
                service: service.name.clone(),
                method: rpc.name.clone(),
                site: ContractSite {
                    path: path.clone(),
                    line: rpc.start_row + 1,
                },
            })
        })
        .collect()
}

/// Whether a call named `callee` calls the `rpc` named `rpc`: the same name, or the same name with a
/// lower-case first letter (`createInvoice` for `CreateInvoice`, as a JavaScript stub spells it).
fn same_method(rpc: &str, callee: &str) -> bool {
    let (mut rpc, mut callee) = (rpc.chars(), callee.chars());
    match (rpc.next(), callee.next()) {
        (Some(r), Some(c)) => (r == c || (c.is_lowercase() && c.to_uppercase().eq(r.to_uppercase()))) && rpc.eq(callee),
        _ => false,
    }
}

/// `rpc` in snake case (`CreateInvoice` is `create_invoice`), as a Rust stub spells its methods.
fn snake_case(rpc: &str) -> String {
    let mut out = String::with_capacity(rpc.len() + 4);
    let mut prev_lower = false;
    for c in rpc.chars() {
        if c.is_uppercase() && prev_lower {
            out.push('_');
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        out.extend(c.to_lowercase());
    }
    out
}

/// Whether a call named `callee` calls the `rpc` named `rpc`, spelled as any language's stub does.
fn calls_method(rpc: &str, callee: &str) -> bool {
    same_method(rpc, callee) || snake_case(rpc) == callee
}

/// The stubs `file` constructs, one per service, at the line of the first constructor.
fn stubs_in(file: &ConsumerFile) -> Vec<Stub<'_>> {
    let mut stubs: Vec<Stub<'_>> = Vec::new();
    let from_calls = file
        .calls
        .iter()
        .filter_map(|call| Some((stub_service(&file.language, &call.callee)?, call.line)));
    let from_text = file.text_stubs.iter().map(|(service, line)| (service.as_str(), *line));
    for (service, line) in from_calls.chain(from_text) {
        if !stubs.iter().any(|stub| stub.service == service) {
            stubs.push(Stub { service, line });
        }
    }
    stubs
}

/// Orders sites by path, then line.
fn by_site(a: &ContractSite, b: &ContractSite) -> std::cmp::Ordering {
    a.path.cmp(&b.path).then(a.line.cmp(&b.line))
}

/// Links the client calls of `files` to the `providers` they reach.
pub(super) fn link(providers: &[Provider], files: &[ConsumerFile]) -> Linked {
    let mut by_service: AHashMap<&str, Vec<usize>> = AHashMap::new();
    for (at, provider) in providers.iter().enumerate() {
        by_service.entry(provider.service.as_str()).or_default().push(at);
    }
    let mut consumers: Vec<Vec<ContractSite>> = vec![Vec::new(); providers.len()];
    let mut stub_files: Vec<Vec<RelPath>> = vec![Vec::new(); providers.len()];
    let mut reached = vec![false; providers.len()];
    let mut linked = Linked::default();

    for file in files {
        let stubs = stubs_in(file);
        for stub in &stubs {
            match by_service.get(stub.service) {
                Some(owners) => {
                    for &at in owners {
                        stub_files[at].push(file.path.clone());
                    }
                }
                None if file.grpc_import => linked.orphan_consumers.push(OrphanConsumer {
                    service: stub.service.to_owned(),
                    evidence: ContractSite {
                        path: file.path.clone(),
                        line: stub.line,
                    },
                }),
                None => {}
            }
        }
        for call in &file.calls {
            let mut reachable: Vec<usize> = stubs
                .iter()
                .filter_map(|stub| by_service.get(stub.service))
                .flatten()
                .copied()
                .filter(|&at| calls_method(&providers[at].method, &call.callee))
                .collect();
            reachable.sort_unstable();
            reachable.dedup();
            let mut ids: Vec<&str> = reachable.iter().map(|&at| providers[at].id.as_str()).collect();
            ids.sort_unstable();
            ids.dedup();
            let site = ContractSite {
                path: file.path.clone(),
                line: call.line,
            };
            for &at in &reachable {
                reached[at] = true;
            }
            match ids.len() {
                0 => {}
                1 => {
                    for &at in &reachable {
                        consumers[at].push(site.clone());
                    }
                }
                _ => linked.ambiguous.push(AmbiguousConsumer {
                    consumer: site,
                    method: call.callee.clone(),
                    candidates: reachable
                        .iter()
                        .map(|&at| ContractCandidate {
                            id: providers[at].id.clone(),
                            provider: providers[at].site.clone(),
                        })
                        .collect(),
                }),
            }
        }
    }

    for (at, provider) in providers.iter().enumerate() {
        let mut sites = std::mem::take(&mut consumers[at]);
        sites.sort_by(by_site);
        sites.dedup();
        if !sites.is_empty() {
            linked.links.push(ContractLink {
                id: provider.id.clone(),
                provider: provider.site.clone(),
                consumers: sites,
            });
        }
        if !reached[at] {
            let mut files = std::mem::take(&mut stub_files[at]);
            files.sort();
            files.dedup();
            linked.orphan_providers.push(OrphanProvider {
                id: provider.id.clone(),
                provider: provider.site.clone(),
                stub_files: files,
            });
        }
    }
    linked
        .links
        .sort_by(|a, b| a.id.cmp(&b.id).then_with(|| by_site(&a.provider, &b.provider)));
    linked
        .orphan_providers
        .sort_by(|a, b| a.id.cmp(&b.id).then_with(|| by_site(&a.provider, &b.provider)));
    linked
        .orphan_consumers
        .sort_by(|a, b| by_site(&a.evidence, &b.evidence).then_with(|| a.service.cmp(&b.service)));
    linked.orphan_consumers.dedup();
    linked
        .ambiguous
        .sort_by(|a, b| by_site(&a.consumer, &b.consumer).then_with(|| a.method.cmp(&b.method)));
    linked.ambiguous.dedup();
    linked
}

#[cfg(test)]
#[path = "contracts_match_tests.rs"]
mod tests;
