//! An in-process fake sidecar: a [`BasemindComponent`] served through the same encode/decode path
//! the real protocol uses, with scripted faults. The supervisor's crash, hang, identity, memory and
//! restart paths are deterministic against it, and #852's fault injection (a real misbehaving
//! binary) stays out of this unit test.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use basemind_component_protocol::{
    BatchFile, Describe, EmbedBatchResult, ExtractBatchResult, ExtractOutcome, ExtractedChunk, ExtractedDocument,
    FileOutcome, ModuleBatchResult, ModuleItem, NerEntity, NerResult, PROTOCOL_VERSION, ProbeRecord, Request,
    ResolveBatchResult, Response, TokenizeResult, WireEngine, WireFileFacts, decode_request, encode_response,
};

use super::sidecar::{OpenRequest, Sidecar};
use super::{HelperOpener, HostError};

/// The width of the vector the fake answers for every text: small enough to read in a failure.
const FAKE_DIMENSIONS: u32 = 2;

/// The value the fake puts in every component of its vectors.
const FAKE_VECTOR: f32 = 0.5;

/// One scripted answer.
pub(super) enum Script {
    /// Answer normally.
    Answer,
    /// Die before answering.
    Crash,
    /// Stay silent for the given time (longer than the test's deadline, so the supervisor kills it).
    Hang(Duration),
}

/// The behaviour the fake children share, and the counts the tests assert on.
#[derive(Default)]
pub(super) struct FakeControl {
    pub(super) describe: Mutex<Option<Describe>>,
    pub(super) script: Mutex<VecDeque<Script>>,
    pub(super) rss_mb: Mutex<Option<u64>>,
    pub(super) reads: Mutex<Vec<ProbeRecord>>,
    pub(super) opens: AtomicUsize,
    pub(super) stops: AtomicUsize,
    pub(super) alive: AtomicUsize,
    pub(super) configures: AtomicUsize,
    pub(super) batches: Mutex<Vec<usize>>,
    pub(super) threads: Mutex<Vec<u16>>,
    /// One entry per `Index` received: how many files it carried.
    pub(super) indexes: Mutex<Vec<usize>>,
    /// The lookups of the last `ResolveModule` batch.
    pub(super) module_lookups: Mutex<Vec<ModuleItem>>,
    /// The targets this fake answers a module batch with, in order.
    pub(super) module_targets: Mutex<Vec<Option<String>>>,
}

impl FakeControl {
    pub(super) fn with_describe(describe: Describe) -> Arc<Self> {
        let control = Self::default();
        *control.describe.lock().unwrap_or_else(PoisonError::into_inner) = Some(describe);
        Arc::new(control)
    }

    pub(super) fn script(&self, entries: impl IntoIterator<Item = Script>) {
        let mut script = self.script.lock().unwrap_or_else(PoisonError::into_inner);
        script.clear();
        script.extend(entries);
    }

    pub(super) fn set_rss_mb(&self, mb: Option<u64>) {
        *self.rss_mb.lock().unwrap_or_else(PoisonError::into_inner) = mb;
    }

    pub(super) fn set_reads(&self, reads: Vec<ProbeRecord>) {
        *self.reads.lock().unwrap_or_else(PoisonError::into_inner) = reads;
    }

    pub(super) fn alive(&self) -> usize {
        self.alive.load(Ordering::Acquire)
    }

    pub(super) fn opens(&self) -> usize {
        self.opens.load(Ordering::Acquire)
    }

    pub(super) fn batch_sizes(&self) -> Vec<usize> {
        self.batches.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(super) fn thread_budgets(&self) -> Vec<u16> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Opens fake children over one [`FakeControl`].
pub(super) struct FakeOpener {
    pub(super) control: Arc<FakeControl>,
}

impl HelperOpener for FakeOpener {
    fn open(&self, request: &OpenRequest<'_>) -> Result<Box<dyn Sidecar>, HostError> {
        self.control.opens.fetch_add(1, Ordering::AcqRel);
        self.control.alive.fetch_add(1, Ordering::AcqRel);
        if request.configure.is_some() {
            self.control.configures.fetch_add(1, Ordering::AcqRel);
        }
        let described = self
            .control
            .describe
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| describe(&request.installed.component, &request.installed.version));
        Ok(Box::new(FakeSidecar {
            control: Arc::clone(&self.control),
            described,
            stopped: AtomicBool::new(false),
        }))
    }
}

struct FakeSidecar {
    control: Arc<FakeControl>,
    described: Describe,
    stopped: AtomicBool,
}

impl Sidecar for FakeSidecar {
    fn describe(&self) -> Result<Describe, HostError> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(HostError::Transport {
                component: "fake".to_owned(),
                detail: "the fake child is stopped".to_owned(),
            });
        }
        Ok(self.described.clone())
    }

    fn invoke(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, HostError> {
        // A killed child answers nothing, whatever the script still holds: two calls in flight on
        // one child both fail when it dies.
        if self.stopped.load(Ordering::Acquire) {
            return Err(HostError::Transport {
                component: "fake".to_owned(),
                detail: "the fake child is stopped".to_owned(),
            });
        }
        let scripted = self
            .control
            .script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front();
        match scripted.unwrap_or(Script::Answer) {
            Script::Crash => {
                self.die();
                Err(HostError::Transport {
                    component: "fake".to_owned(),
                    detail: "the fake child crashed".to_owned(),
                })
            }
            Script::Hang(duration) => {
                let until = Instant::now() + duration;
                while Instant::now() < until {
                    if self.stopped.load(Ordering::Acquire) {
                        return Err(HostError::Transport {
                            component: "fake".to_owned(),
                            detail: "the fake child was killed while hanging".to_owned(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(HostError::Transport {
                    component: "fake".to_owned(),
                    detail: "the fake child never answered".to_owned(),
                })
            }
            Script::Answer => self.answer(header, body),
        }
    }

    fn restart_count(&self) -> u32 {
        0
    }

    fn rss_mb(&self) -> Option<u64> {
        *self.control.rss_mb.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        self.die();
    }
}

impl FakeSidecar {
    fn die(&self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            self.control.alive.fetch_sub(1, Ordering::AcqRel);
            self.control.stops.fetch_add(1, Ordering::AcqRel);
        }
    }

    fn answer(&self, header: &[u8], body: &[u8]) -> Result<Vec<u8>, HostError> {
        let request = decode_request(header)?;
        let batch = match request {
            Request::Resolve(batch) => batch,
            Request::Index(index) => {
                self.control
                    .indexes
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(index.files.len());
                return Ok(encode_response(&Response::Indexed)?);
            }
            Request::ResolveModule(batch) => {
                *self
                    .control
                    .module_lookups
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = batch.lookups;
                let targets = self
                    .control
                    .module_targets
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                return Ok(encode_response(&Response::Modules(ModuleBatchResult {
                    targets,
                    reads: vec!["pkg".to_owned()],
                }))?);
            }
            Request::Extract(batch) => {
                self.control
                    .batches
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(batch.files.len());
                let items = batch
                    .files
                    .iter()
                    .map(|file| {
                        let text = format!("text of {}", file.path);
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
                    .collect();
                return Ok(encode_response(&Response::Extracted(ExtractBatchResult {
                    items,
                    reads: Vec::new(),
                }))?);
            }
            Request::Embed(batch) => {
                self.control
                    .batches
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(batch.texts.len());
                return Ok(encode_response(&Response::Embedded(EmbedBatchResult {
                    model: batch.model.clone(),
                    dimensions: FAKE_DIMENSIONS,
                    vectors: vec![vec![FAKE_VECTOR; FAKE_DIMENSIONS as usize]; batch.texts.len()],
                    reads: Vec::new(),
                }))?);
            }
            Request::Ner(batch) => {
                let entities = batch
                    .text
                    .find("Ada")
                    .map(|start| {
                        let start = u32::try_from(start).unwrap_or(u32::MAX);
                        vec![NerEntity {
                            text: "Ada".to_owned(),
                            category: "person".to_owned(),
                            start,
                            end: start.saturating_add(3),
                            confidence: Some(0.5),
                        }]
                    })
                    .unwrap_or_default();
                return Ok(encode_response(&Response::Nered(NerResult {
                    model: batch.model.clone(),
                    entities,
                    reads: Vec::new(),
                }))?);
            }
            Request::Tokenize(batch) => {
                let counts = batch
                    .texts
                    .iter()
                    .map(|text| u64::try_from(text.len()).unwrap_or(u64::MAX))
                    .collect();
                return Ok(encode_response(&Response::Tokenized(TokenizeResult {
                    counts,
                    reads: Vec::new(),
                }))?);
            }
            _ => return Ok(encode_response(&Response::Configured)?),
        };
        self.control
            .batches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(batch.files.len());
        self.control
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(batch.threads);
        let items = batch
            .files
            .iter()
            .map(|file| FileOutcome::Facts(Box::new(facts(file, body.len()))))
            .collect();
        let reads = self
            .control
            .reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        Ok(encode_response(&Response::Resolved(ResolveBatchResult {
            items,
            reads,
        }))?)
    }
}

fn facts(file: &BatchFile, _body_len: usize) -> WireFileFacts {
    WireFileFacts {
        language: file.language.clone(),
        precise: true,
        // Echo the request path so a test can prove each answer reached its own request.
        dialect: file.path.clone(),
        supersedes: Some(WireEngine::Stackgraph),
        engine_tag: Some("fake@0.36.0".to_owned()),
        degraded: None,
        intra: Vec::new(),
        imports: Vec::new(),
        exports: vec![basemind_component_protocol::WireExportEdge {
            name: "exported".to_owned(),
            name_start: 0,
        }],
        reexports: Vec::new(),
    }
}

/// A description matching an install of `component` at `version`.
pub(super) fn describe(component: &str, version: &str) -> Describe {
    Describe {
        component: component.to_owned(),
        version: version.to_owned(),
        input_hash: String::new(),
        protocol: PROTOCOL_VERSION,
        capabilities: Vec::new(),
    }
}
