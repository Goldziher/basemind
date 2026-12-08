//! Memory notes found by meaning through a host's [`VectorBackend`](crate::vector_backend::VectorBackend):
//! the save and delete paths' rows, the bounded backfill that brings those rows up to the notes, and
//! the search over them.
//!
//! The local lane ([`super::vectors`]) writes its rows into a LanceDB table it owns and can sweep;
//! a host backend owns its rows, so this lane only ever writes and asks, never prunes
//! (`host_collected`).

use std::time::Instant;

use ahash::AHashMap;

use super::lance_visibility;
use super::ops::WireMemoryEntry;
#[cfg(test)]
use super::vectors::test_hooks;
use super::vectors::{
    BACKFILL_BATCH, BACKFILL_NOTES_PER_CALL, BACKFILL_PAGE, BACKFILL_TIME_BUDGET, CATCHING_UP, Claim, FETCH_SLACK,
    MEMORY_SEARCH_MEANWHILE, Progress, PurgeOutcome, RunningMark, UNRELATED_DISTANCE, claim_backfill, current_keys,
    decidable, level_ttl, rows_owed, truth_join, unrelated_notice, whole_notes,
};
use crate::engine::timing::elapsed_us;
use crate::engine::types::memory::{
    MemoryPutParams, MemorySearchHit, MemorySearchParams, MemorySearchResponse, Visibility,
};
use crate::engine::{EngineError, Workspace};
use crate::lance::MemoryHit;
use crate::vector_backend::{
    Collection, Filter, RowBatch, RowKey, VectorBackend, VectorNamespace, VectorRow, memory_note_key, memory_row_key,
};

/// Embed a saved note and upsert its vector row through the host's backend.
pub(super) fn backend_upsert_note(
    ws: &Workspace,
    params: &MemoryPutParams,
    owner: &str,
    tags: Vec<String>,
    updated_at: i64,
    embedding: Vec<f32>,
) -> Result<(), String> {
    let backend = ws.vector_backend().map_err(|error| error.to_string())?;
    let ns = ws.vector_namespace().map_err(|error| error.to_string())?;
    write_note(
        backend.as_ref(),
        &ns,
        NoteRow {
            scope: &ws.scope,
            visibility: lance_visibility(params.visibility),
            owner,
            key: &params.key,
            updated_at,
            tags,
            embedding,
        },
    )
}

/// Remove a note's row through the host's backend, named by its whole identity: a memory row is
/// located by (scope, visibility, owner), which the note key alone does not carry.
pub(super) fn backend_delete_note(
    ws: &Workspace,
    visibility: Visibility,
    owner: &str,
    key: &str,
) -> Result<(), String> {
    let backend = ws.vector_backend().map_err(|error| error.to_string())?;
    let ns = ws.vector_namespace().map_err(|error| error.to_string())?;
    let visibility = lance_visibility(visibility);
    let filter = Filter {
        scope: Some(ws.scope.clone()),
        visibility: Some(visibility.to_string()),
        owner: Some(owner.to_string()),
        ..Filter::default()
    };
    backend
        .delete(
            &ns,
            Collection::Memory,
            &[memory_row_key(&ws.scope, visibility, owner, key)],
            &filter,
        )
        .map_err(|error| error.to_string())
}

/// One note's vector row, as the host store takes it.
struct NoteRow<'a> {
    scope: &'a str,
    visibility: &'a str,
    owner: &'a str,
    key: &'a str,
    updated_at: i64,
    tags: Vec<String>,
    embedding: Vec<f32>,
}

/// Upsert one note's row: its key is the whole identity ([`memory_row_key`]) so a group note and an
/// individual note of the same key are two rows.
fn write_note(backend: &dyn VectorBackend, ns: &VectorNamespace, note: NoteRow<'_>) -> Result<(), String> {
    let row = VectorRow {
        key: memory_row_key(note.scope, note.visibility, note.owner, note.key),
        parent: Some(note.scope.to_string()),
        updated_at: Some(note.updated_at),
        vector: note.embedding,
        visibility: Some(note.visibility.to_string()),
        owner: Some(note.owner.to_string()),
        tags: note.tags,
        ..VectorRow::default()
    };
    backend
        .upsert(ns, Collection::Memory, RowBatch(vec![row]))
        .map_err(|error| format!("the vector backend did not store the note: {error}"))
}

/// Bring one namespace's host rows nearer its notes, mirroring [`super::vectors::backfill_step`].
/// Returns whether the rows are still behind. A host backend owns its dead rows, so this never
/// prunes: an orphan stays until the host collects it (`host_collected`).
pub(crate) fn backend_backfill_step(ws: &Workspace, visibility: Visibility, vis_byte: u8, owner: &str) -> bool {
    let namespace = (vis_byte, owner.to_string());
    // The group-wide stamp: a host row store has no per-preset table to stamp. ~keep
    let owed = rows_owed(&ws.identity.group, "");
    let lapsed = match claim_backfill(ws, &namespace, owed) {
        Claim::Level => return false,
        Claim::Running => return true,
        Claim::Started(lapsed) => lapsed,
    };
    let mut mark = RunningMark {
        ws,
        namespace,
        level: None,
        owed,
    };
    match backend_backfill(ws, visibility, vis_byte, owner) {
        Ok(progress) => {
            if progress.embedded > 0 {
                tracing::info!(
                    embedded = progress.embedded,
                    level = progress.level,
                    "memory vector rows reconciled with the notes through the host backend"
                );
            }
            let found_work = progress.embedded > 0;
            mark.level = progress.level.then(|| level_ttl(lapsed, found_work));
        }
        Err(error) => tracing::warn!(%error, "memory vector backfill failed; the next search retries"),
    }
    mark.level.is_none()
}

/// One bounded pass over a host backend's memory rows: list the notes, ask the backend for the write
/// each row was embedded from, and embed the notes whose row is absent or behind. No orphan pruning:
/// a row whose note is gone belongs to the host.
fn backend_backfill(
    ws: &Workspace,
    visibility: Visibility,
    vis_byte: u8,
    owner: &str,
) -> Result<Progress, EngineError> {
    let backend = ws.vector_backend()?;
    let ns = ws.vector_namespace()?;
    let visibility = lance_visibility(visibility);
    let mut behind: Vec<WireMemoryEntry> = Vec::new();
    let mut cursor = None;
    loop {
        let page = ws.memory_list_page(vis_byte, owner, "", &[], BACKFILL_PAGE, cursor)?;
        cursor = page.next_cursor;
        let notes: Vec<WireMemoryEntry> = page.entries.into_iter().filter(|note| !note.value.is_empty()).collect();
        let keys: Vec<RowKey> = notes
            .iter()
            .map(|note| memory_row_key(&ws.scope, visibility, owner, &note.key))
            .collect();
        let stamps = backend.stamps(&ns, Collection::Memory, &keys)?;
        for (note, key) in notes.into_iter().zip(keys) {
            if stamps.get(&key) != Some(&note.updated_at) {
                behind.push(note);
            }
        }
        if cursor.is_none() {
            break;
        }
    }

    let mut level = behind.len() <= BACKFILL_NOTES_PER_CALL;
    behind.truncate(BACKFILL_NOTES_PER_CALL);
    let started = Instant::now();
    let mut embedded = 0;
    for (index, batch) in behind.chunks(BACKFILL_BATCH).enumerate() {
        if index > 0 && started.elapsed() >= BACKFILL_TIME_BUDGET {
            level = false;
            break;
        }
        let notes = whole_notes(ws, vis_byte, owner, batch)?;
        let wanted = notes.len();
        #[cfg(test)]
        test_hooks::while_embedding(ws);
        let rows = embed_notes(ws, notes);
        // A note that could not be embedded has no row yet: the namespace is not level.
        level &= rows.len() == wanted;
        embedded += rows.len();
        let written: Vec<(String, i64)> = rows
            .iter()
            .map(|(note, _)| (note.key.clone(), note.updated_at))
            .collect();
        for (note, embedding) in rows {
            write_note(
                backend.as_ref(),
                &ns,
                NoteRow {
                    scope: &ws.scope,
                    visibility,
                    owner,
                    key: &note.key,
                    updated_at: note.updated_at,
                    tags: note.tags,
                    embedding,
                },
            )
            .map_err(EngineError::internal)?;
        }
        level &= still_current(ws, vis_byte, owner, written)?;
    }
    Ok(Progress {
        embedded,
        pruned: 0,
        level,
    })
}

/// Whether every note of `written` (key and the `updated_at` its row was embedded from) is still
/// that write. A note saved again or deleted since has a row here that is behind it.
fn still_current(ws: &Workspace, vis_byte: u8, owner: &str, written: Vec<(String, i64)>) -> Result<bool, EngineError> {
    let keys: Vec<String> = written.iter().map(|(key, _)| key.clone()).collect();
    let now = ws.memory_stamps_wire(vis_byte, owner, &keys)?;
    Ok(written
        .iter()
        .zip(&now)
        .all(|((_, embedded_from), stamp)| *stamp == Some(*embedded_from)))
}

/// Embed `notes` with the host's embedder, one batch at a time so a host's metered model is asked
/// once per batch; a batch it rejects falls back to one note at a time so one bad note costs only
/// itself. Unlike the local lane's batch, this never loads the engine's own preset.
fn embed_notes(ws: &Workspace, notes: Vec<WireMemoryEntry>) -> Vec<(WireMemoryEntry, Vec<f32>)> {
    let refs: Vec<&str> = notes.iter().map(|note| note.value.as_str()).collect();
    match ws.embed_passages(&refs) {
        Ok(embeddings) if embeddings.len() == notes.len() => notes.into_iter().zip(embeddings).collect(),
        _ => {
            let mut embedded = Vec::with_capacity(notes.len());
            for note in notes {
                match ws.embed_passage(&note.value) {
                    Ok(embedding) => embedded.push((note, embedding)),
                    Err(error) => tracing::warn!(key = %note.key, %error, "memory note could not be embedded"),
                }
            }
            embedded
        }
    }
}

/// Remove a deleted note's row through the host backend, as the purge outcome the response
/// reports.
pub(crate) fn backend_purge_note(ws: &Workspace, visibility: Visibility, owner: &str, key: &str) -> PurgeOutcome {
    match backend_delete_note(ws, visibility, owner, key) {
        Ok(()) => PurgeOutcome { purged: 1, failed: 0 },
        Err(error) => {
            tracing::warn!(%key, %error, "the note's row was not removed");
            PurgeOutcome { purged: 0, failed: 1 }
        }
    }
}

/// Clear every row of the group's memory namespace through the host backend: a host owns its rows,
/// so there is no directory to purge, and the group's scope covers every tier and owner.
pub(crate) fn backend_purge_group(ws: &Workspace) -> PurgeOutcome {
    let cleared = (|| -> Result<(), String> {
        let backend = ws.vector_backend().map_err(|error| error.to_string())?;
        let ns = ws.vector_namespace().map_err(|error| error.to_string())?;
        // The whole namespace, as the local purge clears its whole table: notes filed under an
        // older scope are still this group's.
        backend
            .clear(&ns, Collection::Memory, &Filter::default())
            .map_err(|error| error.to_string())
    })();
    match cleared {
        Ok(()) => PurgeOutcome { purged: 1, failed: 0 },
        Err(error) => {
            tracing::warn!(%error, "the host backend did not clear the group's memory rows");
            PurgeOutcome { purged: 0, failed: 1 }
        }
    }
}

/// `memory_search` by meaning through the workspace's host backend: the nearest note keys, joined
/// against the notes exactly as the local lane is. A backend row's key is the note's whole identity
/// ([`memory_row_key`]), so it is decoded to the note key before the join; its `updated_at` still
/// comes from the row.
pub(super) fn backend_search(
    ws: &Workspace,
    params: MemorySearchParams,
    embedding: Vec<f32>,
    started: Instant,
    catching_up: bool,
) -> Result<MemorySearchResponse, EngineError> {
    let limit = params.limit.unwrap_or(10).min(100) as usize;
    let (vis_byte, owner) = ws.memory_namespace(params.visibility);
    let backend = ws.vector_backend()?;
    let ns = ws.vector_namespace()?;
    let filter = Filter {
        scope: Some(ws.scope.clone()),
        visibility: Some(lance_visibility(params.visibility).to_string()),
        owner: Some(owner.to_string()),
        tags: params.tags.clone(),
        ..Filter::default()
    };
    let fetch = limit.saturating_mul(2).saturating_add(FETCH_SLACK);
    let hits = backend
        .nearest(&ns, Collection::Memory, &embedding, &filter, fetch)
        .map_err(|error| {
            EngineError::unavailable(format!(
                "`memory_search`: the vector backend failed ({error}){}",
                MEMORY_SEARCH_MEANWHILE
                    .map(|meanwhile| format!(" {meanwhile}"))
                    .unwrap_or_default()
            ))
        })?;
    // The row key is the note's identity; the join and the note reads take the note key itself.
    let hits: Vec<(String, Option<i64>, f32)> = hits
        .into_iter()
        .map(|hit| (memory_note_key(&hit.key).to_string(), hit.updated_at, hit.score))
        .collect();
    let keys: Vec<String> = hits.iter().map(|(key, _, _)| key.clone()).collect();
    let read = ws.memory_stamps_wire(vis_byte, owner, &keys)?;
    let stamps: AHashMap<String, Option<i64>> = keys.iter().cloned().zip(read).collect();
    let raw: Vec<MemoryHit> = hits
        .into_iter()
        .map(|(key, updated_at, score)| MemoryHit {
            updated_at: updated_at
                .or_else(|| stamps.get(&key).copied().flatten())
                .unwrap_or(i64::MIN),
            key,
            distance: 1.0 - score,
        })
        .collect();
    let current = current_keys(&raw, &stamps);
    let mut notes: AHashMap<String, Option<WireMemoryEntry>> = AHashMap::new();
    let unread: Vec<String> = current.iter().take(limit).cloned().collect();
    let read = ws.memory_get_many_wire(vis_byte, owner, unread.clone())?;
    notes.extend(unread.into_iter().zip(read));
    let joined = truth_join(decidable(&raw, &stamps, &notes), &notes, &params.tags, limit);
    let (hits, unrelated): (Vec<MemorySearchHit>, Vec<MemorySearchHit>) = joined
        .hits
        .into_iter()
        .partition(|hit| hit.distance <= UNRELATED_DISTANCE);
    let notices: Vec<String> = [
        catching_up.then(|| CATCHING_UP.to_string()),
        (!unrelated.is_empty()).then(|| unrelated_notice(unrelated.len())),
    ]
    .into_iter()
    .flatten()
    .collect();
    Ok(MemorySearchResponse {
        query: crate::engine::quote::excerpt(&params.query),
        hits,
        lexical: false,
        notice: (!notices.is_empty()).then(|| notices.join(". ")),
        elapsed_us: elapsed_us(started),
    })
}
