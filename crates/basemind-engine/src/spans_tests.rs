use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Record};
use tracing::{Event, Id, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;

use super::*;
use crate::config::Config;
use crate::scan_evidence::{PHASE_CANDIDATES, PHASE_EXTRACT, PHASE_FLUSH, PHASE_LANES, PHASE_PURGE, PHASE_RESOLVE};
use crate::scanner::{EmbedMode, ScanSource, scan as run_full_scan};
use crate::scanner_lanes::{LANE_CODE_BATCHES, LANE_DOC_BATCHES, LANE_GROUP_SWEEP, LANE_RESOLVE};
use crate::store::{Store, VIEW_WORKING, init_isolated_cache};
use crate::workspace_id::{StoreIdentity, WorkspaceId};

const ALL_PHASES: [&str; 6] = [
    PHASE_CANDIDATES,
    PHASE_EXTRACT,
    PHASE_PURGE,
    PHASE_FLUSH,
    PHASE_RESOLVE,
    PHASE_LANES,
];

#[derive(Debug, Clone)]
struct SpanRecord {
    id: u64,
    name: &'static str,
    parent: Option<u64>,
    fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct EventRecord {
    parent: Option<u64>,
    message: String,
}

#[derive(Default)]
struct Recording {
    spans: Vec<SpanRecord>,
    events: Vec<EventRecord>,
}

#[derive(Default)]
struct Fields(BTreeMap<String, String>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_string(), format!("{value:?}"));
    }
}

/// Records every span and event of the process. Tracing context does not cross a thread, and the
/// scanner pool's workers are not the test's thread, so a thread-local subscriber would never see a
/// worker's event; this one is installed globally, once, and a test selects its own spans by the
/// workspace key of its own temporary root.
struct Recorder;

fn recording() -> &'static Mutex<Recording> {
    static RECORDING: OnceLock<Mutex<Recording>> = OnceLock::new();
    RECORDING.get_or_init(Mutex::default)
}

fn lock() -> std::sync::MutexGuard<'static, Recording> {
    recording().lock().unwrap_or_else(PoisonError::into_inner)
}

/// The recorder's own span key. The registry recycles a closed span's id, so an id names a span
/// only while it is open.
struct Seq(u64);

fn seq_of<S: for<'a> LookupSpan<'a>>(span: &tracing_subscriber::registry::SpanRef<'_, S>) -> Option<u64> {
    span.extensions().get::<Seq>().map(|seq| seq.0)
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> tracing_subscriber::Layer<S> for Recorder {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        let Some(span) = ctx.span(id) else { return };
        let key = NEXT.fetch_add(1, Ordering::Relaxed);
        span.extensions_mut().insert(Seq(key));
        lock().spans.push(SpanRecord {
            id: key,
            name: attrs.metadata().name(),
            parent: span.parent().as_ref().and_then(seq_of),
            fields: fields.0,
        });
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        values.record(&mut fields);
        let Some(key) = ctx.span(id).as_ref().and_then(seq_of) else {
            return;
        };
        if let Some(span) = lock().spans.iter_mut().find(|span| span.id == key) {
            span.fields.extend(fields.0);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        lock().events.push(EventRecord {
            parent: ctx.event_span(event).as_ref().and_then(seq_of),
            message: fields.0.remove("message").unwrap_or_default(),
        });
    }
}

fn install_recorder() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let subscriber = tracing_subscriber::registry().with(Recorder);
        tracing::subscriber::set_global_default(subscriber).expect("no other test installs a global subscriber");
    });
}

fn config(root: &Path) -> Config {
    let mut config = crate::config::default_for_root(root);
    config.documents.embed = false;
    config.code_search.embed = false;
    config
}

fn workspace(panicking_file: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("main.rs"), b"fn main() {}\n").expect("write");
    if panicking_file {
        std::fs::write(dir.path().join(crate::scanner_file::TEST_PANIC_FILE), b"fn boom() {}\n").expect("write");
    }
    dir
}

fn run_scan(root: &Path) {
    init_isolated_cache();
    let mut store = Store::open(root, VIEW_WORKING).expect("open");
    run_full_scan(
        root,
        &mut store,
        &config(root),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
}

/// [`run_scan`] over a store opened under a caller-supplied workspace id.
fn run_scan_as(root: &Path, workspace: &WorkspaceId) {
    init_isolated_cache();
    let identity = StoreIdentity::resolve(root, Some(workspace.clone()), None);
    let mut store = Store::open_with_identity(root, VIEW_WORKING, crate::store::LockHolder::Serve, identity)
        .expect("open under the id");
    run_full_scan(
        root,
        &mut store,
        &config(root),
        ScanSource::WorkingTree,
        EmbedMode::Deferred,
        crate::scan_retrieval::Retrieval::none(),
    )
    .expect("scan");
}

fn field<'a>(span: &'a SpanRecord, name: &str) -> &'a str {
    span.fields.get(name).map_or("", String::as_str)
}

/// The spans below the `scan` span of `workspace`, plus that span, in creation order.
fn tree_of(recording: &Recording, workspace: &str) -> Vec<SpanRecord> {
    recording
        .spans
        .iter()
        .filter(|span| root_workspace(recording, Some(span.id)).as_deref() == Some(workspace))
        .cloned()
        .collect()
}

fn root_workspace(recording: &Recording, mut id: Option<u64>) -> Option<String> {
    while let Some(current) = id {
        let span = recording.spans.iter().find(|span| span.id == current)?;
        if span.name == SCAN {
            return Some(field(span, FIELD_WORKSPACE).to_string());
        }
        id = span.parent;
    }
    None
}

fn phases(tree: &[SpanRecord]) -> Vec<&str> {
    tree.iter()
        .filter(|span| span.name == SCAN_PHASE)
        .map(|span| field(span, FIELD_PHASE))
        .collect()
}

#[test]
fn a_scan_yields_one_root_span_and_one_phase_span_per_phase() {
    install_recorder();
    let dir = workspace(false);
    let key = crate::store_layout::workspace_key(dir.path());
    run_scan(dir.path());

    let tree = tree_of(&lock(), &key);
    let roots: Vec<&SpanRecord> = tree.iter().filter(|span| span.name == SCAN).collect();
    assert_eq!(roots.len(), 1);
    assert_eq!(field(roots[0], FIELD_VIEW), VIEW_WORKING);
    assert_eq!(phases(&tree), ALL_PHASES);
    for phase in tree.iter().filter(|span| span.name == SCAN_PHASE) {
        assert_eq!(phase.parent, Some(roots[0].id), "phases are siblings under the root");
    }
}

#[test]
fn a_scan_of_a_named_workspace_labels_its_tree_with_that_id() {
    install_recorder();
    let dir = workspace(false);
    let named = WorkspaceId::new("host-ws").expect("workspace id");
    let derived = WorkspaceId::from_root(dir.path());
    assert_ne!(named, derived, "the fixture would be vacuous if the ids were equal");
    run_scan_as(dir.path(), &named);

    let recording = lock();
    let tree = tree_of(&recording, named.as_str());
    let roots: Vec<&SpanRecord> = tree.iter().filter(|span| span.name == SCAN).collect();
    assert_eq!(roots.len(), 1, "the scan root span names the supplied id");
    assert_eq!(phases(&tree), ALL_PHASES, "the phases sit under that scan");

    let stray = recording
        .spans
        .iter()
        .filter(|span| span.name == SCAN)
        .filter(|span| field(span, FIELD_WORKSPACE) == derived.as_str())
        .count();
    assert_eq!(stray, 0, "no span may name the root-derived workspace");
}

#[test]
fn the_optional_lanes_run_under_the_phase_that_drives_them() {
    install_recorder();
    let dir = workspace(false);
    let key = crate::store_layout::workspace_key(dir.path());
    run_scan(dir.path());

    let tree = tree_of(&lock(), &key);
    let phase_of = |lane: &str| {
        let lane = tree
            .iter()
            .find(|span| span.name == SCAN_LANE && field(span, FIELD_LANE) == lane)
            .unwrap_or_else(|| panic!("no `{lane}` lane span"));
        let parent = tree
            .iter()
            .find(|span| Some(span.id) == lane.parent)
            .expect("lane parent");
        field(parent, FIELD_PHASE).to_string()
    };
    assert_eq!(phase_of(LANE_RESOLVE), PHASE_RESOLVE);
    assert_eq!(phase_of(LANE_DOC_BATCHES), PHASE_LANES);
    assert_eq!(phase_of(LANE_CODE_BATCHES), PHASE_LANES);
    assert_eq!(phase_of(LANE_GROUP_SWEEP), PHASE_LANES);
}

#[test]
fn scans_of_different_roots_on_different_threads_yield_disjoint_trees() {
    install_recorder();
    let (first, second) = (workspace(false), workspace(false));
    let keys = [first, second].map(|dir| {
        let key = crate::store_layout::workspace_key(dir.path());
        (dir, key)
    });
    assert_ne!(keys[0].1, keys[1].1);
    std::thread::scope(|scope| {
        for (dir, _) in &keys {
            scope.spawn(|| run_scan(dir.path()));
        }
    });

    let recording = lock();
    let trees = keys.map(|(_, key)| tree_of(&recording, &key));
    for tree in &trees {
        assert_eq!(tree.iter().filter(|span| span.name == SCAN).count(), 1);
        assert_eq!(phases(tree), ALL_PHASES);
    }
    let ids = trees.map(|tree| {
        tree.iter()
            .map(|span| span.id)
            .collect::<std::collections::BTreeSet<_>>()
    });
    assert!(ids[0].is_disjoint(&ids[1]));
}

#[test]
fn an_event_from_a_rayon_worker_is_attributed_to_the_scan_that_ran_it() {
    install_recorder();
    let dir = workspace(true);
    let key = crate::store_layout::workspace_key(dir.path());
    run_scan(dir.path());

    let recording = lock();
    let attributed: Vec<&EventRecord> = recording
        .events
        .iter()
        .filter(|event| event.message.contains("extraction panicked"))
        .filter(|event| root_workspace(&recording, event.parent).as_deref() == Some(key.as_str()))
        .collect();
    assert_eq!(attributed.len(), 1, "the worker's warning is under this scan's span");
    let parent = recording
        .spans
        .iter()
        .find(|span| Some(span.id) == attributed[0].parent)
        .expect("event span");
    assert_eq!(field(parent, FIELD_PHASE), PHASE_EXTRACT);
}

#[test]
fn no_span_carries_a_path_like_field() {
    install_recorder();
    let dir = workspace(true);
    let key = crate::store_layout::workspace_key(dir.path());
    run_scan(dir.path());

    let allowed = [
        FIELD_WORKSPACE,
        FIELD_VIEW,
        FIELD_PHASE,
        FIELD_LANE,
        FIELD_OP,
        FIELD_WAITED_MS,
    ];
    let declared = [SCAN, SCAN_PHASE, SCAN_LANE, GIT_HISTORY_BUILD, EMBED_PASS, GC, OP];
    for span in tree_of(&lock(), &key)
        .into_iter()
        .filter(|span| declared.contains(&span.name))
    {
        for name in span.fields.keys() {
            assert!(
                allowed.contains(&name.as_str()),
                "`{}` span has field `{name}`",
                span.name
            );
        }
    }
}

#[test]
fn the_constructors_use_the_declared_names_and_fields() {
    install_recorder();
    let spans = [
        (
            scan(&WorkspaceId::from_root(Path::new(".")), "working"),
            SCAN,
            vec![FIELD_WORKSPACE, FIELD_VIEW],
        ),
        (scan_phase("probe"), SCAN_PHASE, vec![FIELD_PHASE]),
        (scan_lane("probe"), SCAN_LANE, vec![FIELD_LANE]),
        (git_history_build(), GIT_HISTORY_BUILD, vec![]),
        (embed_pass(), EMBED_PASS, vec![]),
        (gc(), GC, vec![]),
        (
            op("probe", Path::new(".")),
            OP,
            vec![FIELD_OP, FIELD_WORKSPACE, FIELD_VIEW, FIELD_WAITED_MS],
        ),
    ];
    for (span, name, fields) in &spans {
        let metadata = span.metadata().expect("the recorder enables every span");
        assert_eq!(metadata.name(), *name);
        assert_eq!(metadata.level(), &tracing::Level::DEBUG);
        let declared: Vec<&str> = metadata.fields().iter().map(|field| field.name()).collect();
        assert_eq!(&declared, fields, "fields of `{name}`");
    }
}

#[test]
fn entering_a_phase_closes_the_previous_phase_span() {
    install_recorder();
    let dir = tempfile::tempdir().expect("tempdir");
    let key = crate::store_layout::workspace_key(dir.path());
    let _root = scan(&WorkspaceId::from_root(dir.path()), "working").entered();
    let mut phase = PhaseSpan::default();
    phase.enter("one");
    phase.enter("two");
    drop(phase);

    let tree = tree_of(&lock(), &key);
    let root_id = tree.iter().find(|span| span.name == SCAN).expect("root").id;
    let parents: Vec<Option<u64>> = tree
        .iter()
        .filter(|span| span.name == SCAN_PHASE)
        .map(|span| span.parent)
        .collect();
    assert_eq!(parents, [Some(root_id), Some(root_id)]);
}

#[test]
fn carry_runs_work_on_another_thread_under_the_span_that_was_current() {
    install_recorder();
    let dir = tempfile::tempdir().expect("tempdir");
    let key = crate::store_layout::workspace_key(dir.path());
    let root = scan(&WorkspaceId::from_root(dir.path()), "working");
    let work = root.in_scope(|| carry(|| drop(scan_lane("carried"))));
    std::thread::spawn(work).join().expect("thread");

    let recording = lock();
    let tree = tree_of(&recording, &key);
    let lanes: Vec<&str> = tree
        .iter()
        .filter(|span| span.name == SCAN_LANE)
        .map(|span| field(span, FIELD_LANE))
        .collect();
    assert_eq!(lanes, ["carried"]);
}

fn op_span_of(key: &str, name: &str) -> SpanRecord {
    lock()
        .spans
        .iter()
        .find(|span| span.name == OP && field(span, FIELD_OP) == name && field(span, FIELD_WORKSPACE) == key)
        .cloned()
        .unwrap_or_else(|| panic!("no `op` span `{name}` of workspace {key}"))
}

#[test]
fn an_op_span_carries_its_name_and_the_workspace_key_of_its_root() {
    install_recorder();
    let dir = tempfile::tempdir().expect("tempdir");
    let key = crate::store_layout::workspace_key(dir.path());
    drop(op("probe_op", dir.path()));

    let span = op_span_of(&key, "probe_op");
    assert_eq!(field(&span, FIELD_VIEW), "");
    assert_eq!(field(&span, FIELD_WAITED_MS), "");
}

#[test]
fn an_op_span_in_a_view_records_the_view() {
    install_recorder();
    let dir = tempfile::tempdir().expect("tempdir");
    let key = crate::store_layout::workspace_key(dir.path());
    drop(op_in_view("probe_view", dir.path(), "staged"));

    assert_eq!(field(&op_span_of(&key, "probe_view"), FIELD_VIEW), "staged");
}

#[test]
fn a_recorded_wait_lands_on_the_current_op_span_in_whole_milliseconds() {
    install_recorder();
    let dir = tempfile::tempdir().expect("tempdir");
    let key = crate::store_layout::workspace_key(dir.path());
    op("probe_wait", dir.path()).in_scope(|| record_wait(std::time::Duration::from_millis(1_500)));
    record_wait(std::time::Duration::from_millis(7));

    assert_eq!(field(&op_span_of(&key, "probe_wait"), FIELD_WAITED_MS), "1500");
}
