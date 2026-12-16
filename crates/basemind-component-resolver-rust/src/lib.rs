//! `resolver-rust`: rust-analyzer's name resolution as an opt-in basemind component (ADR-0063,
//! #842).
//!
//! The component answers two questions of the cross-file stitch, both from one resident analysis
//! host over the repository's Cargo workspace:
//!
//! - `resolve.module`: which file does this `use` path name. Unlike the path arithmetic in the core,
//!   rust-analyzer follows `pub use` re-exports, `extern crate` and `cfg`, and sees through
//!   macro-generated items.
//! - `resolve.file`: for each identifier of a requested file, the definition in the same file it
//!   binds to (the wire's `intra` edges).
//!
//! It is a deep mode: it loads a whole Cargo workspace, which costs memory and seconds, so it is off
//! unless the host configures it (`[code_intel] rust_resolver = "rust-analyzer"`), and it is bounded
//! by `max_files`, a load timeout and a per-batch timeout. The workspace is loaded once and kept
//! between calls. Its resident set is held to `[components.limits] memory_mb` from inside: a load
//! that passes the ceiling is abandoned, a loaded host that passes it is dropped, the call fails
//! with a `memory` message, and the process exits so the host respawns it empty (and the
//! supervisor's own watchdog never has to kill it).
//!
//! Every limit ends the same way: the lookup answers `None` and the host resolves the path with its
//! built-in engine. A build without the `code-intel-rust-analyzer` feature links no analyzer and
//! answers every lookup that way.
//!
//! A session is `Configure` (the repository `root`, `[code_intel.rust_analyzer]` and the memory
//! ceiling), then `Index` with the repository's files, then `ResolveModule` and `Resolve` batches.
//! The workspace is loaded by the first batch after an `Index`, from the files on disk under `root`.

use std::sync::Mutex;
use std::time::Instant;

use basemind_component_protocol::{
    BasemindComponent, Capability, ComponentCallError, Describe, FileOutcome, ModuleBatch, PROTOCOL_VERSION, Request,
    ResolveBatch, ResolveBatchResult, Response, decode_request, encode_describe, encode_response,
};

pub mod analyzer;
mod file_facts;
pub mod idents;
pub mod locate;
pub mod memory;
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
    /// Run once a call failed because the resident set passed its ceiling.
    on_memory: Box<dyn Fn() + Send + Sync>,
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
            on_memory: Box::new(|| {}),
        }
    }

    /// This component, running `hook` after it answers a call with a memory failure. The served
    /// binary exits there, so the host respawns a helper that holds no analysis.
    #[must_use]
    pub fn on_memory(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_memory = Box::new(hook);
        self
    }

    fn handle(&self, request: Request, body: &[u8]) -> Result<Response, ComponentCallError> {
        let mut state = self.state.lock().expect("the session lock");
        if !body.is_empty() && !matches!(request, Request::Resolve(_)) {
            return Err(ComponentCallError::new(format!(
                "a body of {} bytes accompanied a request that carries none",
                body.len()
            )));
        }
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
            Request::ResolveModule(batch) => {
                let result = Self::resolve_modules(&mut state, &batch)?;
                self.fail_on_memory(&state)?;
                Ok(Response::Modules(result))
            }
            Request::Resolve(batch) => {
                let result = Self::resolve_files(&mut state, &batch, body)?;
                self.fail_on_memory(&state)?;
                Ok(Response::Resolved(result))
            }
            Request::Shutdown => Ok(Response::ShuttingDown),
            Request::Extract(_)
            | Request::Embed(_)
            | Request::Rerank(_)
            | Request::Ner(_)
            | Request::Tokenize(_)
            | Request::VectorUpsert(_)
            | Request::VectorSearch(_)
            | Request::VectorDelete(_)
            | Request::VectorStats(_)
            | Request::VectorPresent(_)
            | Request::VectorStamps(_)
            | Request::VectorClear(_)
            | Request::VectorLexical(_) => Err(ComponentCallError::new(
                "resolver-rust answers module lookups and Rust file facts only",
            )),
        }
    }

    /// Fail the call with the memory message when the session gave its engine up for the ceiling,
    /// and run the shutdown hook: the host reports the message and falls back for the batch.
    fn fail_on_memory(&self, state: &State<L>) -> Result<(), ComponentCallError> {
        let Some(message) = state.session.memory_failure() else {
            return Ok(());
        };
        let error = ComponentCallError::new(message);
        (self.on_memory)();
        Err(error)
    }

    fn check_batch(state: &State<L>, engine: &str, config_id: u64) -> Result<(), ComponentCallError> {
        if engine != ENGINE {
            return Err(ComponentCallError::new(format!(
                "resolver-rust answers for engine `{ENGINE}`, not `{engine}`"
            )));
        }
        if config_id != state.config_id {
            return Err(ComponentCallError::new(format!(
                "the batch was built under configuration {config_id}, the session runs {}",
                state.config_id
            )));
        }
        Ok(())
    }

    fn resolve_files(
        state: &mut State<L>,
        batch: &ResolveBatch,
        body: &[u8],
    ) -> Result<ResolveBatchResult, ComponentCallError> {
        Self::check_batch(state, &batch.engine, batch.config_id)?;
        let deadline = Instant::now() + state.session.batch_budget();
        let items = batch
            .files
            .iter()
            .map(|file| match file.body_range(body.len()) {
                Some(range) => state.session.resolve_file(&file.path, &body[range], deadline),
                None => FileOutcome::Failed(format!("the range of {} lies outside the request body", file.path)),
            })
            .collect();
        Ok(ResolveBatchResult {
            items,
            reads: Vec::new(),
        })
    }

    fn resolve_modules(
        state: &mut State<L>,
        batch: &ModuleBatch,
    ) -> Result<basemind_component_protocol::ModuleBatchResult, ComponentCallError> {
        Self::check_batch(state, &batch.engine, batch.config_id)?;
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
            capabilities: ["resolve.module", "resolve.file"]
                .map(|capability| Capability {
                    capability: capability.to_string(),
                    languages: vec!["rust".to_string()],
                    engine: ENGINE.to_string(),
                    engine_version: ENGINE_VERSION.to_string(),
                })
                .to_vec(),
        };
        encode_describe(&describe).map_err(|error| ComponentCallError::new(error.to_string()))
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        let request = decode_request(header).map_err(|error| ComponentCallError::new(error.to_string()))?;
        let response = self.handle(request, body)?;
        encode_response(&response).map_err(|error| ComponentCallError::new(error.to_string()))
    }
}

/// Exit once the reply to the failing call has been written, so the host sees the memory message
/// and not a closed pipe, and respawns a helper that holds no analysis.
fn exit_soon() {
    std::thread::spawn(|| {
        std::thread::sleep(EXIT_GRACE);
        std::process::exit(0);
    });
}

/// How long the reply to a memory failure has to reach the host before the process exits.
const EXIT_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// Serve this process's stdin and stdout until alef closes the connection.
///
/// # Errors
///
/// The sidecar error when the manifest beside the executable is missing, a frame is malformed, or
/// the host closes the stream. `main` prints it and exits nonzero.
pub fn serve() -> Result<(), basemind_component_protocol::producer::ServeError> {
    let component = RustComponent::new(DefaultLoader::default()).on_memory(exit_soon);
    basemind_component_protocol::producer::serve_stdio(&component)
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
