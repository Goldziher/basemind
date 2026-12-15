//! The messages two ends exchange: a component descriptor, session configuration, a resolve batch
//! and its per-file outcomes.

use serde::{Deserialize, Serialize};

use crate::vector::{
    VectorClear, VectorCleared, VectorDelete, VectorDeleteResult, VectorLexed, VectorLexical, VectorPresent,
    VectorPresented, VectorSearch, VectorSearchResult, VectorStamped, VectorStamps, VectorStats, VectorStatsResult,
    VectorUpsert, VectorUpsertResult,
};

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
    /// The component id, e.g. `resolver-python`; it must equal the identity alef's spawn handshake
    /// validated, or the host refuses the component.
    pub component: String,
    /// The component's release version; it must equal the identity alef validated.
    pub version: String,
    /// The content hash the release recorded. Alef's manifest does not carry it; the host compares
    /// it with the value in its companion index (ADR-0063).
    pub input_hash: String,
    /// The protocol version this build speaks. The host accepts only equality with
    /// [`PROTOCOL_VERSION`](crate::PROTOCOL_VERSION); a mismatch is refused before a call.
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
    /// Replace the corpus a module resolver sees.
    Index(ModuleIndex),
    /// Resolve a batch of import specifiers to the files they name.
    ResolveModule(ModuleBatch),
    /// Extract the text of a batch of documents.
    Extract(ExtractBatch),
    /// Embed a batch of texts.
    Embed(EmbedBatch),
    /// Score the documents of a batch against one query.
    Rerank(RerankBatch),
    /// Extract named entities from one document text.
    Ner(NerBatch),
    /// Count o200k tokens for a batch of texts.
    Tokenize(TokenizeBatch),
    /// Write vector rows into a dataset the helper owns.
    VectorUpsert(VectorUpsert),
    /// Rank a dataset's rows by their distance from one query vector.
    VectorSearch(VectorSearch),
    /// Remove rows from a dataset by the keys its store deletes by.
    VectorDelete(VectorDelete),
    /// Report a dataset's recorded state.
    VectorStats(VectorStats),
    /// Ask which of a dataset's keys already have a row.
    VectorPresent(VectorPresent),
    /// Ask the write each of a dataset's rows was embedded from.
    VectorStamps(VectorStamps),
    /// Remove every row of a dataset passing a filter.
    VectorClear(VectorClear),
    /// Rank a dataset's rows by their lexical (BM25) match to one text.
    VectorLexical(VectorLexical),
    /// Release resources and exit.
    Shutdown,
}

/// A component response.
///
/// Not `Eq`: an embedding answer carries `f32` vectors, and a float has no total equality.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Response {
    /// The configuration was applied.
    Configured,
    /// The batch's outcomes, one per input file in request order.
    Resolved(ResolveBatchResult),
    /// The corpus was replaced.
    Indexed,
    /// The batch's targets, one per input item in request order.
    Modules(ModuleBatchResult),
    /// The batch's extraction outcomes, one per input file in request order.
    Extracted(ExtractBatchResult),
    /// The batch's vectors, one per input text in request order.
    Embedded(EmbedBatchResult),
    /// The batch's scores, one per input document in request order.
    Reranked(RerankResult),
    /// The named entities found in the document text.
    Nered(NerResult),
    /// One o200k token count per input text, in request order.
    Tokenized(TokenizeResult),
    /// The rows the dataset holds from the batch.
    VectorUpserted(VectorUpsertResult),
    /// The nearest rows, closest first.
    VectorSearched(VectorSearchResult),
    /// How many rows the delete removed.
    VectorDeleted(VectorDeleteResult),
    /// The dataset's recorded state.
    VectorStated(VectorStatsResult),
    /// The request's keys that have a row, in request order.
    VectorPresented(VectorPresented),
    /// The write each of the request's rows was embedded from.
    VectorStamped(VectorStamped),
    /// How many rows the clear removed.
    VectorCleared(VectorCleared),
    /// The matching rows, best first.
    VectorLexed(VectorLexed),
    /// The component is shutting down.
    ShuttingDown,
}

/// A batch of files to resolve. Members are independent: one failure never fails its siblings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ResolveBatch {
    /// The configuration generation this batch was built under; a component refuses a batch whose
    /// id does not match the session's `Configure`, so a re-Configure between pipelined calls
    /// cannot be missed.
    #[serde(default)]
    pub config_id: u64,
    /// The engine id the host expects facts from.
    pub engine: String,
    /// The worker budget the host grants this call, so the helper and the host do not oversubscribe
    /// the machine between them. `0` means the helper's own default.
    #[serde(default)]
    pub threads: u16,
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
    /// The index's content digest for the bytes in the body range — lowercase hex of the blake3-256
    /// hash — so a component can refuse a request that does not match what the host believes it
    /// sent.
    pub digest: String,
    /// Byte offset of the file's content in the request body.
    pub start: u32,
    /// Length of the file's content in the request body.
    pub len: u32,
}

impl BatchFile {
    /// The file's byte range in a request body of `body_len` bytes, or `None` when `start + len`
    /// overflows or runs past the body.
    pub fn body_range(&self, body_len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(self.start).ok()?;
        let end = start.checked_add(usize::try_from(self.len).ok()?)?;
        (end <= body_len).then_some(start..end)
    }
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

/// A batch of documents to extract, the document tier's question to a helper.
///
/// Members are independent: a file that does not parse fails alone. The batch reuses [`BatchFile`]
/// for its files, so `language` carries the file's MIME type here — the document tier names a
/// content type where the resolve tier names a language, and the range, path and digest mean the
/// same in both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExtractBatch {
    /// The configuration generation this batch was built under; a component refuses a batch whose
    /// id does not match the session's `Configure`, so a re-Configure between pipelined calls
    /// cannot be missed.
    #[serde(default)]
    pub config_id: u64,
    /// The engine id the host expects the text from.
    pub engine: String,
    /// The documents, each naming a range of the request body.
    pub files: Vec<BatchFile>,
}

/// The outcomes of one [`ExtractBatch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExtractBatchResult {
    /// One outcome per input file, in request order.
    pub items: Vec<ExtractOutcome>,
    /// Paths the component read outside the batch. A documents helper reads none: its files arrive
    /// in the body, and an empty list is a truthful answer rather than a missing one.
    pub reads: Vec<ProbeRecord>,
}

/// What became of one document in a batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExtractOutcome {
    /// The document the helper extracted, chunked and enriched: everything the core would
    /// otherwise compute with the extraction stack it may not link (protocol 5, ADR-0064).
    Extracted(ExtractedDocument),
    /// The component does not cover this document; the host falls back to its built-in extractor.
    Declined(String),
    /// The component tried and failed; the host records the reason and falls back for this file.
    Failed(String),
}

/// A document as the helper answers it: the text, the chunks it was cut into and the enrichment
/// the host stores beside them.
///
/// The shapes mirror the core's `FileMapDoc` field for field where they overlap, so a host copies
/// them into a blob instead of re-deriving them. `chunks` travel with the answer because the
/// chunker is the helper's: the core would otherwise cut the text a second time with its own
/// copy of the rules (ADR-0064).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExtractedDocument {
    /// The document's text, exactly as the extracting engine rendered it.
    #[serde(default)]
    pub text: String,
    /// The chunks the text was cut into, in order. Empty when the helper does not chunk.
    #[serde(default)]
    pub chunks: Vec<ExtractedChunk>,
    /// Keywords the helper's enrichment pass found.
    #[serde(default)]
    pub keywords: Vec<ExtractedKeyword>,
    /// Named entities the helper's enrichment pass found.
    #[serde(default)]
    pub entities: Vec<ExtractedEntity>,
    /// The document's summary, when the helper produced one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// ISO 639-3 language codes detected in the document, in the order the detector reported them.
    /// A detector may name a language without reporting a confidence row, so the codes travel
    /// beside [`languages`](Self::languages) rather than being read off them.
    #[serde(default)]
    pub detected_languages: Vec<String>,
    /// Language confidences the detector reported, when it reports them.
    #[serde(default)]
    pub languages: Vec<ExtractedLanguage>,
    /// Pages the document has, 0 for a format that has none.
    #[serde(default)]
    pub pages: u32,
    /// Pages whose text came from OCR, 0 when none did.
    #[serde(default)]
    pub ocr_pages: u32,
    /// Why the document was extracted only in part, in plain words.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// One chunk of an [`ExtractedDocument`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExtractedChunk {
    /// The chunk's text, as stored and searched.
    pub text: String,
    /// What the extracting engine classified the chunk as (`heading`, `table_like`,
    /// `code_block`, …); `None` when it does not classify chunks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// UTF-8 byte offset where the chunk starts in the text (or in the source file, for a
    /// document chunked from its own bytes).
    pub byte_start: u32,
    /// UTF-8 byte offset where the chunk ends.
    pub byte_end: u32,
    /// First source line the chunk covers, 1-based; text sources only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_start: Option<u32>,
    /// Last source line the chunk covers, 1-based.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_end: Option<u32>,
    /// Heading trail the chunk sits under, outermost first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section: Vec<String>,
    /// First page the chunk covers, 1-based; paged formats only (PDF, Office).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_start: Option<u32>,
    /// Last page the chunk covers, 1-based; paged formats only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_end: Option<u32>,
}

/// One keyword an [`ExtractedDocument`] carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExtractedKeyword {
    /// The keyword span.
    pub term: String,
    /// The backend's score (YAKE lower-is-better, RAKE higher-is-better).
    pub score: f32,
    /// The algorithm that scored it (`yake` or `rake`), so the host's blob records the same tag
    /// its built-in path does.
    #[serde(default)]
    pub algorithm: String,
}

/// One named entity an [`ExtractedDocument`] carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExtractedEntity {
    /// The mention exactly as it appeared in the text.
    pub text: String,
    /// Lowercase category name (`person`, `organization`, `date`, …).
    pub category: String,
    /// How many times the mention occurs in the document.
    #[serde(default)]
    pub count: u32,
}

/// One language detected in an [`ExtractedDocument`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ExtractedLanguage {
    /// ISO 639-3 language code.
    pub language: String,
    /// Detector confidence in `[0.0, 1.0]`.
    pub confidence: f64,
}

/// A batch of texts to embed, the retrieval tier's question to a helper.
///
/// The texts travel in the header rather than a body: they are the content, not files to read. A
/// host therefore bounds a batch by the frame cap (`MAX_BATCH_BYTES`) as well as by its text count,
/// and the answer is one vector per text, in the same order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct EmbedBatch {
    /// The configuration generation this batch was built under; a component refuses a batch whose
    /// id does not match the session's `Configure`, so a re-Configure between pipelined calls
    /// cannot be missed.
    #[serde(default)]
    pub config_id: u64,
    /// The engine id the host expects the vectors from: the embedding API the presets run on.
    pub engine: String,
    /// The model, named by the preset the host's configuration selects (`fast`, `balanced`, …), so
    /// both ends resolve the same weights and pooling from the same table.
    pub model: String,
    /// The texts, in the order the host wants vectors back. Empty is a well-formed batch.
    pub texts: Vec<String>,
}

/// The vectors of one [`EmbedBatch`].
///
/// Not `Eq`: vectors are `f32` and a float has no total equality. The host compares a helper's
/// vectors with its own by [`f32::to_bits`](f32::to_bits), so equal bytes answer equal vectors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct EmbedBatchResult {
    /// The model the vectors came from, echoed so the host refuses an answer for another model
    /// instead of writing vectors into the wrong space.
    pub model: String,
    /// The length of every vector, the model's dimension.
    pub dimensions: u32,
    /// One vector per input text, in request order. Empty only for an empty batch.
    pub vectors: Vec<Vec<f32>>,
    /// Paths the component read outside the batch. A semantic helper reads none: its texts arrive
    /// in the header, and an empty list is a truthful answer rather than a missing one.
    pub reads: Vec<ProbeRecord>,
}

/// A cross-encoder rerank batch: one query scored against the documents the host already fused.
///
/// The helper computes scores only. The host keeps the fusion, the order it will keep and the
/// truncation, so a helper can be swapped for the in-process reranker without moving a ranking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RerankBatch {
    /// The configuration generation this batch was built under; a component refuses a batch whose
    /// id does not match the session's `Configure`.
    #[serde(default)]
    pub config_id: u64,
    /// The engine id the host expects the scores from: the reranker API the presets run on.
    pub engine: String,
    /// The reranker preset the host's configuration selects (`bge-reranker-base`, …).
    pub model: String,
    /// The search query the documents are scored against.
    pub query: String,
    /// The documents to score, in the order the host wants scores back.
    pub documents: Vec<String>,
    /// How many of the best documents the host will keep. A hint: the host truncates.
    #[serde(default)]
    pub top: u32,
}

/// One scored document of a [`RerankBatch`]: its position in the request and its score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RerankHit {
    /// Index into the batch's `documents`.
    pub index: u32,
    /// The cross-encoder score; higher is better.
    pub score: f32,
}

/// The best [`RerankBatch`] documents, best first.
///
/// Not `Eq`: scores are `f32`. The host compares them by [`f32::to_bits`](f32::to_bits), so equal
/// bytes rank equally.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct RerankResult {
    /// The preset the scores came from, echoed so the host refuses an answer for another model.
    pub model: String,
    /// The scored documents, best first; at most the batch's `top`.
    pub hits: Vec<RerankHit>,
    /// Paths the component read outside the batch. A semantic helper reads none.
    pub reads: Vec<ProbeRecord>,
}

/// A named-entity recognition batch: one document text and the backend settings the host chose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct NerBatch {
    /// The configuration generation this batch was built under; a component refuses a batch whose
    /// id does not match the session's `Configure`.
    #[serde(default)]
    pub config_id: u64,
    /// The engine id the host expects entities from.
    pub engine: String,
    /// Override the backend's default model, when the host's configuration sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Entity categories to surface; empty uses the backend's default set.
    #[serde(default)]
    pub categories: Vec<String>,
    /// Caller-supplied zero-shot labels.
    #[serde(default)]
    pub custom_labels: Vec<String>,
    /// The document text to run NER over.
    pub text: String,
}

/// One named entity found by a [`NerBatch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct NerEntity {
    /// The mention exactly as it appeared in the text.
    pub text: String,
    /// Lowercase category name (`person`, `organization`, …), or a custom label.
    pub category: String,
    /// UTF-8 byte offset where the mention starts.
    pub start: u32,
    /// UTF-8 byte offset where the mention ends (exclusive).
    pub end: u32,
    /// Backend confidence in `[0.0, 1.0]`, when the backend reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

/// The entities a [`NerBatch`] found, in the backend's order.
///
/// Not `Eq`: confidences are `f32`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct NerResult {
    /// The model override echoed back, so the host can refuse an answer for another model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The entities found.
    pub entities: Vec<NerEntity>,
    /// Paths the component read outside the batch. A semantic helper reads none.
    pub reads: Vec<ProbeRecord>,
}

/// A tokenizer batch: texts whose o200k token counts the helper answers.
///
/// The texts travel in the header, like an embedding batch, so the host bounds a batch by the frame
/// cap and splits it into chunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct TokenizeBatch {
    /// The configuration generation this batch was built under; a component refuses a batch whose
    /// id does not match the session's `Configure`.
    #[serde(default)]
    pub config_id: u64,
    /// The engine id the host expects counts from.
    pub engine: String,
    /// The texts, in the order the host wants counts back. Empty is a well-formed batch.
    pub texts: Vec<String>,
}

/// One token count per [`TokenizeBatch`] text, in request order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct TokenizeResult {
    /// The counts, one per input text.
    pub counts: Vec<u64>,
    /// Paths the component read outside the batch. A semantic helper reads none.
    pub reads: Vec<ProbeRecord>,
}

/// The corpus a module resolver answers over: the repository's indexed Python sources.
///
/// A module resolver cannot answer from one file: whether `import a.b` names a file depends on
/// every module the repository holds. The host sends the corpus once per session instead of
/// repeating it on every batch, and a session restart replays it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ModuleIndex {
    /// Repository-relative, forward-slashed paths of the indexed Python sources (`.py`/`.pyi`).
    pub files: Vec<String>,
}

/// A batch of import lookups: the question the cross-file stitch asks a component, and the one a
/// per-file resolver cannot answer.
///
/// One batch answers `SpecifierResolver::resolve` for every lookup, and
/// `SpecifierResolver::resolve_submodule` for the lookups that set [`ModuleItem::submodule`]; both
/// return a single file. The engine's other module seam — `ModuleTarget` with several files per
/// target, and the external and unresolved verdicts a Go package or a Terraform module directory
/// needs — is not on this wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ModuleBatch {
    /// The configuration generation this batch was built under; a component refuses a batch whose
    /// id does not match the session's `Configure`.
    #[serde(default)]
    pub config_id: u64,
    /// The engine id the host expects the targets from.
    pub engine: String,
    /// The lookups, in the order the stitch made them.
    pub lookups: Vec<ModuleItem>,
}

/// One import lookup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ModuleItem {
    /// Repository-relative path of the file that holds the import.
    pub importer: String,
    /// The specifier exactly as the extractor recorded it: `a.b`, `..pkg`, `views`, `@scope/m`.
    pub specifier: String,
    /// The name a `from` import binds, when the extractor recorded one. Required with `submodule`;
    /// ignored otherwise.
    #[serde(default)]
    pub imported: Option<String>,
    /// Resolve `imported` as a submodule of the module `specifier` names, rather than the specifier
    /// itself: a Python `from . import views` imports `views.py`. Only Python has this shape. A
    /// submodule lookup without `imported` names nothing and is refused by the host.
    #[serde(default)]
    pub submodule: bool,
    /// The file the module named by `specifier` resolved to, when the host already knows it: a
    /// submodule lookup starts from the package file rather than from the specifier alone. Read only
    /// when `submodule` is set.
    #[serde(default)]
    pub package: Option<String>,
}

/// The lookups' answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ModuleBatchResult {
    /// One target per lookup, in request order: the repository-relative file the lookup names, or
    /// `None` when it names nothing the host may use. `None` is an answer, never an omission: the
    /// host refuses a list whose length differs from the request, because an omitted element cannot
    /// be told from a miss.
    pub targets: Vec<Option<String>>,
    /// Every repository-relative path the component consulted — files and directory listings, on a
    /// hit or a miss. `""` is the repository root, and a directory is an entry in its own right: a
    /// listing decides later lookups, so dropping either makes an incremental re-stitch miss a new
    /// top-level module. The host folds the list into the stitch's probe set; a non-empty batch that
    /// answers with no reads is refused, because an answer that reports no inputs cannot be
    /// re-checked, while an empty batch has nothing to report.
    pub reads: Vec<String>,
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
    /// The core tier these facts supersede (the component's own identity is `engine_tag` and the
    /// batch's engine id). A component provides facts where the core would have run this tier, so
    /// the core can stamp the blob's `ResolveEngine` replacement consistently.
    #[serde(default)]
    pub supersedes: Option<WireEngine>,
    /// The engine tag, `<component>@<version>`, so the cache key changes exactly when the
    /// component does.
    #[serde(default)]
    pub engine_tag: Option<String>,
    /// Why the preferred engine did not produce them: `timeout`, `node_cap`, `non_utf8`, `error`,
    /// `unsupported`, `unavailable` (a component that is missing or incompatible) or `memory` (a
    /// helper killed for exceeding its budget).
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

/// A resolution tier the core knows, the wire form of its `ResolveEngine`: a component's facts
/// replace the tier named by [`WireFileFacts::supersedes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum WireEngine {
    /// oxc scopes joined to imports and exports (JavaScript and TypeScript).
    Oxc,
    /// Stack graphs.
    Stackgraph,
    /// tree-sitter `locals` scope binding.
    Locals,
    /// No engine produced facts for the file.
    None,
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

/// A path a component read outside its batch, and what it saw. The core folds these records into
/// `resolver_io`, so the pair `class` + `seen` mirrors that module's classes and observations.
///
/// The digest bytes follow `resolver_io` exactly, through [`content_digest`], [`listing_digest`]
/// and [`link_digest`]: a `hashed` observation requires a 16-byte digest, and `absent`, `present`
/// and `unstable` carry none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
pub struct ProbeRecord {
    /// The path: repository-relative with forward slashes, or absolute when `absolute` is set.
    pub path: String,
    /// Whether `path` is absolute (a dependency root outside the repository).
    #[serde(default)]
    pub absolute: bool,
    /// How the component reached the path.
    pub class: ProbeClass,
    /// What it observed there.
    pub seen: ProbeSeen,
    /// When `seen` is `hashed`, 16 bytes from blake3-256: a file's content bytes; a directory's
    /// sorted entries, each name's bytes followed by `[is_dir, 0]`; or a symlink target's bytes.
    /// `None` for every other observation.
    #[serde(default)]
    pub digest: Option<Vec<u8>>,
}

impl ProbeRecord {
    /// The 16-byte digest of a `hashed` observation, or `None` for any other observation or a
    /// digest of another length.
    pub fn hashed_digest(&self) -> Option<[u8; 16]> {
        if self.seen != ProbeSeen::Hashed {
            return None;
        }
        <[u8; 16]>::try_from(self.digest.as_deref()?).ok()
    }
}

/// How a component reached a path outside its batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProbeClass {
    /// A regular file read.
    File,
    /// A directory listing.
    Directory,
    /// A canonicalised path (`realpath`).
    Canonical,
    /// A symlink followed.
    Link,
}

/// What a component observed at a [`ProbeRecord`]'s path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProbeSeen {
    /// The path does not exist.
    Absent,
    /// The path exists but was not read for content.
    Present,
    /// The content or listing was read; `digest` carries the hash.
    Hashed,
    /// The path changed while it was being read, so the observation proves nothing.
    Unstable,
}

/// The 16-byte digest of a file's content, as `resolver_io` records it: the first 16 bytes of its
/// blake3-256 hash.
pub fn content_digest(bytes: &[u8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    out.copy_from_slice(&blake3::hash(bytes).as_bytes()[..16]);
    out
}

/// The digest of a directory listing: the names and directory flags, sorted, each name's bytes
/// followed by `[is_dir, 0]`, then the first 16 bytes of blake3-256.
pub fn listing_digest(entries: &[(String, bool)]) -> [u8; 16] {
    let mut entries = entries.to_vec();
    entries.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    for (name, is_dir) in entries {
        hasher.update(name.as_bytes());
        hasher.update(&[u8::from(is_dir), 0]);
    }
    let mut out = [0u8; 16];
    out.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    out
}

/// The digest of a symlink target or canonicalised path: the target's bytes, then the first 16
/// bytes of blake3-256.
pub fn link_digest(target: &str) -> [u8; 16] {
    content_digest(target.as_bytes())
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
