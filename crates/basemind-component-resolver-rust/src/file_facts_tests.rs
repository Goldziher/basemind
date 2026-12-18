use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use basemind_component_protocol::{FileOutcome, WireResolvedEdge};
use tempfile::TempDir;

use crate::analyzer::{Analyzer, AnalyzerError, DefinitionSpan, Loader};
use crate::session::Session;
use crate::settings::Settings;

const SOURCE: &str = "fn helper() {}\nfn run() { helper(); other(); }\n";

/// Byte offset of the `n`th occurrence of `word` in `SOURCE`.
fn at(word: &str, n: usize) -> usize {
    SOURCE.match_indices(word).nth(n).expect("the word occurs").0
}

#[derive(Clone, Default)]
struct Fake {
    /// `(file, offset)` to the definition it names.
    spans: HashMap<(String, usize), Result<Option<DefinitionSpan>, AnalyzerError>>,
}

struct FakeAnalyzer(Fake);

impl Analyzer for FakeAnalyzer {
    fn definition_file(&mut self, _importer: &str, _offset: usize) -> Result<Option<String>, AnalyzerError> {
        Ok(None)
    }

    fn definition_span(&mut self, file: &str, offset: usize) -> Result<Option<DefinitionSpan>, AnalyzerError> {
        self.0
            .spans
            .get(&(file.to_owned(), offset))
            .cloned()
            .unwrap_or(Ok(None))
    }
}

impl Loader for Fake {
    fn load(&self, _root: &Path, _settings: &Settings) -> Result<Box<dyn Analyzer>, AnalyzerError> {
        Ok(Box::new(FakeAnalyzer(self.clone())))
    }
}

fn span(file: &str, start: usize, end: usize) -> Result<Option<DefinitionSpan>, AnalyzerError> {
    Ok(Some(DefinitionSpan {
        file: file.to_owned(),
        start: u32::try_from(start).expect("a small offset"),
        end: u32::try_from(end).expect("a small offset"),
    }))
}

fn session(fake: Fake) -> (TempDir, Session<Fake>) {
    let dir = TempDir::new().expect("a temp dir");
    std::fs::write(dir.path().join("a.rs"), SOURCE).expect("a.rs");
    let mut session = Session::new(fake);
    session
        .configure(&format!(
            "root = {:?}\n[code_intel.rust_analyzer]\nenabled = true\n",
            dir.path().to_str().expect("a utf-8 temp path")
        ))
        .expect("a valid payload");
    (dir, session)
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(3600)
}

fn facts(outcome: FileOutcome) -> Vec<WireResolvedEdge> {
    let FileOutcome::Facts(facts) = outcome else {
        panic!("facts, got {outcome:?}");
    };
    assert_eq!(facts.language, "rust");
    assert!(facts.precise);
    assert_eq!(facts.engine_tag.as_deref(), Some("resolver-rust@0.0.0"));
    facts.intra
}

#[test]
fn should_edge_a_use_to_its_definition_in_the_same_file() {
    let (use_at, def_at) = (at("helper", 1), at("helper", 0));
    let mut fake = Fake::default();
    fake.spans.insert(
        ("a.rs".to_owned(), use_at),
        span("a.rs", def_at, def_at + "helper".len()),
    );
    // The definition names itself: no edge.
    fake.spans.insert(
        ("a.rs".to_owned(), def_at),
        span("a.rs", def_at, def_at + "helper".len()),
    );
    let (_dir, mut session) = session(fake);
    let intra = facts(session.resolve_file("a.rs", SOURCE.as_bytes(), far()));
    assert_eq!(
        intra,
        [WireResolvedEdge {
            use_start: u32::try_from(use_at).unwrap(),
            use_end: u32::try_from(use_at + "helper".len()).unwrap(),
            def_start: u32::try_from(def_at).unwrap(),
            def_end: u32::try_from(def_at + "helper".len()).unwrap(),
        }]
    );
}

#[test]
fn should_leave_a_definition_in_another_file_to_the_stitch() {
    let mut fake = Fake::default();
    fake.spans
        .insert(("a.rs".to_owned(), at("other", 0)), span("b.rs", 3, 8));
    let (_dir, mut session) = session(fake);
    assert!(facts(session.resolve_file("a.rs", SOURCE.as_bytes(), far())).is_empty());
}

#[test]
fn should_keep_the_other_edges_when_one_lookup_fails() {
    let (use_at, def_at) = (at("helper", 1), at("helper", 0));
    let mut fake = Fake::default();
    fake.spans
        .insert(("a.rs".to_owned(), at("other", 0)), Err(AnalyzerError::new("boom")));
    fake.spans
        .insert(("a.rs".to_owned(), use_at), span("a.rs", def_at, def_at + 6));
    let (_dir, mut session) = session(fake);
    assert_eq!(facts(session.resolve_file("a.rs", SOURCE.as_bytes(), far())).len(), 1);
}

#[test]
fn should_decline_a_file_that_is_not_rust() {
    let (_dir, mut session) = session(Fake::default());
    assert!(matches!(
        session.resolve_file("a.py", b"x", far()),
        FileOutcome::Declined(_)
    ));
}

#[test]
fn should_decline_a_file_that_differs_from_the_loaded_copy() {
    let (_dir, mut session) = session(Fake::default());
    let outcome = session.resolve_file("a.rs", b"fn changed() {}\n", far());
    let FileOutcome::Declined(reason) = outcome else {
        panic!("declined, got {outcome:?}");
    };
    assert!(reason.contains("differs"), "{reason}");
}

#[test]
fn should_fail_a_file_that_is_not_utf8() {
    let (_dir, mut session) = session(Fake::default());
    assert_eq!(
        session.resolve_file("a.rs", &[0xFF, 0xFE], far()),
        FileOutcome::Failed("non_utf8".to_owned())
    );
}

#[test]
fn should_fail_with_a_timeout_when_the_deadline_has_passed() {
    let (_dir, mut session) = session(Fake::default());
    assert_eq!(
        session.resolve_file("a.rs", SOURCE.as_bytes(), Instant::now()),
        FileOutcome::Failed("timeout".to_owned())
    );
}

#[test]
fn should_decline_while_the_deep_mode_is_off() {
    let (dir, mut session) = session(Fake::default());
    session
        .configure(&format!("root = {:?}\n", dir.path().to_str().expect("utf-8")))
        .expect("a payload with no table");
    let outcome = session.resolve_file("a.rs", SOURCE.as_bytes(), far());
    let FileOutcome::Declined(reason) = outcome else {
        panic!("declined, got {outcome:?}");
    };
    assert!(reason.contains("enabled is false"), "{reason}");
}

#[test]
fn should_fail_with_memory_once_the_ceiling_was_passed() {
    let (dir, mut session) = session(Fake::default());
    session
        .configure(&format!(
            "root = {:?}\n[code_intel.rust_analyzer]\nenabled = true\n[components.limits]\nmemory_mb = 100\n",
            dir.path().to_str().expect("utf-8")
        ))
        .expect("a payload with a ceiling");
    session.set_reader(|| Some(900));
    assert_eq!(
        session.resolve_file("a.rs", SOURCE.as_bytes(), far()),
        FileOutcome::Failed("memory".to_owned())
    );
    assert!(session.memory_failure().is_some());
}
