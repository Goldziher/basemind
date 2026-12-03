//! `basemind code contracts` (#685): the gRPC services of the indexed `.proto` files, the generated-stub
//! clients that call them, and the contracts left without a provider or a consumer.
//!
//! Providers come from the outlines of the proto files; consumers from the call rows of the Go,
//! Python, TypeScript and JavaScript files that construct a stub ([`super::contracts_match`] holds the
//! matching and its limits). Message topics, Java and Rust stubs, and other workspaces are not read.

use std::collections::BTreeMap;
use std::time::Instant;

use rayon::prelude::*;

use super::contracts_match::{ConsumerFile, Linked, Provider, is_generated, link, providers_of, stub_service};
use crate::engine::error::EngineError;
use crate::engine::refs::calls_scan::calls_in_content_fjall;
use crate::engine::timing::elapsed_us;
use crate::engine::types::contracts::{
    ContractCounts, ContractSite, ContractsParams, ContractsResponse, LIMIT_DEFAULT, LIMIT_MAX,
};
use crate::engine::workspace::Workspace;
use crate::path::RelPath;

/// The language of a `.proto` file.
const PROTO: &str = "proto";

/// Languages whose stub constructors are read.
const CLIENT_LANGUAGES: &[&str] = &["go", "python", "typescript", "tsx", "javascript"];

/// What the analysis does not read, said on every answer.
const NOTES: &[&str] = &[
    "grpc only: message topics are not read",
    "consumers: Go `New<Svc>Client`, Python `<Svc>Stub`, TypeScript and JavaScript `new <Svc>Client`; Java and \
     Rust stubs are not read",
    "a call is paired with a stub by file, not by receiver: another receiver's method of the same name in a file \
     that constructs the stub is linked too",
    "contracts across `extra_roots` and other workspaces are not matched",
];

/// A `code contracts` request, checked.
struct Request {
    check: bool,
    scope: Option<String>,
    limit: usize,
}

impl Request {
    fn parse(p: ContractsParams) -> Result<Self, EngineError> {
        let limit = p.limit.unwrap_or(LIMIT_DEFAULT);
        if limit == 0 || limit > LIMIT_MAX {
            return Err(EngineError::invalid_argument(format!(
                "`code contracts`: `limit` is 1 to {LIMIT_MAX}"
            )));
        }
        Ok(Self {
            check: p.check.unwrap_or(false),
            scope: p
                .path
                .map(|path| path.trim_end_matches('/').to_string())
                .filter(|path| !path.is_empty() && path != "."),
            limit: limit as usize,
        })
    }

    fn admits(&self, path: &RelPath) -> bool {
        self.scope.as_deref().is_none_or(|scope| {
            let (path, scope) = (path.as_bytes(), scope.as_bytes());
            path == scope || (path.starts_with(scope) && path.get(scope.len()) == Some(&b'/'))
        })
    }

    fn admits_site(&self, site: &ContractSite) -> bool {
        self.admits(&site.path)
    }
}

impl Workspace {
    /// `basemind code contracts`: gRPC providers linked to their consumers, and the orphans.
    pub fn code_contracts(&self, p: ContractsParams) -> Result<ContractsResponse, EngineError> {
        let started = Instant::now();
        let request = Request::parse(p)?;
        self.wait_map_ready();
        let cache = self.cache.load_full();
        let idx = self.store_read().read_index_view();
        let Some(idx) = idx else {
            return Err(EngineError::index_unavailable(
                "`code contracts`: consumers are read from the index, and this session holds none. Run \
                 `basemind scan`, or start the daemon with `basemind comms start`.",
            ));
        };
        let live = idx.live_keys();

        let mut providers: Vec<Provider> = Vec::new();
        let mut sources: Vec<(&RelPath, &str)> = Vec::new();
        for (path, meta) in cache.file_metas() {
            if path.is_external() {
                continue;
            }
            let language: &str = &meta.language;
            if language == PROTO {
                if let Some(outline) = cache.get(path) {
                    providers.extend(providers_of(path, &outline));
                }
            } else if CLIENT_LANGUAGES.contains(&language) && !is_generated(&path.to_str_lossy()) {
                sources.push((path, language));
            }
        }

        let files: Vec<ConsumerFile> = sources
            .par_iter()
            .map(|(path, language)| -> Result<Option<ConsumerFile>, EngineError> {
                let calls = calls_in_content_fjall(&*idx, live.key_of(path))?;
                if !calls.iter().any(|call| stub_service(language, &call.callee).is_some()) {
                    return Ok(None);
                }
                let grpc_import = cache.get(path).is_some_and(|outline| {
                    outline.imports.iter().any(|import| {
                        import.module.as_deref().is_some_and(|module| module.contains("grpc"))
                            || import.raw.contains("grpc")
                    })
                });
                Ok(Some(ConsumerFile {
                    path: (*path).clone(),
                    language: (*language).to_string(),
                    grpc_import,
                    calls,
                }))
            })
            .collect::<Result<Vec<_>, EngineError>>()?
            .into_iter()
            .flatten()
            .collect();

        let linked = link(&providers, &files);
        Ok(respond(&request, providers.len(), linked, self, started))
    }
}

/// `list` cut to `limit` entries.
fn capped<T>(mut list: Vec<T>, limit: usize) -> Vec<T> {
    list.truncate(limit);
    list
}

/// The answer for `linked`, scoped to the request's path and cut at its limit.
fn respond(
    request: &Request,
    providers: usize,
    linked: Linked,
    ws: &Workspace,
    started: Instant,
) -> ContractsResponse {
    let links: Vec<_> = linked
        .links
        .into_iter()
        .filter(|l| request.admits_site(&l.provider) || l.consumers.iter().any(|site| request.admits_site(site)))
        .collect();
    let orphan_providers: Vec<_> = linked
        .orphan_providers
        .into_iter()
        .filter(|o| request.admits_site(&o.provider))
        .collect();
    let orphan_consumers: Vec<_> = linked
        .orphan_consumers
        .into_iter()
        .filter(|o| request.admits_site(&o.evidence))
        .collect();
    let ambiguous: Vec<_> = linked
        .ambiguous
        .into_iter()
        .filter(|a| request.admits_site(&a.consumer))
        .collect();
    let counts = ContractCounts {
        providers,
        linked: links.len(),
        orphan_providers: orphan_providers.len(),
        orphan_consumers: orphan_consumers.len(),
        ambiguous: ambiguous.len(),
    };
    let mut omitted = BTreeMap::new();
    let mut cut = |kind: &'static str, held: usize| {
        if held > request.limit {
            omitted.insert(kind, held - request.limit);
        }
    };
    cut("links", links.len());
    cut("orphan_providers", orphan_providers.len());
    cut("orphan_consumers", orphan_consumers.len());
    cut("ambiguous", ambiguous.len());
    ContractsResponse {
        counts,
        links: (!request.check).then(|| capped(links, request.limit)),
        orphan_providers: capped(orphan_providers, request.limit),
        orphan_consumers: capped(orphan_consumers, request.limit),
        ambiguous: capped(ambiguous, request.limit),
        omitted,
        notes: NOTES.iter().map(|note| (*note).to_string()).collect(),
        notice: ws.lifecycle_notice(),
        elapsed_us: elapsed_us(started),
    }
}

#[cfg(test)]
#[path = "contracts_tests.rs"]
mod tests;
