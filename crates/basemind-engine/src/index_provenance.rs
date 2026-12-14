//! What an index is an index of: the revision it was scanned at, the build that wrote it, where it
//! came from, and a bounded record of the passes that changed it.
//!
//! The record is part of the view's file map (an additive field), so it travels wherever the map
//! does. It holds no absolute path and no host name: a commit and tree id, version and format
//! numbers, config digests and an embedding model name.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{Config, rules};
use crate::git::Repo;
use crate::scanner::ScanSource;
use crate::store::Store;

/// How many passes [`Provenance::history`] keeps; the oldest are dropped first.
pub const HISTORY_MAX: usize = 32;

/// Where an index's contents came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OriginKind {
    /// Built by a scan on this machine.
    Scanned,
    /// Taken over from an exported index and brought up to date by scans.
    Imported,
}

/// The state of the source a pass indexed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Revision {
    /// The 40-hex commit the source was at; absent outside a git repository or for a source that is
    /// not a commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The 40-hex tree of that commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// Whether the work tree differed from the commit (a modified, staged or untracked file).
    #[serde(default)]
    pub dirty: bool,
}

/// The build that wrote an index: what a reader needs to judge whether the index still matches the
/// binary and the configuration that would scan the same tree today.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Builder {
    /// The basemind version.
    pub version: String,
    /// The blob and file-map format ([`crate::version::BLOB_FORMAT`]).
    pub format: u16,
    /// The extract epoch ([`crate::extract::EXTRACT_EPOCH`]).
    pub extract_epoch: u16,
    /// The code-chunking digest ([`rules::code_digest`]).
    pub code_digest: String,
    /// The document digest ([`rules::doc_digest`]).
    pub doc_digest: String,
    /// The embedding preset vectors are produced under.
    pub embedding_model: String,
}

impl Builder {
    /// The build of this binary under `config`.
    pub fn current(config: &Config) -> Self {
        Self::current_with_component(config, None)
    }

    /// [`Self::current`] with the engine tag of a documents helper that answered, when one did: the
    /// tag is part of the document digest (#855).
    pub fn current_with_component(config: &Config, component_tag: Option<&str>) -> Self {
        let doc_digest = rules::doc_digest(&config.documents, &config.resources);
        let doc_digest = match component_tag {
            Some(tag) => rules::mark_component(doc_digest, tag),
            None => doc_digest,
        };
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
            format: crate::version::BLOB_FORMAT,
            extract_epoch: crate::extract::EXTRACT_EPOCH,
            code_digest: rules::code_digest(&config.code_search),
            doc_digest,
            embedding_model: config.documents.embedding_preset.clone(),
        }
    }
}

/// One pass that changed the index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Step {
    /// Whether the pass built the index or took it over.
    pub origin: OriginKind,
    /// What the pass indexed, when it indexed a revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Revision>,
    /// A caller-chosen name for an imported index; never a path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The blake3 of the archive an imported index came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_digest: Option<String>,
    /// Seconds since the Unix epoch when the pass finished.
    pub at: u64,
}

/// What an index is an index of, as `index_status` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Provenance {
    /// The revision the latest pass indexed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<Revision>,
    /// The build that ran the latest pass.
    pub builder: Builder,
    /// How the index began: `scanned` until an import marks it `imported`.
    pub origin: OriginKind,
    /// The passes that changed the index, oldest first, at most [`HISTORY_MAX`].
    pub history: Vec<Step>,
}

impl Provenance {
    /// The provenance of an index a scan has just brought up to date.
    ///
    /// `previous` is what the index recorded before the pass: its history is kept and extended, and
    /// its origin carries over, so an imported index stays `imported` through the scans that follow.
    pub fn after_scan(previous: Option<&Self>, revision: Option<Revision>, builder: Builder, at: u64) -> Self {
        let origin = previous.map_or(OriginKind::Scanned, |p| p.origin);
        let mut history = previous.map(|p| p.history.clone()).unwrap_or_default();
        let step = Step {
            origin: OriginKind::Scanned,
            revision: revision.clone(),
            label: None,
            archive_digest: None,
            at,
        };
        match history.last_mut() {
            // Passes over one revision (a watcher's batches) are one step, so they cannot push the
            // history of earlier revisions out.
            Some(last) if last.origin == step.origin && last.revision == step.revision => last.at = at,
            _ => history.push(step),
        }
        Self::bounded(revision, builder, origin, history)
    }

    /// The provenance of an index taken over from an archive, on top of what it recorded before.
    pub fn after_import(
        previous: Option<&Self>,
        builder: Builder,
        label: Option<String>,
        archive_digest: String,
        at: u64,
    ) -> Self {
        let revision = previous.and_then(|p| p.revision.clone());
        let mut history = previous.map(|p| p.history.clone()).unwrap_or_default();
        history.push(Step {
            origin: OriginKind::Imported,
            revision: revision.clone(),
            label,
            archive_digest: Some(archive_digest),
            at,
        });
        Self::bounded(revision, builder, OriginKind::Imported, history)
    }

    fn bounded(revision: Option<Revision>, builder: Builder, origin: OriginKind, mut history: Vec<Step>) -> Self {
        let excess = history.len().saturating_sub(HISTORY_MAX);
        history.drain(..excess);
        Self {
            revision,
            builder,
            origin,
            history,
        }
    }
}

/// The revision `repo` is at: its `HEAD` commit and tree, and whether the work tree differs.
/// `None` when `HEAD` names no commit (an unborn branch).
pub fn working_tree_revision(repo: &Repo) -> Option<Revision> {
    let commit = repo.resolve_rev("HEAD").ok()?;
    let tree = repo.resolve_rev("HEAD^{tree}").ok();
    let dirty = match repo.status_porcelain() {
        Ok(status) => [
            &status.staged_added,
            &status.staged_modified,
            &status.staged_deleted,
            &status.modified,
            &status.untracked,
        ]
        .iter()
        .any(|bucket| !bucket.is_empty()),
        Err(_) => true,
    };
    Some(Revision {
        commit: Some(commit),
        tree,
        dirty,
    })
}

/// The revision of the commit `sha` in `repo`; a commit is never dirty.
pub fn commit_revision(repo: &Repo, sha: &str) -> Revision {
    Revision {
        commit: Some(sha.to_string()),
        tree: repo.resolve_rev(&format!("{sha}^{{tree}}")).ok(),
        dirty: false,
    }
}

/// The revision of the repository at `root`, when it is one's checkout root.
pub fn revision_at(root: &Path) -> Option<Revision> {
    let repo = Repo::discover(root).ok()?;
    if !repo.has_work_tree() || !repo.origin_is_workdir() {
        return None;
    }
    working_tree_revision(&repo)
}

/// Record on `store`'s index that a whole pass over `source` has just finished under `config`.
pub(crate) fn record_scan(store: &mut Store, root: &Path, config: &Config, source: &ScanSource) {
    let revision = match source {
        ScanSource::WorkingTree => revision_at(root),
        ScanSource::Rev { repo, sha } => Some(commit_revision(repo, sha)),
        _ => None,
    };
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let tag = store.document_extractor().and_then(|extractor| extractor.engine_tag());
    store.index.provenance = Some(Provenance::after_scan(
        store.index.provenance.as_ref(),
        revision,
        Builder::current_with_component(config, tag.as_deref()),
        at,
    ));
}

#[cfg(test)]
#[path = "index_provenance_tests.rs"]
mod tests;
