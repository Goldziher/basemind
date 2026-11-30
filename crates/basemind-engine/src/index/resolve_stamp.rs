//! The record of the resolver state a completed resolve pass left behind, and the mark of a pass
//! still owed.
//!
//! The import-probe stamp ([`IndexDb::set_import_probes_complete`]) says the probe rows cover every
//! importer. It cannot say what the pass ran under, nor that the indexed files have not moved since,
//! which is what a scan needs to know before it re-stitches only the importers of the files it
//! changed (`intel::resolve_state`). Two `meta` rows carry that:
//!
//! - the **state**: an opaque encoding of the resolver version, the precision setting and the
//!   fingerprint of the resolver-config files the last completed pass saw;
//! - the **dirty mark**: present from the moment a scan changes the indexed set (before the file map
//!   that makes the change durable is written) until a resolve pass has covered that change.
//!   A scan cancelled or killed in between leaves it, so the next one runs the wholesale pass.

use super::{IndexDb, IndexError};

const META_RESOLVE_STATE: &[u8] = b"resolve_state";
const META_RESOLVE_DIRTY: &[u8] = b"resolve_dirty";

impl IndexDb {
    /// The state the last completed resolve pass recorded; `None` when none did (or an index from
    /// before the record).
    pub(crate) fn resolve_state(&self) -> Result<Option<Vec<u8>>, IndexError> {
        Ok(self.meta.get(META_RESOLVE_STATE)?.map(|bytes| bytes.to_vec()))
    }

    /// Record the state a resolve pass that just completed ran under.
    pub(crate) fn record_resolve_state(&self, state: &[u8]) -> Result<(), IndexError> {
        self.meta.insert(META_RESOLVE_STATE, state)?;
        Ok(())
    }

    /// Whether a change to the indexed files may not be covered by the recorded state. An unreadable
    /// mark counts as set.
    #[doc(hidden)]
    pub fn resolve_dirty(&self) -> bool {
        self.meta.get(META_RESOLVE_DIRTY).map_or(true, |mark| mark.is_some())
    }

    /// Forget the recorded state, as an index from before the record has none.
    #[doc(hidden)]
    pub fn clear_resolve_state(&self) -> Result<(), IndexError> {
        self.meta.remove(META_RESOLVE_STATE)?;
        Ok(())
    }

    /// Set the dirty mark (`true`) or clear it (`false`).
    #[doc(hidden)]
    pub fn set_resolve_dirty(&self, dirty: bool) -> Result<(), IndexError> {
        if dirty {
            self.meta.insert(META_RESOLVE_DIRTY, [1u8])?;
        } else {
            self.meta.remove(META_RESOLVE_DIRTY)?;
        }
        Ok(())
    }
}
