//! The messages two ends exchange: a component descriptor, session configuration, a resolve batch
//! and its per-file outcomes.

use serde::{Deserialize, Serialize};

/// A call the component could not complete. The message is what the host records as the batch
/// member's failure; it never aborts the connection.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ComponentCallError {
    /// What went wrong, in plain words.
    pub message: String,
}

impl ComponentCallError {
    /// An error with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// What a component says about itself in answer to `describe`. Encoded with named fields, so a
/// later release can add one without breaking an older host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Describe {
    /// The component id, e.g. `resolver-python`.
    pub component: String,
    /// The component's version, `<core>+c<input hash>`.
    pub version: String,
    /// The input hash the release recorded; the host checks it against the verified manifest.
    pub input_hash: String,
    /// The protocol version this build speaks.
    pub protocol: u16,
    /// What the component provides, one row per engine and language set.
    pub capabilities: Vec<Capability>,
}

/// One capability a component provides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Capability {
    /// The capability name: `resolve.file`, `resolve.module`, `project.stage`, `embed`, `rerank`,
    /// `vector`, `extract`.
    pub capability: String,
    /// The languages it covers, or empty for a capability that is not language-scoped.
    pub languages: Vec<String>,
    /// The engine that answers it, e.g. `ty`.
    pub engine: String,
    /// That engine's own version, e.g. `0.0.23`.
    pub engine_version: String,
}

/// Session configuration, sent once after the handshake and replayed after a restart. `fingerprint`
/// is the host's digest of the effective configuration, so the component can refuse a replay it
/// does not recognise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct Configure {
    /// The host's configuration generation.
    pub config_id: u64,
    /// Digest of the effective configuration this session runs under.
    pub fingerprint: String,
    /// The serialised configuration the component needs, in `basemind.toml` syntax.
    pub toml: String,
}

/// A host request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Apply session configuration.
    Configure(Configure),
    /// Resolve a batch of files.
    Resolve(ResolveBatch),
    /// Release resources and exit.
    Shutdown,
}

/// A component response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Response {
    /// The configuration was applied.
    Configured,
    /// The batch's outcomes, one per input file in request order.
    Resolved(ResolveBatchResult),
    /// The component is shutting down.
    ShuttingDown,
}

/// A batch of files to resolve. Members are independent: one failure never fails its siblings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ResolveBatch {
    /// The engine id the host expects facts from.
    pub engine: String,
    /// The files, each naming a range of the request body.
    pub files: Vec<BatchFile>,
}

/// One file in a [`ResolveBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct BatchFile {
    /// Repository-relative path with forward slashes.
    pub path: String,
    /// The language id the index recorded.
    pub language: String,
    /// The content digest the index holds for the bytes in the body range, so a component can
    /// refuse a request that does not match what the host believes it sent.
    pub digest: String,
    /// Byte offset of the file's content in the request body.
    pub start: u32,
    /// Length of the file's content in the request body.
    pub len: u32,
}

/// The outcomes of one [`ResolveBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ResolveBatchResult {
    /// One outcome per input file, in request order.
    pub items: Vec<FileOutcome>,
    /// Paths the component read outside the batch, so the host folds them into `resolver_io` and
    /// keeps the incremental re-stitch exact.
    pub reads: Vec<ProbeRecord>,
}

/// What became of one file in a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FileOutcome {
    /// The facts this component produced for the file.
    Facts(Box<WireFileFacts>),
    /// The component does not cover this file; the host falls back to its built-in engine.
    Declined(String),
    /// The component tried and failed; the host records the reason and falls back for this file.
    Failed(String),
}

/// Resolution facts for one file, the component's side of `FileResolvedRefs`. The core stamps the
/// schema version and resolve epoch and writes the `.rref` blob; a component never writes the
/// store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct WireFileFacts {
    /// The language the facts were produced for.
    pub language: String,
    /// Whether a precise engine produced them.
    pub precise: bool,
    /// The JS/TS source dialect; empty for the other languages.
    #[serde(default)]
    pub dialect: String,
    /// The engine tag, `<component>@<version>`, so the cache key changes exactly when the
    /// component does.
    #[serde(default)]
    pub engine: Option<String>,
    /// Why the preferred engine did not produce them: `timeout`, `node_cap`, `non_utf8`, `error`
    /// or `unsupported`.
    #[serde(default)]
    pub degraded: Option<String>,
    /// Intra-file reference edges.
    #[serde(default)]
    pub intra: Vec<WireResolvedEdge>,
    /// Import bindings this file introduces.
    #[serde(default)]
    pub imports: Vec<WireImportEdge>,
    /// Names this file exports.
    #[serde(default)]
    pub exports: Vec<WireExportEdge>,
    /// Names this file re-exports from other modules.
    #[serde(default)]
    pub reexports: Vec<WireReexportEdge>,
}

/// A resolved use inside one file: the use span and the definition span it binds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct WireResolvedEdge {
    /// Start byte of the use.
    pub use_start: u32,
    /// End byte of the use.
    pub use_end: u32,
    /// Start byte of the definition.
    pub def_start: u32,
    /// End byte of the definition.
    pub def_end: u32,
}

/// An import binding this file introduces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct WireImportEdge {
    /// The local name bound, empty for a module-only import.
    pub local: String,
    /// The module specifier as written.
    pub specifier: String,
    /// The imported name in the source module, `None` for a default or namespace import.
    #[serde(default)]
    pub imported: Option<String>,
    /// Type-only import, runtime-erased.
    #[serde(default)]
    pub is_type: bool,
    /// Start byte of the local binding (or of the specifier for a module-only import).
    pub local_start: u32,
    /// An import that binds no name: a side-effect, namespace or re-export statement.
    #[serde(default)]
    pub module_only: bool,
}

/// A name this file exports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct WireExportEdge {
    /// The exported name.
    pub name: String,
    /// Start byte of the name.
    pub name_start: u32,
}

/// A re-export this file forwards from another module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct WireReexportEdge {
    /// The module specifier the forwarded names come from.
    pub specifier: String,
    /// Start byte of the specifier.
    pub specifier_start: u32,
    /// The one name a named re-export forwards; `None` for `export *`.
    #[serde(default)]
    pub named: Option<WireNamedReexport>,
    /// Type-only re-export, runtime-erased.
    #[serde(default)]
    pub is_type: bool,
}

/// The two names a named re-export `export { imported as exported } from './m'` carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct WireNamedReexport {
    /// The name this file exports.
    pub exported: String,
    /// The name in the source module.
    pub imported: String,
}

/// A path a component read outside its batch, and what it saw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ProbeRecord {
    /// The path, relative to the repository root or absolute for a dependency root.
    pub path: String,
    /// What the read observed.
    pub kind: ProbeKind,
    /// The content or listing digest, when the kind carries one.
    #[serde(default)]
    pub digest: Option<Vec<u8>>,
}

/// What a [`ProbeRecord`] observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProbeKind {
    /// A file was read; `digest` is its content hash.
    File,
    /// A path was probed and does not exist.
    Missing,
    /// A directory was listed; `digest` is the listing hash.
    Listing,
    /// A link was followed; `digest` is its target's content hash.
    Link,
}

/// The root document the committed JSON Schema describes.
#[cfg(feature = "schemars")]
#[derive(schemars::JsonSchema)]
pub(crate) struct ProtocolSchema {
    #[allow(dead_code, reason = "the schema names the field type; no code reads it")]
    describe: Describe,
    #[allow(dead_code, reason = "the schema names the field type; no code reads it")]
    request: Request,
    #[allow(dead_code, reason = "the schema names the field type; no code reads it")]
    response: Response,
}
