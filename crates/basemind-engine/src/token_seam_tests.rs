//! The host-to-caller half of the tokenizer seam: the process-global factory is asked for the
//! workspace root (or none), and the token counter uses what it answers (#854).

use std::sync::Arc;

use super::{Tokenizer, install_host};

struct Fake;

impl Tokenizer for Fake {
    fn count_batch(&self, texts: &[&str]) -> Result<Vec<u64>, String> {
        Ok(texts
            .iter()
            .map(|text| if *text == "Hello, world!" { 4 } else { 42 })
            .collect())
    }
}

/// Installing the host is process-global and `install_host` is a `OnceLock`: the one test that
/// installs it keys its answer to its own temporary root, so every other test keeps the fallback.
#[test]
fn a_workspace_asks_the_tokenizer_host_for_its_root() {
    let served = tempfile::tempdir().expect("the served root");
    let other = tempfile::tempdir().expect("another root");
    let key = served.path().to_path_buf();
    install_host(Arc::new(move |root: Option<&std::path::Path>| {
        (root == Some(key.as_path())).then(|| Arc::new(Fake) as Arc<dyn Tokenizer>)
    }));

    assert!(
        super::host_tokenizer(Some(served.path())).is_some(),
        "the host answers for its root"
    );
    assert!(
        super::host_tokenizer(Some(other.path())).is_none(),
        "the host declines another root"
    );
    assert!(super::host_tokenizer(None).is_none(), "the host declines no root");
    #[cfg(not(feature = "tokenizer"))]
    {
        assert_eq!(
            crate::engine::tokens::count_tokens_at(served.path(), "anything"),
            42
        );
        assert!(crate::engine::tokens::o200k_counted_at(served.path()));
        assert_ne!(
            crate::engine::tokens::count_tokens_at(other.path(), "anything"),
            42,
            "a root the host declines uses the in-core counter"
        );
    }
}
