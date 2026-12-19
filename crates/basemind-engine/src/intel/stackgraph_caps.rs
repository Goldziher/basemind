//! The per-file step and stitch-phase caps of the stack-graph build, per language.
//!
//! The default caps are sized for rulesets that resolve a file in few steps. C# and Java test and
//! parser sources of 40-130 KB need more. Synthetic C# files of thousands of members and references
//! stay within the default caps, so the C# ruleset has no quadratic fan-out: the files that trip a cap
//! on the Newtonsoft.Json corpus do so at a size proportional to their length (a 72 KB file sits on the
//! phase cap). The Java ruleset is the vendored upstream one: a bare reference extends one candidate
//! per class member through the member's shared `.` pop before the name check rejects it, so its cost
//! grows with references times members and a larger budget only moves the threshold. Both get the
//! larger budget; [`super::MAX_PARTIAL_PATHS`] still caps the arenas. Python test modules of 50 KB
//! (pallets/flask `tests/test_basic.py`, 53 KB) spend the default step budget in 59 ms while loading the
//! graph nodes; the file degrades at a size proportional to its length, not on a fan-out construct, so
//! Python gets the larger budget too.

use crate::lang::LangId;

use super::{Deadline, MAX_STEPS, MAX_STITCH_PHASES};

/// Multiplier on the default caps for languages whose real files need more.
const LARGE_FILE_FACTOR: usize = 5;
/// The divisor of [`LARGE_FILE_FACTOR`]: the factor is `LARGE_FILE_FACTOR / LARGE_FILE_DIVISOR`, 2.5.
const LARGE_FILE_DIVISOR: usize = 2;

/// Graph-builder steps and stitching phases one file may spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Caps {
    pub steps: usize,
    pub phases: usize,
}

impl Caps {
    /// The caps of every language without an override.
    pub(super) const DEFAULT: Self = Self {
        steps: MAX_STEPS,
        phases: MAX_STITCH_PHASES,
    };

    const fn scaled(self) -> Self {
        Self {
            steps: self.steps * LARGE_FILE_FACTOR / LARGE_FILE_DIVISOR,
            phases: self.phases * LARGE_FILE_FACTOR / LARGE_FILE_DIVISOR,
        }
    }
}

/// The caps for `lang`: 2.5 times the default for C#, Java and Python, the default for the rest.
pub(super) fn caps_for(lang: LangId) -> Caps {
    match lang {
        "csharp" | "java" | "python" => Caps::DEFAULT.scaled(),
        _ => Caps::DEFAULT,
    }
}

impl Deadline {
    /// A [`Deadline`] with the wall-clock `limit` and the caps of `lang`.
    pub(super) fn start_for(limit: std::time::Duration, lang: LangId) -> Self {
        Self {
            caps: caps_for(lang),
            ..Self::start(limit)
        }
    }
}

#[cfg(all(test, feature = "code-intel-stack"))]
#[path = "stackgraph_caps_tests.rs"]
mod tests;
