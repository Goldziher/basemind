//! A name index over one file's exports that holds no copy of the names.
//!
//! A barrel with many exports is asked for names over and over during the stitch, so the catalogue
//! indexes it. The index stores positions into the file's own `exports`, ordered by name, instead of
//! a map that clones every name: four bytes per export, however long the names are, and nothing
//! that has to be freed or accounted separately from the facts it indexes.

use crate::intel::model::ExportEdge;

/// Positions into an export list, sorted by `(name, position)`.
#[derive(Debug)]
pub(super) struct ExportIndex {
    order: Box<[u32]>,
}

impl ExportIndex {
    /// Index `exports`, or `None` when the list is too long for a `u32` position (the caller scans).
    pub(super) fn build(exports: &[ExportEdge]) -> Option<Self> {
        let mut order: Vec<u32> = (0..exports.len())
            .map(u32::try_from)
            .collect::<Result<_, _>>()
            .ok()?;
        order.sort_unstable_by(|&a, &b| {
            let (a, b) = (a as usize, b as usize);
            exports[a].name.cmp(&exports[b].name).then(a.cmp(&b))
        });
        Some(Self {
            order: order.into_boxed_slice(),
        })
    }

    /// The `name_start` of the export called `name`; the last one when a name is exported twice.
    /// `exports` must be the list the index was built from.
    pub(super) fn last_start(&self, exports: &[ExportEdge], name: &str) -> Option<u32> {
        let end = self
            .order
            .partition_point(|&at| exports[at as usize].name.as_str() <= name);
        let last = &exports[self.order[end.checked_sub(1)?] as usize];
        (last.name == name).then_some(last.name_start)
    }

    /// Heap bytes the index holds.
    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        self.order.len() * std::mem::size_of::<u32>()
    }
}
