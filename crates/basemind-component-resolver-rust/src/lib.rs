//! `resolver-rust`: rust-analyzer's name resolution as an opt-in basemind component (ADR-0063,
//! #842).
//!
//! The component answers the question the cross-file stitch asks a module resolver: which file
//! does this `use` path name. Unlike the path arithmetic in the core, rust-analyzer follows `pub
//! use` re-exports, `extern crate` and `cfg`, and sees through macro-generated items. It is a deep
//! mode: it loads a whole Cargo workspace, which costs memory and seconds, so it is off unless
//! `[code_intel.rust_analyzer] enabled = true`, and it is bounded by `max_files`, a load timeout
//! and a per-batch timeout. The helper's resident set is bounded by `[components.limits]
//! memory_mb`, which the supervisor enforces.
//!
//! Every limit ends the same way: the lookup answers `None` and the host resolves the path with its
//! built-in engine. A build without the `code-intel-rust-analyzer` feature links no analyzer and
//! answers every lookup that way.
//!
//! A session is `Configure` (the repository `root` and `[code_intel.rust_analyzer]`), then `Index`
//! with the repository's files, then `ResolveModule` batches. The workspace is loaded by the first
//! batch after an `Index`, from the files on disk under `root`.

use std::sync::Mutex;
use std::time::Instant;

use basemind_component_protocol::{
    BasemindComponent, Capability, ComponentCallError, Describe, ModuleBatch, PROTOCOL_VERSION, Request, Response,
    decode_request, encode_describe, encode_response,
};

pub mod analyzer;
pub mod locate;
#[cfg(feature = "code-intel-rust-analyzer")]
mod rust_analyzer;
pub mod session;
pub mod settings;

use analyzer::Loader;
use session::Session;

/// The component id alef's manifest and the host's index both name.
pub const COMPONENT: &str = "resolver-rust";

/// The engine id the host expects these targets from.
pub const ENGINE: &str = "rust-analyzer";

/// The `ra_ap_*` release the component links, as pinned in `Cargo.toml`.
pub const ENGINE_VERSION: &str = "0.0.370";

/// The loader this build serves with.
#[cfg(feature = "code-intel-rust-analyzer")]
pub type DefaultLoader = rust_analyzer::RustAnalyzerLoader;

/// The loader this build serves with.
#[cfg(not(feature = "code-intel-rust-analyzer"))]
pub type DefaultLoader = analyzer::Unavailable;

/// The Rust module resolver behind the component.
pub struct RustComponent<L: Loader> {
    state: Mutex<State<L>>,
}

struct State<L: Loader> {
    session: Session<L>,
    config_id: u64,
}

impl<L: Loader> RustComponent<L> {
    /// The component with no corpus and the deep mode off: every lookup misses until a `Configure`
    /// enables it.
    #[must_use]
    pub fn new(loader: L) -> Self {
        Self {
            state: Mutex::new(State {
                session: Session::new(loader),
                config_id: 0,
            }),
        }
    }

    fn handle(&self, request: Request) -> Result<Response, ComponentCallError> {
        let mut state = self.state.lock().expect("the session lock");
        match request {
            Request::Configure(configure) => {
                state
                    .session
                    .configure(&configure.toml)
                    .map_err(ComponentCallError::new)?;
                state.config_id = configure.config_id;
                Ok(Response::Configured)
            }
            Request::Index(index) => {
                state.session.index(&index.files);
                Ok(Response::Indexed)
            }
            Request::ResolveModule(batch) => Self::resolve_modules(&mut state, &batch).map(Response::Modules),
            Request::Shutdown => Ok(Response::ShuttingDown),
            Request::Resolve(_)
            | Request::Extract(_)
            | Request::Embed(_)
            | Request::Rerank(_)
            | Request::VectorUpsert(_)
            | Request::VectorSearch(_)
            | Request::VectorDelete(_)
            | Request::VectorStats(_)
            | Request::VectorPresent(_)
            | Request::VectorStamps(_)
            | Request::VectorClear(_) => Err(ComponentCallError::new("resolver-rust answers module lookups only")),
        }
    }

    fn resolve_modules(
        state: &mut State<L>,
        batch: &ModuleBatch,
    ) -> Result<basemind_component_protocol::ModuleBatchResult, ComponentCallError> {
        if batch.engine != ENGINE {
            return Err(ComponentCallError::new(format!(
                "resolver-rust answers for engine `{ENGINE}`, not `{}`",
                batch.engine
            )));
        }
        if batch.config_id != state.config_id {
            return Err(ComponentCallError::new(format!(
                "the batch was built under configuration {}, the session runs {}",
                batch.config_id, state.config_id
            )));
        }
        let deadline = Instant::now() + state.session.batch_budget();
        Ok(state.session.resolve(&batch.lookups, deadline))
    }
}

impl<L: Loader> BasemindComponent for RustComponent<L> {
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
                languages: vec!["rust".to_string()],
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
        let response = self.handle(request)?;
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
    basemind_component_protocol::producer::serve_stdio(&RustComponent::new(DefaultLoader::default()))
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
