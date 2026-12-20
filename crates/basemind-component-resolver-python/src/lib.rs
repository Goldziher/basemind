//! `resolver-python`: ty's Python module resolver as a basemind component (ADR-0063, #853).
//!
//! The component answers the two questions the cross-file stitch asks a module resolver — which
//! file does this specifier name, and which file is the submodule a `from … import x` names — over
//! the corpus the host sends. It links ty and its salsa, ruff and typeshed dependencies, so the
//! core does not have to: that pin is what keeps rust-analyzer's newer salsa out of the same graph.
//!
//! A session is `Configure`, then `Index` with the repository's Python files, then any number of
//! `ResolveModule` batches. The index is rebuilt on a new `Index`, and alef replays the session
//! after a restart, so a respawned helper answers from the same corpus.

use std::sync::Mutex;

use basemind_component_protocol::{
    BasemindComponent, Capability, ComponentCallError, Describe, ModuleBatch, ModuleBatchResult, PROTOCOL_VERSION,
    Request, Response, decode_request, encode_describe, encode_response,
};

mod ty;

pub use ty::TyResolver;

/// The component id alef's manifest and the host's index both name.
pub const COMPONENT: &str = "resolver-python";

/// The engine id the host expects these targets from.
pub const ENGINE: &str = "ty";

/// The `ty_module_resolver` release the component links.
pub const ENGINE_VERSION: &str = "0.0.25";

/// The Python module resolver behind the component.
///
/// `Index` replaces the corpus and `ResolveModule` answers over it. The resolver counts as failed
/// once a ty query panics, after which every lookup misses; the host then falls back to the engine
/// compiled into the core.
#[derive(Default)]
pub struct PythonComponent {
    resolver: Mutex<Option<TyResolver>>,
}

impl PythonComponent {
    /// The component with no corpus: every lookup misses until an `Index` arrives.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the corpus. `None` when ty rejects the search paths, which leaves the component
    /// answering misses for the whole session.
    fn index(&self, files: &[String]) {
        let resolver = TyResolver::new(files.iter().map(String::as_str));
        if resolver.is_none() {
            eprintln!(
                "resolver-python: ty rejected the search paths for {} files",
                files.len()
            );
        }
        *self.resolver.lock().expect("the resolver lock") = resolver;
    }

    /// Answer a module batch: one target per lookup, plus the paths the answers depended on.
    fn resolve_modules(&self, batch: &ModuleBatch) -> ModuleBatchResult {
        let guard = self.resolver.lock().expect("the resolver lock");
        let Some(resolver) = guard.as_ref() else {
            return ModuleBatchResult {
                targets: vec![None; batch.lookups.len()],
                reads: Vec::new(),
            };
        };
        let mut reads = ty::Reads::default();
        let targets = batch
            .lookups
            .iter()
            .map(|lookup| {
                if lookup.submodule {
                    let (Some(package), Some(name)) = (lookup.package.as_deref(), lookup.imported.as_deref()) else {
                        return None;
                    };
                    resolver.submodule(package, name, &mut reads)
                } else {
                    resolver.resolve(&lookup.importer, &lookup.specifier, &mut reads)
                }
            })
            .collect();
        ModuleBatchResult {
            targets,
            reads: reads.into_vec(),
        }
    }
}

impl BasemindComponent for PythonComponent {
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError> {
        let describe = Describe {
            component: COMPONENT.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            // Alef's manifest does not carry a content hash; the host compares this with its
            // companion index (ADR-0063), which the release pipeline fills in.
            input_hash: String::new(),
            protocol: PROTOCOL_VERSION,
            capabilities: vec![Capability {
                capability: "resolve.module".to_string(),
                languages: vec!["python".to_string()],
                engine: ENGINE.to_string(),
                engine_version: ENGINE_VERSION.to_string(),
            }],
        };
        encode_describe(&describe).map_err(|error| ComponentCallError::new(error.to_string()))
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        if !body.is_empty() {
            return Err(ComponentCallError::new(format!(
                "a body of {} bytes accompanied {} bytes of header",
                body.len(),
                header.len()
            )));
        }
        let request = decode_request(header).map_err(|error| ComponentCallError::new(error.to_string()))?;
        let response = match request {
            Request::Configure(_) => Response::Configured,
            Request::Index(index) => {
                self.index(&index.files);
                Response::Indexed
            }
            Request::ResolveModule(batch) => Response::Modules(self.resolve_modules(&batch)),
            Request::Resolve(_) => {
                return Err(ComponentCallError::new(
                    "resolver-python answers module lookups, not per-file facts",
                ));
            }
            Request::Extract(_) => {
                return Err(ComponentCallError::new(
                    "resolver-python answers module lookups, not document text",
                ));
            }
            Request::Embed(_) => {
                return Err(ComponentCallError::new(
                    "resolver-python answers module lookups, not embedding batches",
                ));
            }
            Request::Rerank(_) => {
                return Err(ComponentCallError::new(
                    "resolver-python answers module lookups, not rerank batches",
                ));
            }
            Request::Ner(_) | Request::Tokenize(_) => {
                return Err(ComponentCallError::new(
                    "resolver-python answers module lookups, not NER or token counting",
                ));
            }
            Request::VectorUpsert(_)
            | Request::VectorSearch(_)
            | Request::VectorDelete(_)
            | Request::VectorStats(_)
            | Request::VectorPresent(_)
            | Request::VectorStamps(_)
            | Request::VectorClear(_)
            | Request::VectorLexical(_) => {
                return Err(ComponentCallError::new(
                    "resolver-python answers module lookups, not vector-store operations",
                ));
            }
            Request::Shutdown => Response::ShuttingDown,
        };
        encode_response(&response).map_err(|error| ComponentCallError::new(error.to_string()))
    }
}

/// Serve this process's stdin and stdout until alef closes the connection.
///
/// # Errors
///
/// The sidecar error when the manifest beside the executable is missing, a frame is malformed, or
/// the host closes the stream. `main` prints it and exits nonzero.
pub fn serve() -> Result<(), basemind_component_protocol::producer::ServeError> {
    basemind_component_protocol::producer::serve_stdio(&PythonComponent::new())
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
