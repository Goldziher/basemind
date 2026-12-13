//! The models basemind downloads on first use, listed and fetched ahead of use: embedding presets,
//! reranker presets, the o200k tokenizer and the Tesseract trained data. Each lives in the Hugging
//! Face cache (the models under [`crate::config::engine::ModelPolicy`], the tokenizer under
//! `BASEMIND_TOKENIZER_CACHE_DIR`), except the trained data, which goes to the operator's tessdata
//! directory when one is set and to xberg's tessdata cache otherwise. A prefetch on a connected
//! machine lets an air-gapped one run from a copied cache.
//!
//! What is listed and fetched follows the build: an embedding needs `intelligence`, a reranker
//! `code-search` or `documents`, the tokenizer `tokenizer`, trained data `documents-ocr`.

use serde::Serialize;

use crate::config::engine::ModelPolicy;

/// What kind of model an entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Embedding,
    Reranker,
    Tokenizer,
    /// Tesseract trained data, one `<lang>.traineddata` file.
    Ocr,
}

/// The OCR languages [`prefetch`] can fetch: those whose trained data this build pins to a
/// revision, SHA-256 and size (see `extract::doc_tessdata`).
#[cfg(feature = "documents-ocr")]
fn ocr_languages() -> impl Iterator<Item = &'static str> {
    crate::extract::doc_tessdata::pinned_languages().map(|pin| pin.language)
}

/// The OCR languages a default configuration fetches, empty in a build without the OCR tier.
fn default_ocr_languages() -> Vec<String> {
    #[cfg(feature = "documents-ocr")]
    {
        ocr_languages().map(str::to_string).collect()
    }
    #[cfg(not(feature = "documents-ocr"))]
    {
        Vec::new()
    }
}

/// A model this build can download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelEntry {
    pub kind: ModelKind,
    /// The preset name, or the Hugging Face repository for the tokenizer.
    pub name: String,
    /// The Hugging Face repository the files come from.
    pub repo: String,
    pub description: String,
}

/// Which models [`prefetch`] fetches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// Embedding preset names.
    pub embeddings: Vec<String>,
    /// Reranker preset names.
    pub rerankers: Vec<String>,
    /// Whether to fetch the o200k tokenizer.
    pub tokenizer: bool,
    /// Tesseract language codes whose trained data to fetch.
    pub ocr: Vec<String>,
}

impl Selection {
    /// Whether nothing is selected.
    pub fn is_empty(&self) -> bool {
        self.embeddings.is_empty() && self.rerankers.is_empty() && !self.tokenizer && self.ocr.is_empty()
    }

    /// The models a default configuration uses, each only when this build can fetch it.
    pub fn defaults() -> Self {
        Self {
            embeddings: if cfg!(feature = "intelligence") {
                vec![crate::config::documents::DocumentsConfig::default().embedding_preset]
            } else {
                Vec::new()
            },
            rerankers: if cfg!(any(feature = "code-search", feature = "documents")) {
                vec![crate::config::RerankerConfig::default().preset]
            } else {
                Vec::new()
            },
            tokenizer: cfg!(feature = "tokenizer"),
            ocr: default_ocr_languages(),
        }
    }
}

/// Why a model could not be listed or fetched.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ModelError {
    /// The name is not a preset of this build.
    #[error("unknown {kind} '{name}'; `basemind models list` shows the available ones")]
    Unknown { kind: &'static str, name: String },
    /// The build does not include the model's feature.
    #[error("this build cannot fetch {kind} models: it lacks the `{feature}` feature")]
    NotBuilt { kind: &'static str, feature: &'static str },
    /// The model is not in the cache and the policy forbids downloading it.
    #[error(
        "{kind} '{name}' ({repo}) is not in the model cache {cache} and offline mode forbids downloading it; \
         run `basemind models prefetch {flag}` on a connected machine, then copy that cache here or set \
         BASEMIND_MODEL_CACHE_DIR to it"
    )]
    Offline {
        kind: &'static str,
        name: String,
        repo: String,
        cache: String,
        flag: String,
    },
    /// The download or load failed.
    #[error("fetch {kind} '{name}': {reason}")]
    Fetch {
        kind: &'static str,
        name: String,
        reason: String,
    },
}

/// Every model this build can download.
#[allow(
    clippy::vec_init_then_push,
    reason = "which entry comes first depends on the enabled features"
)]
pub fn list() -> Vec<ModelEntry> {
    #[allow(unused_mut, reason = "no model feature is on in a bare engine build")]
    let mut entries = Vec::new();
    #[cfg(feature = "intelligence")]
    entries.extend(xberg::embeddings::EMBEDDING_PRESETS.iter().map(|preset| ModelEntry {
        kind: ModelKind::Embedding,
        name: preset.name.clone(),
        repo: preset.model_repo.clone(),
        description: preset.description.clone(),
    }));
    #[cfg(any(feature = "code-search", feature = "documents"))]
    entries.extend(xberg::reranking::RERANKER_PRESETS.iter().map(|preset| ModelEntry {
        kind: ModelKind::Reranker,
        name: preset.name.clone(),
        repo: preset.model_repo.clone(),
        description: preset.description.clone(),
    }));
    #[cfg(feature = "tokenizer")]
    entries.push(ModelEntry {
        kind: ModelKind::Tokenizer,
        name: xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL.to_string(),
        repo: xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL.to_string(),
        description: "o200k tokenizer behind `basemind admin tokens` and document token counts".to_string(),
    });
    #[cfg(feature = "documents-ocr")]
    entries.extend(ocr_languages().map(|language| ModelEntry {
        kind: ModelKind::Ocr,
        name: language.to_string(),
        repo: "tesseract-ocr/tessdata_fast".to_string(),
        description: format!(
            "Tesseract {language}.traineddata, verified against the pinned revision, SHA-256 and size; \
             written to `BASEMIND_TESSDATA_DIR` when set, else xberg's tessdata cache"
        ),
    }));
    entries
}

#[path = "models_files.rs"]
mod files;

pub use self::files::{CachedFile, TessdataPin, cached_files, tessdata_dir, tessdata_pins};

/// Download `selection` into the Hugging Face cache, calling `progress` with each model before its
/// fetch starts, and stop at the first failure. A model already cached is verified, not downloaded
/// again. Returns the fetched models.
///
/// # Errors
///
/// [`ModelError::Offline`] for a Hugging Face model when the model policy is offline.
pub fn prefetch(selection: &Selection, progress: impl FnMut(&ModelEntry)) -> Result<Vec<ModelEntry>, ModelError> {
    prefetch_with(selection, &crate::config::engine::model_policy(), progress, fetch_kind)
}

/// [`prefetch`] under `policy`, fetching each model with `fetcher`, which answers the reason it
/// failed. A Hugging Face model under an offline policy is refused before any fetch starts; the
/// OCR trained data keeps its own offline refusal.
fn prefetch_with(
    selection: &Selection,
    policy: &ModelPolicy,
    mut progress: impl FnMut(&ModelEntry),
    mut fetcher: impl FnMut(&ModelEntry) -> Result<(), String>,
) -> Result<Vec<ModelEntry>, ModelError> {
    let wanted = resolve(selection)?;
    if policy.offline
        && let Some(entry) = wanted.iter().find(|entry| entry.kind != ModelKind::Ocr)
    {
        return Err(crate::model_cache::offline_error(policy, entry));
    }
    for entry in &wanted {
        progress(entry);
        fetcher(entry).map_err(|reason| ModelError::Fetch {
            kind: kind_label(entry.kind),
            name: entry.name.clone(),
            reason,
        })?;
    }
    Ok(wanted)
}

pub(crate) fn kind_label(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::Embedding => "embedding",
        ModelKind::Reranker => "reranker",
        ModelKind::Tokenizer => "tokenizer",
        ModelKind::Ocr => "OCR language",
    }
}

/// `selection` as listed entries, refusing a name no preset has or a model this build lacks.
fn resolve(selection: &Selection) -> Result<Vec<ModelEntry>, ModelError> {
    let available = list();
    let find = |kind: ModelKind, label: &'static str, feature: &'static str, name: &str| {
        if !available.iter().any(|entry| entry.kind == kind) {
            return Err(ModelError::NotBuilt { kind: label, feature });
        }
        available
            .iter()
            .find(|entry| entry.kind == kind && entry.name == name)
            .cloned()
            .ok_or_else(|| ModelError::Unknown {
                kind: label,
                name: name.to_string(),
            })
    };
    let mut wanted = Vec::new();
    for name in &selection.embeddings {
        wanted.push(find(ModelKind::Embedding, "embedding", "intelligence", name)?);
    }
    for name in &selection.rerankers {
        wanted.push(find(ModelKind::Reranker, "reranker", "code-search", name)?);
    }
    if selection.tokenizer {
        let name = available
            .iter()
            .find(|entry| entry.kind == ModelKind::Tokenizer)
            .map(|entry| entry.name.clone())
            .ok_or(ModelError::NotBuilt {
                kind: "tokenizer",
                feature: "tokenizer",
            })?;
        wanted.push(find(ModelKind::Tokenizer, "tokenizer", "tokenizer", &name)?);
    }
    for name in &selection.ocr {
        wanted.push(find(ModelKind::Ocr, "OCR language", "documents-ocr", name)?);
    }
    Ok(wanted)
}

#[cfg(any(
    feature = "intelligence",
    feature = "code-search",
    feature = "documents",
    feature = "tokenizer"
))]
fn fetch_kind(entry: &ModelEntry) -> Result<(), String> {
    match entry.kind {
        #[cfg(feature = "intelligence")]
        ModelKind::Embedding => xberg::embeddings::warm_model(
            &xberg::EmbeddingModelType::Preset {
                name: entry.name.clone(),
            },
            crate::config::engine::model_cache_dir(),
        )
        .map_err(|error| error.to_string()),
        #[cfg(any(feature = "code-search", feature = "documents"))]
        ModelKind::Reranker => {
            let config = xberg::core::config::RerankerConfig {
                model: xberg::core::config::RerankerModelType::Preset {
                    name: entry.name.clone(),
                },
                top_k: Some(1),
                cache_dir: crate::config::engine::model_cache_dir(),
                ..Default::default()
            };
            xberg::rerank("warm".to_string(), vec!["warm".to_string()], &config)
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
        #[cfg(feature = "tokenizer")]
        ModelKind::Tokenizer => xberg::chunking::preload_tokenizer(xberg::chunking::TokenizerSource::Pretrained(
            xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL,
        ))
        .map_err(|error| error.to_string()),
        #[cfg(feature = "documents-ocr")]
        ModelKind::Ocr => ocr::ensure(&entry.name).map(|_| ()),
        #[allow(unreachable_patterns, reason = "a kind whose feature is off has no listed entry")]
        _ => Err("not built into this binary".to_string()),
    }
}

#[cfg(not(any(
    feature = "intelligence",
    feature = "code-search",
    feature = "documents",
    feature = "tokenizer"
)))]
fn fetch_kind(_entry: &ModelEntry) -> Result<(), String> {
    Err("not built into this binary".to_string())
}

/// Verified download of the pinned Tesseract trained data for `models prefetch --ocr`.
///
/// xberg would download the same file and check its own pin, but it skips an existing file by its
/// name alone for the `fast` set, and its source URL cannot be pointed at a mirror in a test. This
/// module owns the prefetch path instead: it verifies the SHA-256 and byte size before publishing,
/// moves a file that is not the pin aside before replacing it, and honours offline mode.
#[cfg(feature = "documents-ocr")]
mod ocr {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use sha2::{Digest, Sha256};

    use crate::extract::doc_tessdata::{Pin, TESSDATA_FAST_REVISION, pin};

    /// The largest file this path reads or accepts, matching xberg's own trained-data cap.
    const MAX_TRAINEDDATA_BYTES: u64 = 64 * 1024 * 1024;
    const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

    /// What [`ensure`] did, for the caller's log and the tests.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Outcome {
        /// The pinned file was already in place.
        Present,
        /// A file that was not the pin was moved aside and the pinned one published.
        Replaced,
        /// The pinned file was downloaded and published.
        Downloaded,
    }

    /// The base of the pinned source; `<base>/<language>.traineddata` is the file.
    fn default_base() -> String {
        format!("https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/{TESSDATA_FAST_REVISION}")
    }

    /// The directory `prefetch` writes into: the operator's `tessdata_dir`, else xberg's managed
    /// `fast` cache, which OCR resolution reads when no directory is configured.
    fn target_dir() -> PathBuf {
        crate::config::engine::with(|config| config.ocr.tessdata_dir.clone()).unwrap_or_else(|| {
            xberg::ocr::TessdataManager::for_model(None, xberg::core::config::TessdataModel::Fast)
                .cache_dir()
                .to_path_buf()
        })
    }

    /// Fetch the pinned trained data for `language` into the configured directory.
    ///
    /// A file that is not the pin is moved aside (`<language>.traineddata.unverified`) rather than
    /// overwritten, so an operator's copy is recoverable; the new file is published by rename only
    /// after its SHA-256 and size match the pin.
    pub(super) fn ensure(language: &str) -> Result<Outcome, String> {
        let pin = pin(language).ok_or_else(|| {
            let languages: Vec<&str> = crate::extract::doc_tessdata::pinned_languages()
                .map(|pin| pin.language)
                .collect();
            format!(
                "no pinned trained data for '{language}'; this build pins {}",
                languages.join(", ")
            )
        })?;
        let dir = target_dir();
        let offline = crate::config::engine::with(|config| config.grammars.offline);
        ensure_from(&dir, pin, &default_base(), offline, &http_fetch)
    }

    /// [`ensure`] with the directory, pin, source base, offline flag and fetch given, so the tests
    /// can serve a controlled mirror and use a synthetic pin.
    fn ensure_from(
        dir: &Path,
        pin: &Pin<'_>,
        base: &str,
        offline: bool,
        fetch: &dyn Fn(&str) -> Result<Vec<u8>, String>,
    ) -> Result<Outcome, String> {
        let target = dir.join(format!("{}.traineddata", pin.language));
        if target.is_file() && matches_pin(&target, pin).unwrap_or(false) {
            return Ok(Outcome::Present);
        }
        if offline {
            return Err(format!(
                "{} is missing or is not the pinned {} trained data (SHA-256 {}), and offline mode \
                 forbids the download; run `basemind models prefetch --ocr {}` on a connected machine \
                 and copy the file there",
                target.display(),
                pin.language,
                pin.sha256,
                pin.language
            ));
        }
        // Fetch and verify before touching the operator's file: a failed download must leave the
        // directory exactly as it was.
        let url = format!("{base}/{}.traineddata", pin.language);
        let bytes = fetch(&url)?;
        verify(&bytes, pin, &url)?;
        std::fs::create_dir_all(dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
        let replaced = target.exists() && !matches_pin(&target, pin).unwrap_or(false);
        let aside = if replaced {
            let aside = move_aside(&target)?;
            tracing::warn!(
                file = %target.display(),
                moved_to = %aside.display(),
                "a tessdata file that is not the pinned one was moved aside"
            );
            Some(aside)
        } else {
            None
        };
        match publish(dir, &target, &bytes, pin) {
            Ok(()) => Ok(if replaced {
                Outcome::Replaced
            } else {
                Outcome::Downloaded
            }),
            Err(error) => {
                // Put the operator's file back when publishing the verified bytes failed, so a
                // transient error never leaves the directory without trained data.
                if let Some(aside) = aside {
                    let _ = std::fs::rename(&aside, &target);
                }
                Err(error)
            }
        }
    }

    /// Whether `path` is exactly the pinned file (size first, so a huge file is never read).
    fn matches_pin(path: &Path, pin: &Pin<'_>) -> std::io::Result<bool> {
        let metadata = std::fs::metadata(path)?;
        if !metadata.is_file() || metadata.len() != pin.size {
            return Ok(false);
        }
        let bytes = std::fs::read(path)?;
        Ok(hex::encode(Sha256::digest(&bytes)) == pin.sha256)
    }

    /// Refuse bytes that are not exactly the pinned file. Nothing is written on a mismatch.
    fn verify(bytes: &[u8], pin: &Pin<'_>, url: &str) -> Result<(), String> {
        if bytes.len() as u64 != pin.size {
            return Err(format!(
                "{url} returned {} bytes, not the pinned {} for {}; nothing was written",
                bytes.len(),
                pin.size,
                pin.language
            ));
        }
        let actual = hex::encode(Sha256::digest(bytes));
        if actual != pin.sha256 {
            return Err(format!(
                "{url} returned SHA-256 {actual}, not the pinned {} for {}; nothing was written",
                pin.sha256, pin.language
            ));
        }
        Ok(())
    }

    /// Move a file that is not the pin to a free `<name>.unverified[.N]` beside it.
    fn move_aside(target: &Path) -> Result<PathBuf, String> {
        let stem = target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("traineddata");
        let mut aside = target.with_file_name(format!("{stem}.unverified"));
        let mut counter = 1u32;
        while aside.exists() {
            aside = target.with_file_name(format!("{stem}.unverified.{counter}"));
            counter += 1;
        }
        std::fs::rename(target, &aside).map_err(|error| {
            format!(
                "move {} aside to {}: {error}; make the directory writable or remove the file",
                target.display(),
                aside.display()
            )
        })?;
        Ok(aside)
    }

    /// Write the verified bytes beside `target` and rename them into place.
    fn publish(dir: &Path, target: &Path, bytes: &[u8], pin: &Pin<'_>) -> Result<(), String> {
        use std::io::Write as _;

        let mut temp = tempfile::NamedTempFile::new_in(dir)
            .map_err(|error| format!("create a temporary file in {}: {error}", dir.display()))?;
        temp.write_all(bytes)
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|error| format!("write {}: {error}", temp.path().display()))?;
        match temp.persist(target) {
            Ok(_) => Ok(()),
            // ~keep Another writer published between the check and the rename; keep its file when
            // it is the pin, so a concurrent prefetch is not an error.
            Err(_error) if matches_pin(target, pin).unwrap_or(false) => Ok(()),
            Err(error) => Err(format!(
                "publish {}: {}; remove the file and run prefetch again",
                target.display(),
                error.error
            )),
        }
    }

    /// Fetch `url` through the process environment's proxy settings, with xberg's size cap.
    fn http_fetch(url: &str) -> Result<Vec<u8>, String> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(DOWNLOAD_TIMEOUT))
            .build()
            .into();
        get(&agent, url, MAX_TRAINEDDATA_BYTES)
    }

    fn get(agent: &ureq::Agent, url: &str, max_bytes: u64) -> Result<Vec<u8>, String> {
        let response = agent.get(url).call().map_err(|error| format!("GET {url}: {error}"))?;
        if response.status() != 200 {
            return Err(format!("GET {url}: HTTP {}", response.status()));
        }
        response
            .into_body()
            .with_config()
            .limit(max_bytes)
            .read_to_vec()
            .map_err(|error| format!("GET {url}: {error}"))
    }

    #[cfg(test)]
    mod tests {
        //! Tests for the verified Tesseract trained-data download (`models::ocr`).
        //!
        //! Every download here goes to a loopback HTTP server the test controls, so no test reaches the
        //! network. One serves the modified file and asserts it is rejected before anything is published;
        //! another serves the pinned bytes and asserts only the pinned file was fetched.

        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::path::Path;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use sha2::{Digest, Sha256};

        use super::{MAX_TRAINEDDATA_BYTES, Outcome, ensure_from, get};
        use crate::extract::doc_tessdata::Pin;

        /// An agent that never consults a proxy from the environment, so a developer's `HTTP_PROXY` cannot
        /// steal a request meant for the loopback mirror.
        fn direct_agent() -> ureq::Agent {
            ureq::Agent::config_builder()
                .proxy(None)
                .timeout_global(Some(Duration::from_secs(10)))
                .build()
                .into()
        }

        fn fetch_direct(url: &str) -> Result<Vec<u8>, String> {
            get(&direct_agent(), url, MAX_TRAINEDDATA_BYTES)
        }

        /// Serve `body` once with `status` and return the base URL and how many requests arrived.
        fn serve_once(body: Vec<u8>, status: u16) -> (String, Arc<AtomicUsize>) {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind the mirror");
            let base = format!("http://{}", listener.local_addr().expect("mirror address"));
            let seen = Arc::new(AtomicUsize::new(0));
            let requests = Arc::clone(&seen);
            std::thread::spawn(move || {
                for stream in listener.incoming().take(1) {
                    let Ok(mut stream) = stream else { continue };
                    requests.fetch_add(1, Ordering::SeqCst);
                    let mut reader = BufReader::new(stream.try_clone().expect("clone the connection"));
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                    loop {
                        let mut header = String::new();
                        match reader.read_line(&mut header) {
                            Ok(0) | Err(_) => break,
                            Ok(_) if header == "\r\n" => break,
                            Ok(_) => {}
                        }
                    }
                    let (reason, body) = if status == 200 {
                        ("OK", body.clone())
                    } else {
                        ("Error", Vec::new())
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(&body);
                }
            });
            (base, seen)
        }

        fn pin_of<'a>(language: &'a str, body: &[u8], sha256: &'a str) -> Pin<'a> {
            Pin {
                language,
                sha256,
                size: body.len() as u64,
            }
        }

        fn sha256_hex(bytes: &[u8]) -> String {
            hex::encode(Sha256::digest(bytes))
        }

        #[test]
        fn the_pinned_file_is_published_from_the_mirror() {
            let body = b"the pinned model".to_vec();
            let expected = sha256_hex(&body);
            let pin = pin_of("eng", &body, &expected);
            let dir = tempfile::tempdir().expect("tempdir");
            let (base, seen) = serve_once(body.clone(), 200);

            let outcome = ensure_from(dir.path(), &pin, &base, false, &fetch_direct).expect("publish");

            assert_eq!(outcome, Outcome::Downloaded);
            assert_eq!(std::fs::read(dir.path().join("eng.traineddata")).unwrap(), body);
            assert_eq!(seen.load(Ordering::SeqCst), 1, "only the pinned file is fetched");
        }

        #[test]
        fn a_modified_file_from_the_mirror_is_rejected_and_never_published() {
            let pinned = b"the pinned model".to_vec();
            // Same size, one byte different: only the SHA-256 can tell this from the pin.
            let mut served = pinned.clone();
            served[0] = b'T';
            let expected = sha256_hex(&pinned);
            let pin = pin_of("eng", &pinned, &expected);
            let dir = tempfile::tempdir().expect("tempdir");
            let (base, seen) = serve_once(served, 200);

            let error =
                ensure_from(dir.path(), &pin, &base, false, &fetch_direct).expect_err("a wrong hash is refused");

            assert_eq!(seen.load(Ordering::SeqCst), 1);
            assert!(error.contains("SHA-256"), "{error}");
            assert!(error.contains(&expected), "the error names the pin: {error}");
            assert!(
                !dir.path().join("eng.traineddata").exists(),
                "a file whose hash is wrong must never become the trained data OCR loads"
            );
            assert_eq!(
                std::fs::read_dir(dir.path()).unwrap().count(),
                0,
                "the rejected download leaves no temporary file behind"
            );
        }

        #[test]
        fn a_wrong_file_is_moved_aside_and_replaced_by_the_pin() {
            let pinned = b"the pinned model".to_vec();
            let expected = sha256_hex(&pinned);
            let pin = pin_of("eng", &pinned, &expected);
            let dir = tempfile::tempdir().expect("tempdir");
            let target = dir.path().join("eng.traineddata");
            std::fs::write(&target, b"operator model, not the pin").unwrap();
            let (base, _) = serve_once(pinned.clone(), 200);

            let outcome = ensure_from(dir.path(), &pin, &base, false, &fetch_direct).expect("replace the wrong file");

            assert_eq!(outcome, Outcome::Replaced);
            assert_eq!(std::fs::read(&target).unwrap(), pinned);
            assert_eq!(
                std::fs::read(dir.path().join("eng.traineddata.unverified")).unwrap(),
                b"operator model, not the pin",
                "the replaced file is kept beside the pinned one"
            );
        }

        #[test]
        fn a_failed_download_leaves_the_operator_file_in_place() {
            let pinned = b"the pinned model".to_vec();
            let expected = sha256_hex(&pinned);
            let pin = pin_of("eng", &pinned, &expected);
            let dir = tempfile::tempdir().expect("tempdir");
            let target = dir.path().join("eng.traineddata");
            std::fs::write(&target, b"operator model, not the pin").unwrap();
            let (base, _) = serve_once(Vec::new(), 500);

            let error = ensure_from(dir.path(), &pin, &base, false, &fetch_direct).expect_err("the mirror fails");

            assert!(error.contains("500"), "{error}");
            assert_eq!(
                std::fs::read(&target).unwrap(),
                b"operator model, not the pin",
                "a failed download must not move the operator's file aside"
            );
            assert!(
                !dir.path().join("eng.traineddata.unverified").exists(),
                "nothing was moved aside"
            );
        }

        #[test]
        fn a_wrong_hash_leaves_the_operator_file_in_place() {
            let pinned = b"the pinned model".to_vec();
            let expected = sha256_hex(&pinned);
            let pin = pin_of("eng", &pinned, &expected);
            let dir = tempfile::tempdir().expect("tempdir");
            let target = dir.path().join("eng.traineddata");
            std::fs::write(&target, b"operator model, not the pin").unwrap();
            let (base, seen) = serve_once(b"a modified model".to_vec(), 200);

            let error = ensure_from(dir.path(), &pin, &base, false, &fetch_direct).expect_err("the hash differs");

            assert!(error.contains("SHA-256"), "{error}");
            assert_eq!(
                seen.load(Ordering::SeqCst),
                1,
                "the modified file was fetched before it was rejected"
            );
            assert_eq!(
                std::fs::read(&target).unwrap(),
                b"operator model, not the pin",
                "an unverified download must not move the operator's file aside"
            );
            assert!(!dir.path().join("eng.traineddata.unverified").exists());
        }

        #[test]
        fn a_file_that_is_already_the_pin_is_not_fetched() {
            let pinned = b"the pinned model".to_vec();
            let expected = sha256_hex(&pinned);
            let pin = pin_of("eng", &pinned, &expected);
            let dir = tempfile::tempdir().expect("tempdir");
            std::fs::write(dir.path().join("eng.traineddata"), &pinned).unwrap();

            let outcome = ensure_from(dir.path(), &pin, "http://127.0.0.1:9", false, &|_: &str| {
                panic!("a file that is already the pin must not be downloaded again")
            })
            .expect("present");

            assert_eq!(outcome, Outcome::Present);
        }

        #[test]
        fn offline_refuses_a_missing_file_without_a_fetch() {
            let pinned = b"the pinned model".to_vec();
            let expected = sha256_hex(&pinned);
            let pin = pin_of("eng", &pinned, &expected);
            let dir = tempfile::tempdir().expect("tempdir");

            let error = ensure_from(dir.path(), &pin, "http://127.0.0.1:9", true, &|_: &str| {
                panic!("offline mode must not attempt a download")
            })
            .expect_err("offline refuses");

            assert!(error.contains("offline mode forbids the download"), "{error}");
            assert!(error.contains("models prefetch --ocr eng"), "{error}");
            assert!(!Path::new(&dir.path().join("eng.traineddata")).exists());
        }

        #[test]
        fn a_server_error_is_reported_without_publishing() {
            let pinned = b"the pinned model".to_vec();
            let expected = sha256_hex(&pinned);
            let pin = pin_of("eng", &pinned, &expected);
            let dir = tempfile::tempdir().expect("tempdir");
            let (base, _) = serve_once(Vec::new(), 503);

            let error = ensure_from(dir.path(), &pin, &base, false, &fetch_direct).expect_err("status refused");

            assert!(error.contains("503"), "{error}");
            assert!(!dir.path().join("eng.traineddata").exists());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_selection_fetches_nothing() {
        let mut seen = 0;
        let fetched = prefetch(&Selection::default(), |_| seen += 1).expect("nothing to fail");
        assert!(fetched.is_empty());
        assert_eq!(seen, 0);
    }

    fn policy(offline: bool, cache: &std::path::Path) -> ModelPolicy {
        ModelPolicy {
            offline,
            cache_dir: Some(cache.to_path_buf()),
        }
    }

    #[cfg(feature = "tokenizer")]
    #[test]
    fn prefetch_hands_every_selected_model_to_the_fetcher_in_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let selection = Selection {
            tokenizer: true,
            ..Selection::defaults()
        };
        let expected = resolve(&selection).expect("defaults resolve");
        let (mut announced, mut fetched) = (Vec::new(), Vec::new());

        let done = prefetch_with(
            &selection,
            &policy(false, dir.path()),
            |entry| announced.push(entry.name.clone()),
            |entry| {
                fetched.push(entry.name.clone());
                Ok(())
            },
        )
        .expect("a stub that succeeds");

        let names: Vec<String> = expected.iter().map(|e| e.name.clone()).collect();
        assert_eq!(done, expected);
        assert_eq!(fetched, names);
        assert_eq!(announced, names);
    }

    #[test]
    fn prefetch_stops_at_the_first_failing_fetch_and_names_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let selection = Selection::defaults();
        let wanted = resolve(&selection).expect("defaults resolve");
        if wanted.len() < 2 {
            return;
        }
        let mut calls = 0;

        let error = prefetch_with(
            &selection,
            &policy(false, dir.path()),
            |_| {},
            |_| {
                calls += 1;
                Err("connection refused".to_string())
            },
        )
        .expect_err("the stub fails");

        assert_eq!(calls, 1, "no model after the failed one is fetched");
        assert!(
            matches!(&error, ModelError::Fetch { name, reason, .. } if name == &wanted[0].name && reason == "connection refused"),
            "{error}"
        );
    }

    #[cfg(feature = "intelligence")]
    #[test]
    fn prefetch_under_an_offline_policy_never_reaches_the_fetcher() {
        let dir = tempfile::tempdir().expect("tempdir");
        let preset = list()
            .into_iter()
            .find(|e| e.kind == ModelKind::Embedding)
            .expect("a preset");
        let selection = Selection {
            embeddings: vec![preset.name.clone()],
            ..Selection::default()
        };
        let calls = std::cell::Cell::new(0);

        let error = prefetch_with(
            &selection,
            &policy(true, dir.path()),
            |_| calls.set(calls.get() + 1),
            |_| {
                calls.set(calls.get() + 1);
                Ok(())
            },
        )
        .expect_err("offline");

        assert_eq!(calls.get(), 0, "no download starts under an offline policy");
        assert!(matches!(error, ModelError::Offline { .. }), "{error}");
        assert!(error.to_string().contains("--embedding"), "{error}");
    }

    #[test]
    fn an_unknown_preset_is_refused_before_any_fetch() {
        let selection = Selection {
            embeddings: vec!["no-such-preset".to_string()],
            ..Selection::default()
        };
        let mut seen = 0;
        let error = prefetch(&selection, |_| seen += 1).expect_err("refused");
        assert_eq!(seen, 0, "no download starts for a name that is not a preset");
        assert!(
            matches!(error, ModelError::Unknown { .. } | ModelError::NotBuilt { .. }),
            "{error}"
        );
    }

    #[test]
    fn the_defaults_name_only_models_this_build_lists() {
        let defaults = Selection::defaults();
        let listed = list();
        for name in &defaults.embeddings {
            assert!(
                listed.iter().any(|e| e.kind == ModelKind::Embedding && &e.name == name),
                "{name}"
            );
        }
        for name in &defaults.rerankers {
            assert!(
                listed.iter().any(|e| e.kind == ModelKind::Reranker && &e.name == name),
                "{name}"
            );
        }
        for name in &defaults.ocr {
            assert!(
                listed.iter().any(|e| e.kind == ModelKind::Ocr && &e.name == name),
                "{name}"
            );
        }
        assert_eq!(
            defaults.tokenizer,
            listed.iter().any(|e| e.kind == ModelKind::Tokenizer)
        );
    }

    #[test]
    fn an_unpinned_ocr_language_is_refused_before_any_fetch() {
        let selection = Selection {
            ocr: vec!["no-such-language".to_string()],
            ..Selection::default()
        };
        let mut seen = 0;
        let error = prefetch(&selection, |_| seen += 1).expect_err("refused");
        assert_eq!(seen, 0, "no download starts for a language that is not pinned");
        assert!(
            matches!(error, ModelError::Unknown { .. } | ModelError::NotBuilt { .. }),
            "{error}"
        );
    }

    fn demo_entry() -> ModelEntry {
        ModelEntry {
            kind: ModelKind::Embedding,
            name: "demo".to_string(),
            repo: "acme/demo".to_string(),
            description: "a fixture".to_string(),
        }
    }

    #[test]
    fn a_cached_model_reports_the_files_a_bundle_carries() {
        let root = tempfile::tempdir().unwrap();
        let snapshot = root.path().join("models--acme--demo").join("snapshots").join("abc123");
        std::fs::create_dir_all(&snapshot).unwrap();
        std::fs::write(snapshot.join("config.json"), b"{}").unwrap();
        std::fs::write(snapshot.join("model.onnx"), b"weights").unwrap();

        let files = cached_files(&[demo_entry()], root.path()).expect("a cached model");

        let relatives: Vec<String> = files
            .iter()
            .map(|file| file.relative.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            relatives,
            [
                "models--acme--demo/snapshots/abc123/config.json",
                "models--acme--demo/snapshots/abc123/model.onnx"
            ]
        );
        assert_eq!(files[0].model, "demo");
        assert_eq!(files[0].kind, ModelKind::Embedding);
        assert_eq!(files[1].size, 7);
    }

    #[test]
    fn a_model_that_was_never_prefetched_is_named_with_the_command_that_fetches_it() {
        let root = tempfile::tempdir().unwrap();
        let error = cached_files(&[demo_entry()], root.path()).expect_err("nothing is cached");
        let message = error.to_string();
        assert!(message.contains("demo"), "{message}");
        assert!(
            message.contains("basemind models prefetch --embedding demo"),
            "{message}"
        );
        assert!(message.contains("acme/demo"), "{message}");
    }

    #[test]
    fn a_snapshot_directory_with_no_files_is_not_a_cached_model() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("models--acme--demo").join("snapshots")).unwrap();
        let error = cached_files(&[demo_entry()], root.path()).expect_err("no files");
        assert!(error.to_string().contains("holds no snapshot files"), "{error}");
    }

    #[cfg(feature = "documents-ocr")]
    #[test]
    fn english_trained_data_is_listed_with_its_repository() {
        let entry = list().into_iter().find(|e| e.kind == ModelKind::Ocr).expect("listed");
        assert_eq!(entry.name, "eng");
        assert_eq!(entry.repo, "tesseract-ocr/tessdata_fast");
    }

    #[cfg(feature = "tokenizer")]
    #[test]
    fn the_tokenizer_is_listed_by_its_repository() {
        let entry = list()
            .into_iter()
            .find(|e| e.kind == ModelKind::Tokenizer)
            .expect("listed");
        assert_eq!(entry.name, xberg::chunking::DEFAULT_COUNT_TOKENS_MODEL);
    }
}
