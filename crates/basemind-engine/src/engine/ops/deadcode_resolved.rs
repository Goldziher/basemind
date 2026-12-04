//! Resolved references for the symbol pass of `basemind code deadcode` (#589).
//!
//! For the languages whose references the intel layer resolves (JavaScript, TypeScript, Python,
//! Java), a name spelled in code no longer proves a use: a definition no resolved reference binds
//! to is reported at `medium` while other identifiers spell its name, instead of being dropped.
//! Resolution facts a file lacks, or computed by a fallback engine, say nothing, so such a file
//! keeps the name-token judgement.

use std::cell::RefCell;

use ahash::AHashMap;

use super::deadcode_symbols::Candidate;
use crate::engine::MapCache;
use crate::engine::files::Sweep;
use crate::engine::freshness;
use crate::engine::refs::intel::identifier_at;
use crate::index::view::IndexView;
use crate::path::RelPath;
use crate::store::Store;

/// The languages whose definitions the resolve pass binds uses to.
const RESOLVED_LANGUAGES: &[&str] = &["javascript", "typescript", "tsx", "python", "java"];

/// The definition identifiers of one file the resolve pass recorded: byte offset and name.
type Definitions = Vec<(u32, Box<str>)>;

/// The resolved references of candidates, reading each file's resolution facts once.
pub(super) struct ResolvedUses<'a, 'b> {
    store: &'a Store,
    view: &'a dyn IndexView,
    sweep: &'a Sweep<'b>,
    cache: &'a MapCache,
    definitions: RefCell<AHashMap<RelPath, Option<Definitions>>>,
}

impl<'a, 'b> ResolvedUses<'a, 'b> {
    pub(super) fn new(store: &'a Store, view: &'a dyn IndexView, sweep: &'a Sweep<'b>, cache: &'a MapCache) -> Self {
        Self {
            store,
            view,
            sweep,
            cache,
            definitions: RefCell::new(AHashMap::new()),
        }
    }

    /// How many resolved references bind to `candidate`: `None` when its language is not resolved
    /// or its file has no trustworthy resolution facts.
    pub(super) fn count(&self, candidate: &Candidate, path: &RelPath, name: &str) -> Option<usize> {
        if !RESOLVED_LANGUAGES.contains(&candidate.language) {
            return None;
        }
        let mut loaded = self.definitions.borrow_mut();
        let definitions = loaded
            .entry(path.clone())
            .or_insert_with(|| self.definitions_of(path))
            .as_ref()?;
        Some(
            definitions
                .iter()
                .filter(|(at, defined)| {
                    (candidate.start_byte..candidate.end_byte.max(candidate.start_byte.saturating_add(1))).contains(at)
                        && &**defined == name
                })
                .map(|(at, _)| self.view.references_to(path, *at).len())
                .sum(),
        )
    }

    /// The identifiers `path`'s precise resolution facts define, or `None` when the file was edited
    /// since the scan, has no facts, or its facts came from a fallback engine.
    fn definitions_of(&self, path: &RelPath) -> Option<Definitions> {
        let meta = self.cache.meta(path)?;
        let disk = self.sweep.path(path)?;
        let live = freshness::load(&disk, meta.into(), self.sweep.max_file_bytes()).ok()?;
        if !live.fresh {
            return None;
        }
        let refs = self.store.read_resolved_by_hex(&meta.hash_hex).ok().flatten()?;
        if refs.degraded_reason.is_some() {
            return None;
        }
        let mut starts: Vec<u32> = refs
            .intra
            .iter()
            .map(|edge| edge.def_start)
            .chain(refs.exports.iter().map(|export| export.name_start))
            .collect();
        starts.sort_unstable();
        starts.dedup();
        Some(
            starts
                .into_iter()
                .map(|at| (at, identifier_at(&live.bytes, at).into_boxed_str()))
                .collect(),
        )
    }
}
