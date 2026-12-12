//! The host-to-store half of the embedding seam: the process-global factory is asked for the
//! workspace root, and the store keeps what it answered (ADR-0063, #857).

use std::sync::Arc;

use super::{Embedder, install_host};
use crate::store::{Store, VIEW_WORKING};

/// The vectors this test's fake answers with; never written, only counted.
struct Fake;

impl Embedder for Fake {
    fn embed_batch(&self, _model: &str, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        Ok(vec![vec![0.0]; texts.len()])
    }
}

/// Installing the host is process-global and `install_host` is a `OnceLock`: the one test that
/// installs it keys its answer to its own temporary root, so every other test's store gets `None`.
#[test]
fn a_store_takes_the_embedder_the_host_answers_for_its_root() {
    crate::store::init_isolated_cache();
    let served = tempfile::tempdir().expect("the served root");
    let other = tempfile::tempdir().expect("another root");
    let key = served.path().to_path_buf();
    install_host(Arc::new(move |root: &std::path::Path| {
        (root == key).then(|| Arc::new(Fake) as Arc<dyn Embedder>)
    }));

    let store = Store::open(served.path(), VIEW_WORKING).expect("open the served root");
    assert!(store.embedder().is_some(), "the host's embedder reached the store");

    let store = Store::open(other.path(), VIEW_WORKING).expect("open a root the host does not serve");
    assert!(store.embedder().is_none(), "no embedder for a root the host declines");
}

/// The test seam: a store built by hand takes an embedder even with no host installed.
#[test]
fn with_embedder_installs_one_for_tests() {
    crate::store::init_isolated_cache();
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path(), VIEW_WORKING)
        .expect("open")
        .with_embedder(Arc::new(Fake));
    assert!(store.embedder().is_some());
}
