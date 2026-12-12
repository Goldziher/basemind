//! The Python resolver mode a scan runs under (`[code_intel] python_resolver`).
//!
//! The mode is process-wide, like the stack-graph admission budget (ADR-0050): a scan calls
//! [`configure`] once before its resolve phase starts, and the resolve cache key, the resolve state
//! and the per-file dispatcher read it back. A build without the `code-intel-ty` feature cannot run
//! `hybrid` or `ty`, so [`configure`] stores `stackgraph` there and says so.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::config::PythonResolver;
use crate::lang::LangId;

/// The language whose resolver mode is configurable.
const PYTHON: LangId = "python";

static ACTIVE: AtomicU8 = AtomicU8::new(0);

/// What `requested` resolves as in this build: itself with the `code-intel-ty` feature, `stackgraph`
/// without it.
pub(crate) fn effective(requested: PythonResolver) -> PythonResolver {
    if cfg!(feature = "code-intel-ty") {
        requested
    } else {
        PythonResolver::Stackgraph
    }
}

/// Set the process-wide mode from the configured one and return what was stored.
pub fn configure(requested: PythonResolver) -> PythonResolver {
    let stored = effective(requested);
    if stored != requested {
        tracing::warn!(
            requested = ?requested,
            "python_resolver needs the `code-intel-ty` feature; resolving Python with stack graphs"
        );
    }
    ACTIVE.store(encode(stored), Ordering::Relaxed);
    stored
}

/// The mode the current scan resolves Python under.
pub(crate) fn active() -> PythonResolver {
    decode(ACTIVE.load(Ordering::Relaxed))
}

/// The mode a blob of `lang` is stamped with: `mode` for Python, the default for every other
/// language, whose facts the mode does not touch.
pub(crate) fn stamp_for(lang: LangId, mode: PythonResolver) -> PythonResolver {
    if lang == PYTHON {
        mode
    } else {
        PythonResolver::default()
    }
}

/// The active mode as the small integer the resolve state folds into its build byte.
pub(crate) fn state_code() -> u8 {
    encode(active())
}

fn encode(mode: PythonResolver) -> u8 {
    match mode {
        PythonResolver::Stackgraph => 0,
        PythonResolver::Hybrid => 1,
        PythonResolver::Ty => 2,
    }
}

fn decode(code: u8) -> PythonResolver {
    match code {
        1 => PythonResolver::Hybrid,
        2 => PythonResolver::Ty,
        _ => PythonResolver::Stackgraph,
    }
}

#[cfg(test)]
#[path = "python_resolver_tests.rs"]
mod tests;
