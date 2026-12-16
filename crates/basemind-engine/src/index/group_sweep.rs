//! The group sweep (ADR-0028 rule 10, ADR-0036 rules 8 and 9): deletes the content-keyed rows no
//! view of a repository group holds any more, and the rows of views that are gone.
//!
//! Symbol and call rows are keyed by content and shared by every view; no scan deletes the rows of a
//! content it stops holding. The sweep does, at the end of a full pass that finds the group owing
//! one ([`META_CONTENT_SWEEP_OWED`], set in the batch of every path write) or a view retired. A
//! content is live while a file map of the group names it (the caller reads them), or while a
//! view's writer has staged it and no file map that view wrote names it yet: the pending set.
//!
//! Concurrency, all within the process holding the group lock (no other process writes the group):
//!
//! - A writer registers a content as pending, and reads the rows stored under it, while it holds the
//!   group gate shared ([`super::IndexDb::bm25_gate`]); the sweep re-checks the pending set and
//!   commits each delete batch holding it exclusively. So a write either registered before the
//!   check, and its content is kept, or reads the rows after the delete and writes them again.
//! - A file map written while a sweep runs may name a content the sweep read no map naming: its
//!   pending entry outlives that write until the sweep ends ([`PendingContents::settle`]).
//! - A view is unsettled from its first path write (an upsert or a removal) until it writes its
//!   file map. The debt is cleared only when no view is unsettled: a pass still running may write a
//!   file map that drops a content the sweep found named.
//! - A sweep that kept the debt for that reason is not repeated while nothing it depended on
//!   changed: the debt token is the one it read, and no view settled or was dropped since
//!   ([`PendingContents::deferred`]). A pass that failed before writing its file map keeps its view
//!   unsettled for as long as a handle holds it open, and would otherwise cost every full pass of
//!   the group the whole content sweep.
//!
//! Which contents to check is kept as an account of candidates (`PendingContents::candidates`): the
//! contents a published file map stopped naming, and the ones a writer staged that no map named. A
//! sweep checks only those once the process has swept before. The account is incomplete, and the
//! next sweep reads every content row, when a view's first publication has no previous keys (every
//! first publish of a view in this process, so each costs one full walk), a view is retired or its
//! writes abandoned, a debt is owed outside a writer, or a sweep took the account and did not
//! finish.
//!
//! A view is retired when its view directory is gone (the workspace reaper or the cache budget
//! removed it) and no handle of this process has it open or claimed. Its record is replaced by a
//! tombstone in one synced commit that also owes the content sweep, so no open allocates its id
//! again and its contents are swept even after a crash; its rows are deleted; then the tombstone
//! goes. A sweep finishes the tombstones a crash left first.

use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use fjall::PersistMode;

use super::group::{GroupDb, SHARED_PARTS, view_record};
use super::keys::{CONTENT_KEY_LEN, ContentKey};
use super::live_keys::LiveKeys;
use super::scoped::Scoped;
use super::view::Part;
use super::{IndexDb, IndexError};

/// Group `meta`: a token present while the shared symbol and call rows may hold a content no view
/// names.
pub(crate) const META_CONTENT_SWEEP_OWED: &[u8] = b"\xffgroup/content_sweep_owed";
/// Group `meta`: `<prefix><view id>`, a retired view whose rows may not all be deleted yet.
const META_RETIRED_VIEW: &[u8] = b"\xffgroup/retired_view/";
/// Contents deleted per commit, each batch under the gate held exclusively.
const SWEEP_BATCH_CONTENTS: usize = 256;

/// The path writes of one unsettled view: see [`PendingContents`].
#[derive(Default)]
struct ViewPending {
    /// Each content key the view's writer staged, with the sequence number of its latest
    /// registration.
    keys: AHashMap<ContentKey, u64>,
    /// Each content hash whose grep bloom row the view's writer staged, as `keys` holds them.
    blooms: AHashMap<Box<str>, u64>,
    /// The sequence number of the view's latest path write.
    last_write: u64,
}

/// The path writes each view's writer made that no file map the view wrote reflects yet: the
/// content keys it staged, which are live, and whether it is unsettled at all. See the module docs.
#[derive(Default)]
pub struct PendingContents {
    seq: u64,
    /// The unsettled views.
    by_view: AHashMap<u32, ViewPending>,
    sweeping: bool,
    /// Views that wrote a file map while the sweep ran, with the sequence number then: their writes
    /// up to it are settled when the sweep ends.
    settled_while_sweeping: AHashMap<u32, u64>,
    /// Bumped whenever a view's writes are settled or dropped: a sweep may then find a content dead
    /// that the last one kept.
    changes: u64,
    /// The debt token a sweep kept only because a view was unsettled, with [`Self::changes`] then.
    deferred: Option<(u64, u64)>,
    /// The contents that may be dead: each one a view's file map stopped naming, or a writer staged
    /// and no map named, since the sweep that last emptied this set. `None` when that account is
    /// incomplete (the process has not swept yet, a view was retired or abandoned), so the next sweep
    /// reads every content row instead of only these.
    candidates: Option<AHashSet<ContentKey>>,
}

impl PendingContents {
    fn write(&mut self, view_id: u32) -> &mut ViewPending {
        self.seq += 1;
        let pending = self.by_view.entry(view_id).or_default();
        pending.last_write = self.seq;
        pending
    }

    fn register(&mut self, view_id: u32, key: ContentKey) {
        let seq = self.seq + 1;
        self.write(view_id).keys.insert(key, seq);
    }

    fn register_bloom(&mut self, view_id: u32, hash_hex: &str) {
        let seq = self.seq + 1;
        self.write(view_id).blooms.insert(hash_hex.into(), seq);
    }

    /// The view wrote its file map: every key it staged so far is named by it, or was dropped.
    fn settle(&mut self, view_id: u32) {
        if self.sweeping {
            self.settled_while_sweeping.insert(view_id, self.seq);
        } else if self.by_view.remove(&view_id).is_some() {
            self.changes += 1;
        }
    }

    /// Drop the writes of every view `keep` rejects. A dropped view's staged rows may name no file
    /// map, so the candidates no longer account for every dead content.
    fn drop_views(&mut self, keep: impl Fn(u32) -> bool) {
        let before = self.by_view.len();
        self.by_view.retain(|view_id, _| keep(*view_id));
        if self.by_view.len() != before {
            self.changes += 1;
            self.candidates = None;
        }
    }

    /// The view wrote the file map `live`, which replaced `previous`: the contents it stopped
    /// naming, and the ones its writer staged that the map never named, may now be dead.
    fn note_published(&mut self, view_id: u32, previous: Option<&LiveKeys>, live: &LiveKeys) {
        if self.candidates.is_some() {
            match previous {
                None => self.candidates = None,
                Some(previous) => {
                    let mut dead: Vec<ContentKey> = Vec::new();
                    if previous.fingerprint() != live.fingerprint() {
                        dead.extend(previous.keys().filter(|key| live.holders(key).is_empty()));
                    }
                    if let Some(staged) = self.by_view.get(&view_id) {
                        dead.extend(staged.keys.keys().filter(|key| live.holders(key).is_empty()));
                    }
                    self.add_candidates(dead);
                }
            }
        }
        self.settle(view_id);
    }

    /// Note `dead` as contents that may be dead. A candidate that was not one yet bumps
    /// [`Self::changes`], so a sweep deferred for an unsettled view runs again to check it.
    fn add_candidates(&mut self, dead: impl IntoIterator<Item = ContentKey>) {
        let Some(candidates) = self.candidates.as_mut() else {
            return;
        };
        let before = candidates.len();
        candidates.extend(dead);
        if candidates.len() != before {
            self.changes += 1;
        }
    }

    /// The candidates for a sweep to check, leaving an empty account behind; `None` when the account
    /// was incomplete and the sweep must read every content row.
    fn take_candidates(&mut self) -> Option<AHashSet<ContentKey>> {
        self.candidates.replace(AHashSet::new())
    }

    fn holds(&self, key: &ContentKey) -> bool {
        self.by_view.values().any(|pending| pending.keys.contains_key(key))
    }

    fn holds_bloom(&self, hash_hex: &str) -> bool {
        self.by_view
            .values()
            .any(|pending| pending.blooms.contains_key(hash_hex))
    }

    fn is_empty(&self) -> bool {
        self.by_view.is_empty()
    }

    fn end_sweep(&mut self) {
        self.sweeping = false;
        for (view_id, upto) in std::mem::take(&mut self.settled_while_sweeping) {
            let Some(pending) = self.by_view.get_mut(&view_id) else {
                continue;
            };
            let before = pending.keys.len() + pending.blooms.len();
            pending.keys.retain(|_, seq| *seq > upto);
            pending.blooms.retain(|_, seq| *seq > upto);
            let shrank = pending.keys.len() + pending.blooms.len() != before;
            let settled = pending.last_write <= upto;
            if settled {
                self.by_view.remove(&view_id);
            }
            if settled || shrank {
                self.changes += 1;
            }
        }
    }
}

impl GroupDb {
    fn pending(&self) -> std::sync::MutexGuard<'_, PendingContents> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `key` was staged by view `view_id`'s writer.
    pub(crate) fn register_pending(&self, view_id: u32, key: ContentKey) {
        self.pending().register(view_id, key);
    }

    /// View `view_id`'s writer staged the grep bloom row of `hash_hex`.
    pub(crate) fn register_pending_bloom(&self, view_id: u32, hash_hex: &str) {
        self.pending().register_bloom(view_id, hash_hex);
    }

    /// Whether a writer of the group staged the grep bloom row of `hash_hex` that no file map it
    /// wrote names yet.
    pub(crate) fn bloom_is_pending(&self, hash_hex: &str) -> bool {
        self.pending().holds_bloom(hash_hex)
    }

    /// View `view_id`'s writer staged a path write that stages no content (a removal).
    pub(crate) fn register_path_write(&self, view_id: u32) {
        self.pending().write(view_id);
    }

    /// View `view_id` wrote its file map, `live`, replacing `previous`.
    pub(crate) fn settle_published(&self, view_id: u32, previous: Option<&LiveKeys>, live: &LiveKeys) {
        self.pending().note_published(view_id, previous, live);
    }

    /// Forget which contents may be dead: the next sweep reads every content row.
    pub(crate) fn invalidate_candidates(&self) {
        self.pending().candidates = None;
    }

    /// Open the sweep window, or `None` while another sweep holds it. Pending keys of views no
    /// handle has open are dropped first: their writers are gone, and so is any file map they did
    /// not write.
    pub(super) fn begin_sweep(self: &Arc<Self>) -> Option<SweepWindow> {
        let open = self.live_key_views();
        let mut pending = self.pending();
        if pending.sweeping {
            return None;
        }
        pending.drop_views(|view_id| open.contains(&view_id));
        pending.sweeping = true;
        Some(SweepWindow {
            group: Arc::clone(self),
        })
    }
}

/// Ends the sweep window on drop.
pub struct SweepWindow {
    group: Arc<GroupDb>,
}

impl Drop for SweepWindow {
    fn drop(&mut self) {
        self.group.pending().end_sweep();
    }
}

/// What one group sweep removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GroupSweepReport {
    /// Views whose record and rows were deleted, including retirements a crash cut short.
    pub views_retired: usize,
    /// Contents whose symbol and call rows were deleted.
    pub contents_removed: usize,
    /// The whole shared BM25 posting list was swept: a retired view's forward row did not decode,
    /// so the postings it named were not retired by key.
    pub postings_swept: bool,
}

/// An open group sweep; see the module docs. The caller reads the file maps after opening it.
pub struct GroupSweep<'a> {
    db: &'a IndexDb,
    group: Arc<GroupDb>,
    _window: SweepWindow,
    /// The debt as the sweep found it.
    owed: Option<u64>,
    /// The debt is one an earlier sweep kept only for an unsettled view, and nothing changed since.
    deferred: bool,
    report: GroupSweepReport,
    /// A retired view held a BM25 forward row that did not decode, so the posting list owes a sweep.
    postings_owed: bool,
    /// The sweep took the group's candidate account ([`Self::take_candidates`]).
    took_candidates: bool,
    /// The content sweep ran to its end, so the account it took is settled.
    contents_swept: bool,
}

impl Drop for GroupSweep<'_> {
    /// A sweep that took the candidates and did not finish them leaves the account incomplete.
    fn drop(&mut self) {
        if self.took_candidates && !self.contents_swept {
            self.group.invalidate_candidates();
        }
    }
}

/// A token no earlier one in this process equals and no other process plausibly picks, so a row
/// holding it was set by this call.
pub(crate) fn fresh_token() -> u64 {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as u64);
    let mixed = nanos ^ u64::from(std::process::id()).rotate_left(40);
    mixed
        .wrapping_add(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        .max(1)
}

fn read_u64(bytes: &[u8]) -> Option<u64> {
    <[u8; 8]>::try_from(bytes).ok().map(u64::from_be_bytes)
}

fn retired_view_key(view_id: u32) -> Vec<u8> {
    let mut key = META_RETIRED_VIEW.to_vec();
    key.extend_from_slice(&view_id.to_be_bytes());
    key
}

impl IndexDb {
    fn content_sweep_owed(&self) -> Result<Option<u64>, IndexError> {
        Ok(self
            .meta
            .raw()
            .get(META_CONTENT_SWEEP_OWED)?
            .as_deref()
            .and_then(read_u64))
    }

    /// Open a sweep of this view's group, or `None` for a database of its own or while another sweep
    /// of the group runs. Finishes the retirements a crash left half done.
    pub(crate) fn begin_group_sweep(&self) -> Result<Option<GroupSweep<'_>>, IndexError> {
        let Some(own) = &self.group else {
            return Ok(None);
        };
        let Some(window) = own.group.begin_sweep() else {
            return Ok(None);
        };
        let owed = self.content_sweep_owed()?;
        let deferred = {
            let pending = own.group.pending();
            owed.is_some_and(|owed| pending.deferred == Some((owed, pending.changes)))
        };
        let mut sweep = GroupSweep {
            db: self,
            group: Arc::clone(&own.group),
            _window: window,
            owed,
            deferred,
            report: GroupSweepReport::default(),
            postings_owed: false,
            took_candidates: false,
            contents_swept: false,
        };
        let mut leftovers = Vec::new();
        for guard in sweep.group.meta().prefix(META_RETIRED_VIEW) {
            let key = guard.key()?;
            if let Some(id) = key
                .get(META_RETIRED_VIEW.len()..)
                .and_then(|id| <[u8; 4]>::try_from(id).ok())
            {
                leftovers.push(u32::from_be_bytes(id));
            }
        }
        for view_id in leftovers {
            sweep.delete_view_rows(view_id)?;
            sweep.report.views_retired += 1;
        }
        Ok(Some(sweep))
    }
}

impl GroupSweep<'_> {
    /// Every view of the group but the sweeping one: `(workspace key, view, view id)`.
    pub(crate) fn other_views(&self) -> Result<Vec<(String, String, u32)>, IndexError> {
        let own = self.db.group.as_ref().map(|own| own.view_id);
        Ok(self
            .group
            .views()?
            .into_iter()
            .filter(|(_, _, id)| Some(*id) != own)
            .collect())
    }

    /// Whether the group owes a sweep of its content rows that could find something the last one
    /// did not, or this sweep retired a view.
    pub(crate) fn owes_contents(&self) -> bool {
        (self.owed.is_some() && !self.deferred) || self.report.views_retired > 0
    }

    /// Retire the view `view_id` of `(workspace_key, view)` unless a handle of this process has it
    /// open, an open has claimed it ([`GroupDb::claim_view`]), or its record changed. `true` when it
    /// was retired.
    pub(crate) fn retire_view(&mut self, workspace_key: &str, view: &str, view_id: u32) -> Result<bool, IndexError> {
        {
            let _serial = self.group.allocation.lock().expect("view allocation");
            if self.group.view_id(workspace_key, view)? != Some(view_id)
                || self.group.live_key_views().contains(&view_id)
            {
                return Ok(false);
            }
            // The retired view's contents may be dead: the debt is owed in the same synced commit, ~keep
            // so a crash, or a sweep whose liveness read fails, leaves it for the next one. ~keep
            let token = fresh_token();
            let meta = self.group.meta();
            let mut batch = self.group.database().batch().durability(Some(PersistMode::SyncAll));
            batch.remove(meta, view_record(workspace_key, view));
            batch.insert(meta, retired_view_key(view_id), Vec::<u8>::new());
            batch.insert(meta, META_CONTENT_SWEEP_OWED, token.to_be_bytes());
            batch.commit()?;
            // The view's file map is gone, so what it named is dead without any publication saying so. ~keep
            self.group.invalidate_candidates();
            // This sweep reads the file maps after the retirement, so it may pay the debt. ~keep
            self.owed = Some(token);
        }
        self.delete_view_rows(view_id)?;
        self.report.views_retired += 1;
        Ok(true)
    }

    /// Delete every row under `view_id`'s prefix, then its tombstone. Its BM25 rows go first, with
    /// the postings only it held ([`IndexDb::drop_view_bm25`]).
    fn delete_view_rows(&mut self, view_id: u32) -> Result<(), IndexError> {
        let scoped = |part: Part| Scoped::view(self.group.keyspace(part).clone(), view_id);
        self.postings_owed |= self.db.drop_view_bm25(&scoped(Part::CodeBm25ByPath), view_id)?;
        let db = self.group.database();
        for part in Part::ALL.into_iter().filter(|part| !SHARED_PARTS.contains(part)) {
            scoped(part).clear(db)?;
        }
        self.group.meta().remove(retired_view_key(view_id))?;
        self.group.forget_view(view_id);
        Ok(())
    }

    /// Delete the symbol and call rows of every content `is_live` rejects and no writer has pending.
    /// A content a writer holds pending stays a candidate for the next sweep.
    pub(crate) fn sweep_contents(&mut self, is_live: impl Fn(&ContentKey) -> bool) -> Result<(), IndexError> {
        let mut dead: Vec<ContentKey> = Vec::new();
        for rows in [&self.db.symbols_by_path, &self.db.calls_by_path] {
            for content in distinct_contents(rows) {
                let content = content?;
                if !is_live(&content) {
                    dead.push(content);
                }
            }
        }
        let held = self.remove_dead(dead)?;
        self.group.pending().add_candidates(held);
        Ok(())
    }

    /// The contents that may be dead since the last sweep, taken from the group; `None` when the
    /// account is incomplete and [`Self::sweep_contents`] must read every content row. The caller
    /// then runs [`Self::sweep_candidates`] or [`Self::sweep_contents`] accordingly.
    pub(crate) fn take_candidates(&mut self) -> Option<Vec<ContentKey>> {
        self.took_candidates = true;
        let taken = self.group.pending().take_candidates();
        taken.map(|candidates| candidates.into_iter().collect())
    }

    /// [`Self::sweep_contents`] for the `candidates` of [`Self::take_candidates`] alone: no walk of
    /// the content rows. A candidate a writer has pending stays a candidate for the next sweep.
    pub(crate) fn sweep_candidates(
        &mut self,
        candidates: &[ContentKey],
        is_live: impl Fn(&ContentKey) -> bool,
    ) -> Result<(), IndexError> {
        let dead: Vec<ContentKey> = candidates.iter().filter(|content| !is_live(content)).copied().collect();
        let held = self.remove_dead(dead)?;
        self.group.pending().add_candidates(held);
        Ok(())
    }

    /// Delete the rows of `dead`, in batches, and return the contents a writer holds pending, whose
    /// rows stay.
    fn remove_dead(&mut self, mut dead: Vec<ContentKey>) -> Result<Vec<ContentKey>, IndexError> {
        dead.sort_unstable();
        dead.dedup();
        let mut held = Vec::new();
        for batch in dead.chunks(SWEEP_BATCH_CONTENTS) {
            let _exclusive = self.db.bm25_gate.write();
            let pending = self.group.pending();
            let mut writer = self.db.writer();
            let mut removed = 0;
            for content in batch {
                if pending.holds(content) {
                    held.push(*content);
                    continue;
                }
                writer.remove_content(content)?;
                removed += 1;
            }
            drop(pending);
            writer.commit()?;
            self.report.contents_removed += removed;
        }
        Ok(held)
    }

    /// Clear the debt this sweep paid, sweep the posting list when a retirement left it owed, and
    /// report.
    pub(crate) fn finish(mut self, contents_swept: bool) -> Result<GroupSweepReport, IndexError> {
        self.contents_swept = contents_swept;
        if contents_swept && let Some(owed) = self.owed {
            let _exclusive = self.db.bm25_gate.write();
            if self.db.content_sweep_owed()? == Some(owed) {
                let mut pending = self.group.pending();
                // A candidate noted since the sweep took the account is owed to the next one. ~keep
                if pending.is_empty() && pending.candidates.as_ref().is_none_or(|set| set.is_empty()) {
                    self.db.meta.raw().remove(META_CONTENT_SWEEP_OWED)?;
                    pending.deferred = None;
                } else {
                    pending.deferred = Some((owed, pending.changes));
                }
            }
        }
        if std::mem::take(&mut self.postings_owed) {
            #[cfg(feature = "code-search")]
            self.db.sweep_owed_bm25_postings()?;
            self.report.postings_swept = cfg!(feature = "code-search");
        }
        Ok(self.report)
    }
}

/// The distinct content keys of a content-led keyspace (`content key ‖ start`), one seek each. A
/// row too short to hold a content key is skipped with a warning, not taken for the end.
fn distinct_contents(rows: &Scoped) -> impl Iterator<Item = Result<ContentKey, IndexError>> + '_ {
    let mut lower: Option<Vec<u8>> = Some(Vec::new());
    std::iter::from_fn(move || {
        loop {
            let from = lower.take()?;
            let next = rows
                .range(std::ops::Bound::Included(from.as_slice()), std::ops::Bound::Unbounded)
                .next()?;
            let key = match next {
                Ok((key, _)) => key,
                Err(error) => return Some(Err(error)),
            };
            match key
                .get(..CONTENT_KEY_LEN)
                .and_then(|head| ContentKey::try_from(head).ok())
            {
                Some(content) => {
                    lower = super::name_dict::upper_bound(&content);
                    return Some(Ok(content));
                }
                None => {
                    tracing::warn!(
                        len = key.len(),
                        "group sweep: a content row too short for a content key; skipped"
                    );
                    let mut after = key.to_vec();
                    after.push(0);
                    lower = Some(after);
                }
            }
        }
    })
}

#[cfg(feature = "code-search")]
impl IndexDb {
    /// Sweep the posting list and clear the debt it paid, unless someone owed it again meanwhile.
    fn sweep_owed_bm25_postings(&self) -> Result<(), IndexError> {
        let owed = self.sweep_owed_token()?;
        self.sweep_bm25_postings()?;
        if let Some(owed) = owed {
            self.clear_sweep_owed_if(owed)?;
        }
        Ok(())
    }
}

/// Test access to the debt row.
#[cfg(test)]
impl IndexDb {
    pub(crate) fn content_sweep_owed_for_test(&self) -> bool {
        self.content_sweep_owed().expect("read the debt").is_some()
    }

    pub(crate) fn holds_content_rows_for_test(&self, content: &ContentKey) -> bool {
        self.symbols_by_path.prefix(content).next().is_some()
    }
}

/// Every `(key, value)` row of one keyspace, in key order.
#[cfg(any(feature = "test-support", test))]
pub type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// The rows of a group database, for tests that compare two groups: every row the group shares by
/// content, and the views that hold rows of their own.
#[cfg(any(feature = "test-support", test))]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GroupRows {
    /// Per shared keyspace, by name: every row, in key order.
    pub shared: std::collections::BTreeMap<&'static str, Rows>,
    /// Ids of the views with at least one row under their prefix.
    pub views_with_rows: std::collections::BTreeSet<u32>,
}

#[cfg(any(feature = "test-support", test))]
impl IndexDb {
    /// Every row of this handle's group database, as [`GroupRows`]; empty for a database of its own.
    #[doc(hidden)]
    pub fn group_rows(&self) -> Result<GroupRows, IndexError> {
        let mut rows = GroupRows::default();
        let Some(own) = &self.group else {
            return Ok(rows);
        };
        for part in Part::ALL {
            let keyspace = own.group.keyspace(part);
            if SHARED_PARTS.contains(&part) {
                let mut all = Vec::new();
                for guard in keyspace.iter() {
                    let (key, value) = guard.into_inner()?;
                    all.push((key.to_vec(), value.to_vec()));
                }
                rows.shared.insert(part.name(), all);
                continue;
            }
            for guard in keyspace.iter() {
                let key = guard.key()?;
                // The group's schema stamp predates the `0xFF` group rows. ~keep
                if part == Part::Meta && &*key == super::META_SCHEMA_VER {
                    continue;
                }
                if let Some(prefix) = key.get(..4).and_then(|prefix| <[u8; 4]>::try_from(prefix).ok())
                    && prefix[0] != 0xFF
                {
                    rows.views_with_rows.insert(u32::from_be_bytes(prefix));
                }
            }
        }
        Ok(rows)
    }
}

impl IndexDb {
    /// Owe the group's content sweep outside a writer batch, under the gate a sweep clears the debt
    /// under, so the clear cannot drop it.
    pub(crate) fn owe_content_sweep(&self) -> Result<(), IndexError> {
        if let Some(own) = &self.group {
            own.group.invalidate_candidates();
        }
        let _shared = self.bm25_gate.read();
        self.meta
            .raw()
            .insert(META_CONTENT_SWEEP_OWED, fresh_token().to_be_bytes())?;
        Ok(())
    }
}
