//! Persisting the degraded-resolution summary in the workspace `status.json` sidecar.
//!
//! The summary is computed once per scan (`crate::intel::degraded::sweep`) and read by every
//! surface over the resolution facts — `code_refs`, `code_impact`, `index_status` and the scan
//! summary — from this one small file rather than a pass over every resolution blob. The free
//! functions live beside [`store_layout`](crate::store_layout), which keeps the paths, because that
//! module is at its size cap.

use std::path::Path;

use crate::intel::degraded::DegradedResolution;
use crate::store::Store;
use crate::store_blob::write_bytes_atomic;
use crate::store_layout::{
    STATUS_SIDECAR_SCHEMA_VER, ScanHealth, StatusSidecar, read_status_sidecar, status_sidecar_path,
};

/// [`crate::store_layout::write_status_sidecar`](crate::store_layout::write_status_sidecar) recording `resolution` too —
/// the degraded-resolution summary a finished scan computed. A caller with no summary (`None`)
/// writes none, so a healthy scan leaves the field absent.
pub fn write_status_sidecar_with_resolution(
    basemind_dir: &Path,
    file_count: usize,
    blob_count: usize,
    health: &ScanHealth,
    resolution: Option<&DegradedResolution>,
) {
    let scanned_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let sidecar = StatusSidecar {
        schema_ver: STATUS_SIDECAR_SCHEMA_VER,
        file_count,
        blob_count,
        scanned_unix,
        resolve_complete: health.resolve_complete,
        partial: health.partial.is_some(),
        partial_reason: health.partial.as_ref().map(|p| p.reason.clone()),
        progress_done: health.partial.as_ref().map(|p| p.done),
        progress_total: health.partial.as_ref().map(|p| p.total),
        resolution_degraded: resolution.cloned(),
    };
    let Ok(bytes) = serde_json::to_vec(&sidecar) else {
        return;
    };
    let _ = write_bytes_atomic(status_sidecar_path(basemind_dir), &bytes);
}

/// Replace only the degraded-resolution summary of the sidecar, keeping its counts, timestamp and
/// health. With no sidecar there is nothing to update: the next full scan writes one.
pub fn update_status_resolution(basemind_dir: &Path, resolution: Option<&DegradedResolution>) {
    let Some(sidecar) = read_status_sidecar(basemind_dir) else {
        return;
    };
    write_status_sidecar_with_resolution(
        basemind_dir,
        sidecar.file_count,
        sidecar.blob_count,
        &sidecar.health(),
        resolution,
    );
}

impl Store {
    /// [`Store::write_status_sidecar_with`] recording the degraded-resolution summary `resolution`
    /// too. A finished scan passes what it computed; `None` leaves the field absent.
    pub fn write_status_sidecar_with_resolution(&self, health: &ScanHealth, resolution: Option<&DegradedResolution>) {
        if self.view != crate::store::VIEW_WORKING {
            return;
        }
        let file_count = self.index.files.len();
        // This workspace's distinct contents, not a directory listing of the machine-wide blob
        // namespace, which every watcher batch paid for and which counted every workspace's blobs. ~keep
        let blob_count = self.distinct_blob_count();
        write_status_sidecar_with_resolution(&self.basemind_dir, file_count, blob_count, health, resolution);
    }

    /// Replace only the sidecar's degraded-resolution summary, keeping its counts and health. A
    /// scoped (watcher or named-path) scan calls this after its resolve pass.
    pub fn write_status_resolution(&self, resolution: Option<&DegradedResolution>) {
        if self.view == crate::store::VIEW_WORKING {
            update_status_resolution(&self.basemind_dir, resolution);
        }
    }
}

impl Store {
    /// Refresh the cheap `status.json` sidecar for a shell statusline (see [`StatusSidecar`]).
    ///
    /// A no-op for non-working views: the statusline only ever reflects the working view, and writing
    /// from a `staged`/`rev-*` scan would clobber it with the wrong counts. Best-effort — a failed
    /// write is swallowed by [`crate::store_layout::write_status_sidecar`], so it never affects a scan's success.
    ///
    /// Keeps the completeness fields the last full scan recorded: an incremental update refreshes
    /// counts but must not mark a partial or unresolved index healthy.
    pub fn write_status_sidecar(&self) {
        let health = read_status_sidecar(&self.basemind_dir).map_or_else(ScanHealth::complete, |s| s.health());
        self.write_status_sidecar_with(&health);
    }

    /// [`Self::write_status_sidecar`] recording `health` — what a full scan states about itself.
    pub fn write_status_sidecar_with(&self, health: &ScanHealth) {
        let resolution = read_status_sidecar(&self.basemind_dir).and_then(|sidecar| sidecar.resolution_degraded);
        self.write_status_sidecar_with_resolution(health, resolution.as_ref());
    }
}
