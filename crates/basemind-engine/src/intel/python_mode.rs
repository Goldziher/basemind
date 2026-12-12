//! The `[code_intel] python_resolver` choice, held for the per-file resolve pass.
//!
//! [`resolve_file`](crate::intel::resolve::resolve_file) takes no configuration beyond the
//! `precise` switch, and the pass fans out over worker threads, so the scan stores the setting here
//! before the pass starts, as it does the stack-graph admission budget. The setting is part of the
//! resolution cache key through [`stamp`], so changing it recomputes every Python file.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::PythonResolver;
use crate::lang::LangId;

/// The ASCII bytes of `ruff`: the stamp a Python file's cached facts carry under the `ruff` mode.
const RUFF_STAMP: u32 = u32::from_be_bytes(*b"ruff");

static RUFF: AtomicBool = AtomicBool::new(false);

/// Record the `[code_intel] python_resolver` of the scan about to run.
pub(crate) fn set(mode: PythonResolver) {
    RUFF.store(mode == PythonResolver::Ruff, Ordering::Relaxed);
}

/// Whether Python files resolve through ruff's semantic model instead of the stack-graph rules.
pub(crate) fn ruff() -> bool {
    RUFF.load(Ordering::Relaxed)
}

/// The cache-key stamp the mode adds to `lang`: non-zero for Python under `ruff`, else `0`.
pub(crate) fn stamp(lang: LangId) -> u32 {
    stamp_under(lang, ruff())
}

fn stamp_under(lang: LangId, ruff: bool) -> u32 {
    if lang == "python" && ruff { RUFF_STAMP } else { 0 }
}

#[cfg(test)]
#[path = "python_mode_tests.rs"]
mod tests;
