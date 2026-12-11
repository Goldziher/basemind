//! `basemind models prefetch` under an offline policy: it refuses before any download, names the
//! model and the cache, and writes nothing. Both offline switches map onto the model policy.

#![cfg(feature = "intelligence")]

use std::process::Command;

fn prefetch(cache: &std::path::Path, home: &std::path::Path, offline_var: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_basemind"))
        .args(["models", "prefetch", "--embedding"])
        .arg(default_embedding())
        .env(offline_var, "1")
        .env("BASEMIND_DATA_HOME", home)
        .env("BASEMIND_MODEL_CACHE_DIR", cache)
        .output()
        .expect("run basemind models prefetch")
}

fn default_embedding() -> String {
    basemind::models::list()
        .into_iter()
        .find(|entry| entry.kind == basemind::models::ModelKind::Embedding)
        .expect("an embedding preset")
        .name
}

#[test]
fn an_offline_prefetch_refuses_naming_the_model_and_writes_nothing() {
    for variable in ["BASEMIND_OFFLINE", "HF_HUB_OFFLINE"] {
        let (cache, home) = (tempfile::tempdir().expect("cache"), tempfile::tempdir().expect("home"));

        let output = prefetch(cache.path(), home.path(), variable);

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{variable}: {stderr}");
        assert!(stderr.contains(&default_embedding()), "{variable}: {stderr}");
        assert!(
            stderr.contains("offline mode forbids downloading"),
            "{variable}: {stderr}"
        );
        assert!(
            stderr.contains("basemind models prefetch --embedding"),
            "{variable}: {stderr}"
        );
        assert_eq!(std::fs::read_dir(cache.path()).expect("cache").count(), 0, "{variable}");
    }
}
