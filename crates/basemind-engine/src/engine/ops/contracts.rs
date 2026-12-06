//! `basemind code contracts` (#685): the gRPC services of the indexed `.proto` files, the generated-stub
//! clients that call them, the message topics code produces to and consumes from, and the contracts
//! left without a provider or a consumer.
//!
//! Providers come from the outlines of the proto files; consumers from the call rows of the Go,
//! Python, TypeScript, JavaScript, Java and Rust files that construct a stub
//! ([`super::contracts_match`] holds the matching and its limits). Topics are read from the text of
//! the files that call a producing or consuming client ([`super::contracts_topics`]). Other
//! workspaces are not read.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use rayon::prelude::*;

use super::contracts_match::{ConsumerFile, Linked, Provider, is_generated, link, providers_of, stub_service};
use super::contracts_topics::{
    TOPIC_CALLEES, TOPIC_IMPORT_WORDS, TopicFile, TopicLinked, link_topics, scan_stubs, scan_topics,
};
use crate::engine::MapCache;
use crate::engine::error::EngineError;
use crate::engine::freshness;
use crate::engine::refs::calls_scan::{CallRef, calls_in_content_fjall};
use crate::engine::timing::elapsed_us;
use crate::engine::types::contracts::{
    ContractCounts, ContractSite, ContractsParams, ContractsResponse, LIMIT_DEFAULT, LIMIT_MAX,
};
use crate::engine::workspace::Workspace;
use crate::extract::FileMapL1;
use crate::index::keys::ContentKey;
use crate::index::view::IndexView;
use crate::path::RelPath;

/// The language of a `.proto` file.
const PROTO: &str = "proto";

/// Languages whose stub constructors are read.
const CLIENT_LANGUAGES: &[&str] = &["go", "python", "typescript", "tsx", "javascript", "java", "rust"];

/// Languages whose stub constructors the call rows do not name the service of: the text is read.
const TEXT_STUB_LANGUAGES: &[&str] = &["java", "rust"];

/// The longest source file read for topics and stubs.
const TEXT_MAX_BYTES: u64 = 2 * 1024 * 1024;

/// What the analysis does not read, said on every answer.
const NOTES: &[&str] = &[
    "grpc consumers: Go `New<Svc>Client`, Python `<Svc>Stub`, TypeScript and JavaScript `new <Svc>Client`, Java \
     `<Svc>Grpc.new*Stub`, Rust `<Svc>Client::new`",
    "a call is paired with a stub by file, not by receiver: another receiver's method of the same name in a file \
     that constructs the stub is linked too",
    "topics: literal names handed to Kafka-style and NATS-style `send`, `publish`, `subscribe` and \
     `@KafkaListener(topics = ..)` calls; only the first topic of a listener list is read, and a name that is not \
     a plain literal is skipped and counted in `dynamic_topics`",
    "a wildcard subscription is listed as ambiguous with the produced topics it matches, never linked to one",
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

        let scanned = sources
            .par_iter()
            .map(|(path, language)| scan_file(&self.root, &cache, &*idx, live.key_of(path), path, language))
            .collect::<Result<Vec<_>, EngineError>>()?;
        let mut files: Vec<ConsumerFile> = Vec::new();
        let mut topic_files: Vec<TopicFile> = Vec::new();
        for one in scanned {
            files.extend(one.consumer);
            topic_files.extend(one.topics);
        }

        let linked = link(&providers, &files);
        let topics = link_topics(&topic_files);
        Ok(respond(&request, providers.len(), linked, topics, self, started))
    }
}

/// What reading one source file found.
struct Scanned {
    consumer: Option<ConsumerFile>,
    topics: Option<TopicFile>,
}

/// Whether a file's calls or imports make it worth reading for message topics.
fn may_name_topics(calls: &[CallRef], outline: Option<&FileMapL1>) -> bool {
    calls.iter().any(|call| TOPIC_CALLEES.contains(&call.callee.as_str()))
        || outline.is_some_and(|outline| {
            outline.imports.iter().any(|import| {
                let text = import.module.as_deref().unwrap_or(&import.raw).to_ascii_lowercase();
                TOPIC_IMPORT_WORDS.iter().any(|word| text.contains(word))
            })
        })
}

/// The source text of `path`, when it is readable and not oversized.
fn source_text(root: &Path, path: &RelPath) -> Option<String> {
    let file = root.join(&*path.to_str_lossy());
    let bytes = freshness::read_bounded(&file, TEXT_MAX_BYTES).ok().flatten()?;
    String::from_utf8(bytes).ok()
}

/// Read one source file as a gRPC stub consumer and as a message-topic producer or consumer.
fn scan_file(
    root: &Path,
    cache: &MapCache,
    idx: &dyn IndexView,
    key: Option<&ContentKey>,
    path: &RelPath,
    language: &str,
) -> Result<Scanned, EngineError> {
    let calls = calls_in_content_fjall(idx, key)?;
    let outline = cache.get(path);
    let text_stubs = if TEXT_STUB_LANGUAGES.contains(&language) {
        source_text(root, path)
            .map(|text| scan_stubs(language, &text))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let consumer = (!text_stubs.is_empty() || calls.iter().any(|call| stub_service(language, &call.callee).is_some()))
        .then(|| ConsumerFile {
            path: path.clone(),
            language: language.to_string(),
            grpc_import: outline.as_ref().is_some_and(|outline| {
                outline.imports.iter().any(|import| {
                    import.module.as_deref().is_some_and(|module| module.contains("grpc"))
                        || import.raw.contains("grpc")
                        || import.raw.contains("tonic")
                })
            }),
            calls: calls.clone(),
            text_stubs,
        });
    let topics = if may_name_topics(&calls, outline.as_deref()) {
        source_text(root, path)
            .map(|text| scan_topics(&text))
            .filter(|scan| !scan.is_empty())
            .map(|scan| TopicFile {
                path: path.clone(),
                scan,
            })
    } else {
        None
    };
    Ok(Scanned { consumer, topics })
}

/// `list` cut to `limit` entries.
fn capped<T>(mut list: Vec<T>, limit: usize) -> Vec<T> {
    list.truncate(limit);
    list
}

/// The answer for `linked` and `topics`, scoped to the request's path and cut at its limit.
fn respond(
    request: &Request,
    providers: usize,
    linked: Linked,
    topics: TopicLinked,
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
    let topic_links: Vec<_> = topics
        .links
        .into_iter()
        .filter(|l| {
            l.producers
                .iter()
                .chain(&l.consumers)
                .any(|site| request.admits_site(site))
        })
        .collect();
    let orphan_topic_producers: Vec<_> = topics
        .orphan_producers
        .into_iter()
        .filter(|o| o.evidence.iter().any(|site| request.admits_site(site)))
        .collect();
    let orphan_topic_consumers: Vec<_> = topics
        .orphan_consumers
        .into_iter()
        .filter(|o| o.evidence.iter().any(|site| request.admits_site(site)))
        .collect();
    let ambiguous_topics: Vec<_> = topics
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
        topics: topics.topics,
        topic_links: topic_links.len(),
        orphan_topic_producers: orphan_topic_producers.len(),
        orphan_topic_consumers: orphan_topic_consumers.len(),
        ambiguous_topics: ambiguous_topics.len(),
        dynamic_topics: topics.dynamic,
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
    cut("topic_links", topic_links.len());
    cut("orphan_topic_producers", orphan_topic_producers.len());
    cut("orphan_topic_consumers", orphan_topic_consumers.len());
    cut("ambiguous_topics", ambiguous_topics.len());
    ContractsResponse {
        counts,
        links: (!request.check).then(|| capped(links, request.limit)),
        orphan_providers: capped(orphan_providers, request.limit),
        orphan_consumers: capped(orphan_consumers, request.limit),
        ambiguous: capped(ambiguous, request.limit),
        topic_links: (!request.check).then(|| capped(topic_links, request.limit)),
        orphan_topic_producers: capped(orphan_topic_producers, request.limit),
        orphan_topic_consumers: capped(orphan_topic_consumers, request.limit),
        ambiguous_topics: capped(ambiguous_topics, request.limit),
        omitted: (omitted).into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        notes: NOTES.iter().map(|note| (*note).to_string()).collect(),
        notice: ws.lifecycle_notice(),
        elapsed_us: elapsed_us(started),
    }
}

#[cfg(test)]
#[path = "contracts_tests.rs"]
mod tests;
