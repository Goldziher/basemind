//! The engine-facing value: a component helper behind [`FileResolver`], the same seam the built-in
//! engines implement (#847, ADR-0063).
//!
//! One `resolve` call is a batch of one, which is right for the seam as it stands: the resolve pass
//! calls the trait per file through its cache and groups cache-misses itself. [`resolve_many`] is the
//! batch entry point for a caller that owns a whole pass's files; it sends one call per 256-file /
//! 8 MiB chunk. Neither path changes the resolve cache key: the facts carry the language the caller
//! asked for, exactly as `resolve_source` requires.
//!
//! [`resolve_many`]: HelperProxy::resolve_many

use std::path::{Path, PathBuf};
use std::sync::Arc;

use basemind_component_protocol::{FileOutcome, ProbeClass, ProbeRecord, ProbeSeen, WireEngine, WireFileFacts};
use basemind_engine::intel::file_resolver::{
    ExternalClass, ExternalObservation, ExternalSeen, FileResolver, ResolveRequest, note_external_read,
};
use basemind_engine::intel::model::{
    DegradedReason, ExportEdge, FileResolvedRefs, ImportEdge, NamedReexport, ReexportEdge, ResolveEngine, ResolvedEdge,
};
use basemind_engine::intel::module_seam::{ModuleAnswer, ModuleResolver};
use basemind_engine::path::RelPath;

use super::supervisor::{BatchInput, ModuleLookup, Supervisor};

/// The install command a fallback reason ends with, up to the component id.
///
/// It is the one place a reason spells the component, so the daemon reads the id back through
/// [`component_in_reason`] to know what to install (#850); the message and the parser share the
/// constant, so rewording one cannot silently stop the other.
pub(crate) const INSTALL_HINT: &str = "basemind component install ";

/// The component id a fallback reason names, or `None` when it carries no install command.
// A build without the daemon has no reader for this; the parser lives beside the message it reads.
#[cfg_attr(not(all(feature = "comms", any(unix, windows))), allow(dead_code))]
pub(crate) fn component_in_reason(reason: &str) -> Option<String> {
    let start = reason.find(INSTALL_HINT)? + INSTALL_HINT.len();
    let name: String = reason[start..]
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The reason a lookup fell back to the built-in engine, worded for the answer that carries it: it
/// names the component, and ends with the fix. A reason that already names one (the install
/// command, or a limit to raise) keeps it; any other failure gets the install command, which
/// repairs a missing or corrupt copy and is how the daemon learns what to install.
pub(crate) fn fallback_notice(component: &str, reason: String) -> String {
    let named = if reason.contains(&format!("`{component}`")) {
        reason
    } else {
        format!("component `{component}`: {reason}")
    };
    let fixed = named.contains(INSTALL_HINT)
        || named.contains(super::RAISE_MEMORY_FIX)
        || named.contains(super::RAISE_DEADLINE_FIX);
    if fixed {
        named
    } else {
        format!("{named}; install it with `{INSTALL_HINT}{component}`")
    }
}

/// A component helper as a [`FileResolver`].
pub struct HelperProxy {
    supervisor: Arc<Supervisor>,
    component: String,
    engine: String,
}

impl HelperProxy {
    /// Resolve through `component`'s helper, expecting `engine`'s facts.
    #[must_use]
    pub fn new(supervisor: Arc<Supervisor>, component: impl Into<String>, engine: impl Into<String>) -> Self {
        Self {
            supervisor,
            component: component.into(),
            engine: engine.into(),
        }
    }

    /// The component id this proxy serves.
    #[must_use]
    pub fn component(&self) -> &str {
        &self.component
    }

    /// The engine those facts come from.
    #[must_use]
    pub fn engine(&self) -> &str {
        &self.engine
    }

    /// Resolve a whole pass's files in as few helper calls as the batch limits allow.
    ///
    /// Returns one record per request, in order. `reads` reports the paths the helper read outside
    /// its batches, folded into the open resolver recording so the incremental re-stitch stays
    /// exact.
    pub fn resolve_many(&self, requests: &[ResolveRequest<'_>]) -> Vec<FileResolvedRefs> {
        let inputs: Vec<BatchInput<'_>> = requests.iter().map(|request| self.input(request)).collect();
        let reply = self.supervisor.resolve(&self.component, &self.engine, &inputs);
        fold_reads(&self.supervisor.options().root, &reply.reads);
        reply
            .items
            .into_iter()
            .zip(requests)
            .map(|(outcome, request)| facts(request.language, outcome))
            .collect()
    }

    fn input<'a>(&self, request: &ResolveRequest<'a>) -> BatchInput<'a> {
        BatchInput {
            path: self.relative(request.path),
            language: request.language,
            source: request.source,
        }
    }

    /// The repository-relative path the wire uses; a path outside the root keeps its absolute form.
    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.supervisor.options().root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

impl FileResolver for HelperProxy {
    fn resolve(&self, request: ResolveRequest<'_>) -> FileResolvedRefs {
        let input = self.input(&request);
        let reply = self
            .supervisor
            .resolve(&self.component, &self.engine, std::slice::from_ref(&input));
        fold_reads(&self.supervisor.options().root, &reply.reads);
        reply.items.into_iter().next().map_or_else(
            || FileResolvedRefs::new(request.language),
            |outcome| facts(request.language, outcome),
        )
    }
}

/// One wire outcome as the engine's facts: declined and failed become degraded, empty facts.
fn facts(language: &str, outcome: FileOutcome) -> FileResolvedRefs {
    match outcome {
        FileOutcome::Facts(wire) => from_wire(language, *wire),
        FileOutcome::Declined(_) => degraded(language, DegradedReason::Unsupported),
        FileOutcome::Failed(reason) => degraded(language, parse_reason(&reason)),
    }
}

/// The engine's degradations, named in the wire's vocabulary.
fn parse_reason(reason: &str) -> DegradedReason {
    match reason {
        "timeout" => DegradedReason::Timeout,
        "node_cap" => DegradedReason::NodeCap,
        "non_utf8" => DegradedReason::NonUtf8,
        "unsupported" => DegradedReason::Unsupported,
        "memory" => DegradedReason::Memory,
        "unavailable" => DegradedReason::Unavailable,
        _ => DegradedReason::Error,
    }
}

fn degraded(language: &str, reason: DegradedReason) -> FileResolvedRefs {
    let mut facts = FileResolvedRefs::new(language);
    facts.degraded_reason = Some(reason);
    facts
}

/// The wire's facts as the engine's record.
fn from_wire(language: &str, wire: WireFileFacts) -> FileResolvedRefs {
    let mut facts = FileResolvedRefs::new(language);
    facts.precise = wire.precise;
    facts.dialect = wire.dialect;
    facts.engine = wire.supersedes.map(engine);
    facts.degraded_reason = wire.degraded.as_deref().map(parse_reason);
    facts.intra = wire
        .intra
        .into_iter()
        .map(|edge| ResolvedEdge {
            use_start: edge.use_start,
            use_end: edge.use_end,
            def_start: edge.def_start,
            def_end: edge.def_end,
        })
        .collect();
    facts.imports = wire
        .imports
        .into_iter()
        .map(|edge| ImportEdge {
            local: edge.local,
            specifier: edge.specifier,
            imported: edge.imported,
            is_type: edge.is_type,
            local_start: edge.local_start,
            module_only: edge.module_only,
        })
        .collect();
    facts.exports = wire
        .exports
        .into_iter()
        .map(|edge| ExportEdge {
            name: edge.name,
            name_start: edge.name_start,
        })
        .collect();
    facts.reexports = wire
        .reexports
        .into_iter()
        .map(|edge| ReexportEdge {
            specifier: edge.specifier,
            specifier_start: edge.specifier_start,
            named: edge.named.map(|named| NamedReexport {
                exported: named.exported,
                imported: named.imported,
            }),
            is_type: edge.is_type,
        })
        .collect();
    facts
}

fn engine(engine: WireEngine) -> ResolveEngine {
    match engine {
        WireEngine::Oxc => ResolveEngine::Oxc,
        WireEngine::Stackgraph => ResolveEngine::Stackgraph,
        WireEngine::Locals => ResolveEngine::Locals,
        WireEngine::None => ResolveEngine::None,
    }
}

/// Fold the helper's out-of-batch reads into the open resolver recording, so a change to one of
/// them re-stitches exactly the importers that depended on it (#848).
fn fold_reads(root: &Path, reads: &[ProbeRecord]) {
    for read in reads {
        let Some(seen) = seen(read) else { continue };
        // A repo-relative path must be joined to the root: `resolver_io` keys observations by
        // stripping the recording's root, and an unjoined relative path would be stored as an
        // absolute one.
        let path = if read.absolute {
            PathBuf::from(&read.path)
        } else {
            root.join(&read.path)
        };
        note_external_read(ExternalObservation {
            path: &path,
            class: class(read.class),
            seen,
        });
    }
}

fn class(class: ProbeClass) -> ExternalClass {
    match class {
        ProbeClass::File => ExternalClass::File,
        ProbeClass::Directory => ExternalClass::Directory,
        ProbeClass::Canonical => ExternalClass::Canonical,
        ProbeClass::Link => ExternalClass::Link,
    }
}

fn seen(read: &ProbeRecord) -> Option<ExternalSeen> {
    Some(match read.seen {
        ProbeSeen::Absent => ExternalSeen::Absent,
        ProbeSeen::Present => ExternalSeen::Present,
        ProbeSeen::Unstable => ExternalSeen::Unstable,
        ProbeSeen::Hashed => ExternalSeen::Hashed(read.hashed_digest()?),
    })
}

/// A module component as the engine's [`ModuleResolver`]: the cross-file stitch asks it before the
/// engine compiled into the core, and a miss falls through to that engine (ADR-0063, #853).
///
/// One lookup is one call. The seam is synchronous and per lookup, so a stitch of many imports pays
/// one round trip each; batching them is the pass's work, not this proxy's.
pub struct ModuleHelperProxy {
    supervisor: Arc<Supervisor>,
    component: String,
    engine: String,
    /// Whether a component-wide failure must fail the scan (`on_missing = "fail"`).
    required: bool,
    /// The first reason a lookup could not be answered, kept for that failure.
    failure: std::sync::Mutex<Option<String>>,
}

impl ModuleHelperProxy {
    /// Resolve through `component`'s helper, expecting `engine`'s targets.
    #[must_use]
    pub fn new(supervisor: Arc<Supervisor>, component: impl Into<String>, engine: impl Into<String>) -> Self {
        Self {
            supervisor,
            component: component.into(),
            engine: engine.into(),
            required: false,
            failure: std::sync::Mutex::new(None),
        }
    }

    /// Make a component-wide failure fail the scan instead of falling back.
    #[must_use]
    pub fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    /// The component id this proxy serves.
    #[must_use]
    pub fn component(&self) -> &str {
        &self.component
    }

    /// One lookup through the supervisor; a component-wide failure is a miss, and the reason is
    /// logged so a scan can say why it fell back.
    fn ask(&self, lookup: ModuleLookup) -> ModuleAnswer {
        let reply = self
            .supervisor
            .resolve_modules(&self.component, &self.engine, std::slice::from_ref(&lookup));
        if let Some(reason) = reply.failed {
            tracing::debug!(component = %self.component, %reason, "module helper fell back");
            // Recorded even when a fallback is allowed: the scan reports it either way, and only
            // `required` decides whether it is fatal. ~keep
            let reason = fallback_notice(&self.component, reason);
            if let Ok(mut failure) = self.failure.lock()
                && failure.is_none()
            {
                *failure = Some(reason);
            }
        }
        ModuleAnswer {
            target: reply.targets.into_iter().next().flatten().map(RelPath::new),
            reads: reply.reads,
        }
    }
}

impl ModuleResolver for ModuleHelperProxy {
    fn begin_pass(&self) {
        if let Ok(mut failure) = self.failure.lock() {
            *failure = None;
        }
        // The store outlives one pass under the watcher and the daemon: the supervisor's
        // per-scan install failures go with it, or a component installed since would be reported
        // missing for as long as the store stays open.
        self.supervisor.begin_pass();
    }

    fn wants_corpus(&self) -> bool {
        true
    }

    fn prime(&self, files: &[String]) {
        self.supervisor.set_module_index(files.to_vec());
    }

    fn required(&self) -> bool {
        self.required
    }

    fn failure(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|failure| failure.clone())
    }

    fn resolve(&self, importer: &str, import: &basemind_engine::intel::model::ImportEdge) -> ModuleAnswer {
        self.ask(ModuleLookup {
            importer: importer.to_owned(),
            specifier: import.specifier.clone(),
            imported: import.imported.clone(),
            submodule: false,
            package: None,
        })
    }

    fn resolve_submodule(
        &self,
        importer: &str,
        package: Option<&RelPath>,
        import: &basemind_engine::intel::model::ImportEdge,
    ) -> ModuleAnswer {
        self.ask(ModuleLookup {
            importer: importer.to_owned(),
            specifier: import.specifier.clone(),
            imported: import.imported.clone(),
            submodule: true,
            package: package.and_then(RelPath::as_str).map(str::to_owned),
        })
    }
}
