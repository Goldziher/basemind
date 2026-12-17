use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use basemind_component_protocol::ModuleItem;
use tempfile::TempDir;

use super::Session;
use crate::analyzer::{Analyzer, AnalyzerError, Loader};
use crate::settings::Settings;

/// The byte offset `locate` gives for `use crate::b::Item;`.
const ITEM_OFFSET: usize = "use crate::b::Ite".len();

const USE_ITEM: &str = "use crate::b::Item;\n";

#[derive(Clone, Default)]
struct Fake {
    /// `(importer, offset)` to the answer; a missing key answers `Ok(None)`.
    answers: HashMap<(String, usize), Result<Option<String>, AnalyzerError>>,
    load_error: Option<AnalyzerError>,
    load_delay: Duration,
    loads: Arc<AtomicUsize>,
}

impl Fake {
    fn answering(importer: &str, offset: usize, target: &str) -> Self {
        let mut fake = Self::default();
        fake.answers
            .insert((importer.to_owned(), offset), Ok(Some(target.to_owned())));
        fake
    }
}

struct FakeAnalyzer(Fake);

impl Analyzer for FakeAnalyzer {
    fn definition_file(&mut self, importer: &str, offset: usize) -> Result<Option<String>, AnalyzerError> {
        self.0
            .answers
            .get(&(importer.to_owned(), offset))
            .cloned()
            .unwrap_or(Ok(None))
    }
}

impl Loader for Fake {
    fn load(&self, _root: &Path, _settings: &Settings) -> Result<Box<dyn Analyzer>, AnalyzerError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.load_delay);
        match &self.load_error {
            Some(error) => Err(error.clone()),
            None => Ok(Box::new(FakeAnalyzer(self.clone()))),
        }
    }
}

fn lookup(importer: &str, specifier: &str) -> ModuleItem {
    ModuleItem {
        importer: importer.to_owned(),
        specifier: specifier.to_owned(),
        imported: None,
        submodule: false,
        package: None,
    }
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(3600)
}

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// A repository holding `a.rs` with `use crate::b::Item;`, and a session over `fake` configured for
/// it with the deep mode on.
fn session(fake: Fake, extra: &str) -> (TempDir, Session<Fake>) {
    let dir = TempDir::new().expect("a temp dir");
    std::fs::write(dir.path().join("a.rs"), USE_ITEM).expect("a.rs");
    let mut session = Session::new(fake);
    session
        .configure(&format!(
            "root = {:?}\n[code_intel.rust_analyzer]\nenabled = true\n{extra}",
            dir.path().to_str().expect("a utf-8 temp path")
        ))
        .expect("a valid payload");
    session.index(&files(&["a.rs", "b.rs", "notes.md"]));
    (dir, session)
}

#[test]
fn should_answer_the_file_the_engine_names_and_report_what_it_read() {
    let (_dir, mut session) = session(Fake::answering("a.rs", ITEM_OFFSET, "b.rs"), "");
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [Some("b.rs".to_owned())]);
    assert_eq!(result.reads, ["", "Cargo.toml", "a.rs", "b.rs"]);
}

#[test]
fn should_miss_when_the_engine_names_a_file_outside_the_corpus() {
    let (_dir, mut session) = session(Fake::answering("a.rs", ITEM_OFFSET, "registry/dep/src/lib.rs"), "");
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None]);
}

#[test]
fn should_miss_when_the_path_is_not_spelled_as_a_use() {
    let (_dir, mut session) = session(Fake::answering("a.rs", ITEM_OFFSET, "b.rs"), "");
    let result = session.resolve(&[lookup("a.rs", "crate::c::Other")], far());
    assert_eq!(result.targets, [None]);
}

#[test]
fn should_miss_on_a_submodule_lookup_without_asking_the_engine() {
    let (_dir, mut session) = session(Fake::answering("a.rs", ITEM_OFFSET, "b.rs"), "");
    let mut item = lookup("a.rs", "crate::b::Item");
    item.submodule = true;
    assert_eq!(session.resolve(&[item], far()).targets, [None]);
}

#[test]
fn should_keep_answering_after_one_lookup_fails() {
    let mut fake = Fake::answering("a.rs", ITEM_OFFSET, "b.rs");
    fake.answers.insert(
        ("broken.rs".to_owned(), "use x::".len()),
        Err(AnalyzerError::new("boom")),
    );
    let (dir, mut session) = session(fake, "");
    std::fs::write(dir.path().join("broken.rs"), "use x::y;\n").expect("broken.rs");
    let result = session.resolve(&[lookup("broken.rs", "x::y"), lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None, Some("b.rs".to_owned())]);
}

#[test]
fn should_load_the_engine_once_for_many_batches() {
    let fake = Fake::answering("a.rs", ITEM_OFFSET, "b.rs");
    let loads = Arc::clone(&fake.loads);
    let (_dir, mut session) = session(fake, "");
    for _ in 0..3 {
        assert_eq!(
            session.resolve(&[lookup("a.rs", "crate::b::Item")], far()).targets,
            [Some("b.rs".to_owned())]
        );
    }
    assert_eq!(loads.load(Ordering::SeqCst), 1);
}

#[test]
fn should_reload_after_a_new_index() {
    let fake = Fake::answering("a.rs", ITEM_OFFSET, "b.rs");
    let loads = Arc::clone(&fake.loads);
    let (_dir, mut session) = session(fake, "");
    session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    session.index(&files(&["a.rs", "b.rs"]));
    session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

#[test]
fn should_not_load_the_engine_while_switched_off() {
    let fake = Fake::answering("a.rs", ITEM_OFFSET, "b.rs");
    let loads = Arc::clone(&fake.loads);
    let (dir, mut session) = session(fake, "");
    session
        .configure(&format!("root = {:?}\n", dir.path().to_str().expect("utf-8")))
        .expect("a payload with no table");
    session.index(&files(&["a.rs", "b.rs"]));
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None]);
    assert_eq!(loads.load(Ordering::SeqCst), 0);
    assert!(
        session
            .unavailable_reason()
            .expect("a reason")
            .contains("enabled is false")
    );
}

#[test]
fn should_fall_back_when_the_corpus_exceeds_max_files() {
    let fake = Fake::answering("a.rs", ITEM_OFFSET, "b.rs");
    let loads = Arc::clone(&fake.loads);
    let (_dir, mut session) = session(fake, "max_files = 1\n");
    session.index(&files(&["a.rs", "b.rs", "notes.md"]));
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None]);
    assert_eq!(loads.load(Ordering::SeqCst), 0);
    assert!(
        session
            .unavailable_reason()
            .expect("a reason")
            .contains("max_files = 1")
    );
}

#[test]
fn should_count_only_rust_files_against_max_files() {
    let (_dir, mut session) = session(Fake::answering("a.rs", ITEM_OFFSET, "b.rs"), "max_files = 2\n");
    session.index(&files(&["a.rs", "b.rs", "notes.md", "Cargo.toml", "x.py"]));
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [Some("b.rs".to_owned())]);
}

#[test]
fn should_fall_back_when_the_workspace_fails_to_load() {
    let fake = Fake {
        load_error: Some(AnalyzerError::new("cargo metadata failed")),
        ..Fake::answering("a.rs", ITEM_OFFSET, "b.rs")
    };
    let (_dir, mut session) = session(fake, "");
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None]);
    assert_eq!(session.unavailable_reason(), Some("cargo metadata failed"));
}

#[test]
fn should_fall_back_when_the_load_outlasts_its_budget() {
    let fake = Fake {
        load_delay: Duration::from_millis(500),
        ..Fake::answering("a.rs", ITEM_OFFSET, "b.rs")
    };
    let (_dir, mut session) = session(fake, "");
    session.budgets.load = Duration::from_millis(10);
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None]);
    assert!(
        session
            .unavailable_reason()
            .expect("a reason")
            .contains("load_timeout_secs")
    );
}

#[test]
fn should_miss_every_lookup_that_starts_after_the_batch_deadline() {
    let (_dir, mut session) = session(Fake::answering("a.rs", ITEM_OFFSET, "b.rs"), "");
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], Instant::now());
    assert_eq!(result.targets, [None]);
    assert_eq!(result.reads, ["", "Cargo.toml", "a.rs"]);
}

#[test]
fn should_name_the_manifest_and_root_even_for_an_empty_batch() {
    let (_dir, mut session) = session(Fake::default(), "");
    let result = session.resolve(&[], far());
    assert!(result.targets.is_empty());
    assert_eq!(result.reads, ["", "Cargo.toml"]);
}

#[test]
fn should_fall_back_without_a_root() {
    let mut session = Session::new(Fake::default());
    session
        .configure("[code_intel.rust_analyzer]\nenabled = true\n")
        .expect("a payload with no root");
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None]);
    assert!(session.unavailable_reason().expect("a reason").contains("no root"));
}

#[test]
fn should_keep_its_configuration_when_a_payload_is_refused() {
    let (_dir, mut session) = session(Fake::default(), "");
    assert!(
        session
            .configure("[code_intel.rust_analyzer]\nmax_files = 0\n")
            .is_err()
    );
    assert!(session.settings.enabled);
}

#[test]
fn should_report_the_configured_batch_budget() {
    let (_dir, session) = session(Fake::default(), "batch_timeout_secs = 5\n");
    assert_eq!(session.batch_budget(), Duration::from_secs(5));
}

fn with_ceiling(fake: Fake, memory_mb: u64) -> (TempDir, Session<Fake>) {
    let (dir, mut session) = session(fake, "");
    session
        .configure(&format!(
            "root = {:?}\n[code_intel.rust_analyzer]\nenabled = true\n[components.limits]\nmemory_mb = {memory_mb}\n",
            dir.path().to_str().expect("a utf-8 temp path")
        ))
        .expect("a payload with a ceiling");
    session.index(&files(&["a.rs", "b.rs"]));
    (dir, session)
}

#[test]
fn should_give_up_a_load_whose_resident_set_passes_the_ceiling() {
    let fake = Fake {
        load_delay: Duration::from_secs(5),
        ..Fake::answering("a.rs", ITEM_OFFSET, "b.rs")
    };
    let (_dir, mut session) = with_ceiling(fake, 100);
    session.set_reader(|| Some(900));
    let started = Instant::now();
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [None]);
    assert!(started.elapsed() < Duration::from_secs(4), "the load was not abandoned");
    let reason = session.memory_failure().expect("a memory failure");
    assert!(reason.contains("900 MiB") && reason.contains("100 MiB"), "{reason}");
}

#[test]
fn should_drop_a_loaded_engine_once_its_resident_set_passes_the_ceiling() {
    static RSS: AtomicU64 = AtomicU64::new(10);
    let (_dir, mut session) = with_ceiling(Fake::answering("a.rs", ITEM_OFFSET, "b.rs"), 100);
    session.set_reader(|| Some(RSS.load(Ordering::SeqCst)));
    let lookups = [lookup("a.rs", "crate::b::Item")];
    assert_eq!(session.resolve(&lookups, far()).targets, [Some("b.rs".to_owned())]);
    assert_eq!(session.memory_failure(), None);
    RSS.store(900, Ordering::SeqCst);
    assert_eq!(session.resolve(&lookups, far()).targets, [None]);
    assert!(session.memory_failure().is_some());
}

#[test]
fn should_not_measure_without_a_ceiling() {
    let (_dir, mut session) = session(Fake::answering("a.rs", ITEM_OFFSET, "b.rs"), "");
    session.set_reader(|| Some(u64::MAX));
    let result = session.resolve(&[lookup("a.rs", "crate::b::Item")], far());
    assert_eq!(result.targets, [Some("b.rs".to_owned())]);
    assert_eq!(session.memory_failure(), None);
}
