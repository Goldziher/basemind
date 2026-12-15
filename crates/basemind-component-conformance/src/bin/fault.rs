//! A component that misbehaves on request, so the conformance suite can prove each case fires.
//!
//! The behaviour is selected by `BASEMIND_COMPONENT_FAULT`. An environment variable is the channel
//! because a real host starts a sidecar with its environment cleared to alef's allowlist, which
//! does not name it: an installed component can only ever run the `ok` default, and only a test —
//! which spawns the binary itself, or passes the variable through its host's `env_passthrough` —
//! can ask for a fault. An unrecognised value exits 2 instead of falling back to `ok`, because a
//! mistyped fault that quietly behaves would make the suite pass for the wrong reason.
//!
//! `BASEMIND_COMPONENT_FAULT_ID` overrides the component id the binary describes itself as, so a
//! host test can run two of these in one supervisor under two installed identities. It never
//! reaches an installed component for the same reason the fault variable never does.
//!
//! This binary is test-only: it answers nothing useful and is never packaged into a release.

use std::sync::Mutex;
use std::time::Duration;

use basemind_component_protocol::producer;
use basemind_component_protocol::{
    BasemindComponent, Capability, ComponentCallError, Describe, EmbedBatchResult, ExtractBatchResult, ExtractOutcome,
    ExtractedChunk, ExtractedDocument, FileOutcome, ModuleBatchResult, PROTOCOL_VERSION, ProbeClass, ProbeRecord,
    ProbeSeen, Request, ResolveBatchResult, Response, VectorCleared, VectorDeleteResult, VectorLexed, VectorPresented,
    VectorSearchResult, VectorStamped, VectorStatsResult, VectorUpsertResult, content_digest, decode_request,
    encode_describe, encode_response,
};

/// The variable that selects a fault.
const FAULT_ENV: &str = "BASEMIND_COMPONENT_FAULT";

/// The variable that overrides the component id this binary describes itself as. A host test runs
/// two of these side by side, one faulting and one healthy, and the host keys its sessions by
/// component id and checks each child's `Describe` against the identity it installed, so the two
/// processes need two ids.
const ID_ENV: &str = "BASEMIND_COMPONENT_FAULT_ID";

/// The component id this binary describes itself as.
const COMPONENT: &str = "fault";

/// The id `lie_identity` describes instead.
const IMPOSTOR: &str = "fault-impostor";

/// The protocol version `lie_protocol` declares instead.
const LYING_PROTOCOL: u16 = 99;

/// The protocol version `protocol_v7` declares: the one this protocol just left, so the host's
/// equality rule is proven against a component a real install could still hold.
const PREVIOUS_PROTOCOL: u16 = 7;

/// The protocol version `protocol_v6` declares: one release further behind, so a component that
/// skipped the version just left is refused by the same rule.
const OLD_PROTOCOL: u16 = 6;

/// The protocol version `protocol_v5` declares: three releases behind, so a component that skipped
/// two is refused by the same rule rather than a different one.
const OLDEST_PROTOCOL: u16 = 5;

/// The one path `ok` claims to have read outside the batch, so a test can assert the answer
/// reports its inputs.
const OK_READ: &str = "vendor/stub.py";

/// The width of the vector the `ok` component answers for every text: small enough to read in a
/// failure, and not any real preset's.
const FAULT_DIMENSIONS: u32 = 2;

/// How much `leak` allocates and keeps.
const LEAK_BYTES: usize = 256 * 1024 * 1024;

/// How long `hang` sleeps: longer than any deadline a test would set, so a test that returns at all
/// did so because its own bound fired.
const HANG: Duration = Duration::from_secs(600);

/// The exit code `crash` leaves behind.
const CRASH_CODE: i32 = 7;

/// What the binary does to every call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// Answer deterministically, reporting one read path.
    Ok,
    /// Exit the process on the first call.
    Crash,
    /// Sleep far past any deadline on the first call.
    Hang,
    /// Allocate and touch [`LEAK_BYTES`] on the first call, then answer.
    Leak,
    /// Answer a payload that is not an encoded [`Response`].
    Garbage,
    /// Describe a component id the manifest does not name.
    LieIdentity,
    /// Describe a protocol version the host does not speak.
    LieProtocol,
    /// Describe the protocol version the host spoke last, which the host must refuse too.
    ProtocolV7,
    /// Describe a protocol version one release further behind the host's.
    ProtocolV6,
    /// Describe a protocol version three releases behind the host's.
    ProtocolV5,
}

impl Fault {
    /// The fault the environment selects, `Ok` when it names none.
    fn from_env() -> Result<Self, String> {
        let value = match std::env::var(FAULT_ENV) {
            Err(std::env::VarError::NotPresent) => return Ok(Self::Ok),
            Ok(value) => value,
            Err(std::env::VarError::NotUnicode(_)) => return Err(format!("{FAULT_ENV} is not UTF-8")),
        };
        match value.as_str() {
            "ok" => Ok(Self::Ok),
            "crash" => Ok(Self::Crash),
            "hang" => Ok(Self::Hang),
            "leak" => Ok(Self::Leak),
            "garbage" => Ok(Self::Garbage),
            "lie_identity" => Ok(Self::LieIdentity),
            "lie_protocol" => Ok(Self::LieProtocol),
            "protocol_v7" => Ok(Self::ProtocolV7),
            "protocol_v6" => Ok(Self::ProtocolV6),
            "protocol_v5" => Ok(Self::ProtocolV5),
            other => Err(format!(
                "{FAULT_ENV}={other:?} is not a fault; accepted: ok, crash, hang, leak, garbage, lie_identity, lie_protocol, protocol_v7, protocol_v6, protocol_v5"
            )),
        }
    }
}

struct FaultComponent {
    fault: Fault,
    /// What `leak` allocated, kept for the process's lifetime so a test can measure it.
    ballast: Mutex<Vec<u8>>,
}

impl FaultComponent {
    fn new(fault: Fault) -> Self {
        Self {
            fault,
            ballast: Mutex::new(Vec::new()),
        }
    }

    /// Allocate [`LEAK_BYTES`] and commit every page. `vec![0; n]` alone hands back zeroed pages the
    /// allocator never touches, so the resident set would not grow and the test would measure
    /// nothing.
    fn leak(&self) {
        let mut ballast = self.ballast.lock().expect("the ballast lock");
        if !ballast.is_empty() {
            return;
        }
        let mut block = vec![0_u8; LEAK_BYTES];
        for page in block.iter_mut().step_by(4096) {
            *page = 1;
        }
        *ballast = block;
    }

    /// The deterministic answer to `request`, derived from the body so a determinism case sees the
    /// same bytes twice.
    fn answer(&self, request: &Request, body: &[u8]) -> Response {
        match request {
            Request::Configure(_) => Response::Configured,
            Request::Index(_) => Response::Indexed,
            Request::Shutdown => Response::ShuttingDown,
            Request::Rerank(batch) => Response::Reranked(basemind_component_protocol::RerankResult {
                model: batch.model.clone(),
                hits: batch
                    .documents
                    .iter()
                    .enumerate()
                    .map(|(index, _)| basemind_component_protocol::RerankHit {
                        index: u32::try_from(index).unwrap_or(u32::MAX),
                        score: 0.0,
                    })
                    .collect(),
                reads: Vec::new(),
            }),
            Request::Resolve(batch) => Response::Resolved(ResolveBatchResult {
                items: batch
                    .files
                    .iter()
                    .map(|file| {
                        FileOutcome::Declined(format!("fault declines {} over {} body bytes", file.path, body.len()))
                    })
                    .collect(),
                reads: vec![read_record()],
            }),
            Request::ResolveModule(batch) => Response::Modules(ModuleBatchResult {
                targets: vec![None; batch.lookups.len()],
                reads: vec![OK_READ.to_string()],
            }),
            Request::Extract(batch) => Response::Extracted(ExtractBatchResult {
                items: batch
                    .files
                    .iter()
                    .map(|file| {
                        // A well-formed answer, so a host that stores it is exercising the same path a
                        // real helper's answer takes.
                        let text = format!("fault stub for {} over {} body bytes", file.path, body.len());
                        ExtractOutcome::Extracted(ExtractedDocument {
                            chunks: vec![ExtractedChunk {
                                byte_start: 0,
                                byte_end: u32::try_from(text.len()).unwrap_or(u32::MAX),
                                text: text.clone(),
                                source: None,
                                line_start: Some(1),
                                line_end: Some(1),
                                section: Vec::new(),
                                page_start: None,
                                page_end: None,
                            }],
                            text,
                            keywords: Vec::new(),
                            entities: Vec::new(),
                            summary: None,
                            detected_languages: Vec::new(),
                            languages: Vec::new(),
                            pages: 0,
                            ocr_pages: 0,
                            warnings: Vec::new(),
                        })
                    })
                    .collect(),
                reads: vec![read_record()],
            }),
            Request::Embed(batch) => Response::Embedded(EmbedBatchResult {
                model: batch.model.clone(),
                // Two dimensions of a constant vector per text: well formed, and obviously not a
                // real model's answer, so a host that trusted it would be caught.
                dimensions: FAULT_DIMENSIONS,
                vectors: vec![vec![0.5; FAULT_DIMENSIONS as usize]; batch.texts.len()],
                reads: vec![read_record()],
            }),
            // The vector-store operations are answered as emptily as the rest: the fault component
            // owns no dataset, so its answers prove the wire shape travels, never a store.
            Request::VectorUpsert(batch) => Response::VectorUpserted(VectorUpsertResult {
                rows: u32::try_from(batch.rows.len()).unwrap_or(u32::MAX),
            }),
            Request::VectorSearch(_) => Response::VectorSearched(VectorSearchResult { hits: Vec::new() }),
            Request::VectorDelete(batch) => Response::VectorDeleted(VectorDeleteResult {
                deleted: u64::try_from(batch.keys.len()).unwrap_or(u64::MAX),
            }),
            Request::VectorStats(batch) => Response::VectorStated(VectorStatsResult {
                dim: batch.store.dim,
                model: batch.store.model.clone(),
                rows: 0,
                store_version: 0,
            }),
            Request::VectorPresent(_) => Response::VectorPresented(VectorPresented { present: Vec::new() }),
            Request::VectorStamps(_) => Response::VectorStamped(VectorStamped { stamps: Vec::new() }),
            Request::VectorClear(_) => Response::VectorCleared(VectorCleared { deleted: 0 }),
            Request::VectorLexical(_) => Response::VectorLexed(VectorLexed { hits: Vec::new() }),
            // Named entities and token counts are answered as emptily as the vector operations: the
            // fault component owns no model, so these prove the wire shape travels and nothing more.
            Request::Ner(batch) => Response::Nered(basemind_component_protocol::NerResult {
                model: batch.model.clone(),
                entities: Vec::new(),
                reads: Vec::new(),
            }),
            Request::Tokenize(batch) => Response::Tokenized(basemind_component_protocol::TokenizeResult {
                counts: vec![0; batch.texts.len()],
                reads: Vec::new(),
            }),
        }
    }
}

/// The read `ok` reports: the path, the class and a digest, so the host's probe set is exercised.
fn read_record() -> ProbeRecord {
    ProbeRecord {
        path: OK_READ.to_string(),
        absolute: false,
        class: ProbeClass::File,
        seen: ProbeSeen::Hashed,
        digest: Some(content_digest(b"the fault component's stub").to_vec()),
    }
}

impl BasemindComponent for FaultComponent {
    fn describe(&self) -> Result<Vec<u8>, ComponentCallError> {
        let describe = Describe {
            component: match self.fault {
                Fault::LieIdentity => IMPOSTOR.to_string(),
                _ => std::env::var(ID_ENV).unwrap_or_else(|_| COMPONENT.to_string()),
            },
            version: env!("CARGO_PKG_VERSION").to_string(),
            input_hash: String::new(),
            protocol: match self.fault {
                Fault::LieProtocol => LYING_PROTOCOL,
                Fault::ProtocolV7 => PREVIOUS_PROTOCOL,
                Fault::ProtocolV6 => OLD_PROTOCOL,
                Fault::ProtocolV5 => OLDEST_PROTOCOL,
                _ => PROTOCOL_VERSION,
            },
            capabilities: vec![Capability {
                capability: "resolve.file".to_string(),
                languages: Vec::new(),
                engine: "fault".to_string(),
                engine_version: env!("CARGO_PKG_VERSION").to_string(),
            }],
        };
        encode_describe(&describe).map_err(|error| ComponentCallError::new(error.to_string()))
    }

    fn call(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, ComponentCallError> {
        match self.fault {
            Fault::Crash => std::process::exit(CRASH_CODE),
            Fault::Hang => std::thread::sleep(HANG),
            Fault::Leak => self.leak(),
            Fault::Garbage => return Ok(b"not an encoded `Response`".to_vec()),
            Fault::Ok
            | Fault::LieIdentity
            | Fault::LieProtocol
            | Fault::ProtocolV7
            | Fault::ProtocolV6
            | Fault::ProtocolV5 => {}
        }
        let request = decode_request(header).map_err(|error| ComponentCallError::new(error.to_string()))?;
        let response = self.answer(&request, body);
        encode_response(&response).map_err(|error| ComponentCallError::new(error.to_string()))
    }
}

fn main() {
    let fault = Fault::from_env().unwrap_or_else(|error| {
        eprintln!("basemind-component-fault: {error}");
        std::process::exit(2);
    });
    if let Err(error) = producer::serve_stdio(&FaultComponent::new(fault)) {
        // Alef inherits stderr; a sidecar prints why it stopped and exits nonzero so the host
        // reaps it rather than keeping a broken connection.
        eprintln!("basemind-component-fault: {error}");
        std::process::exit(1);
    }
}
