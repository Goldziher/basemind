//! Why a stack-graph build failed, finer than [`DegradedReason`]: `NodeCap` alone cannot tell a
//! file that is simply too large from one that spent its step, phase or path budget, and `Error`
//! hides the files that do not parse. The robustness sweep (`tests/tsg_sweep.rs`) counts failures
//! per cause with [`CauseCounts`]; the resolve pass records the cause on the degraded file
//! (`FileResolvedRefs::degraded_cause`), and the degraded-resolution summary counts it.

use std::collections::BTreeMap;

/// The specific cause of a [`super::StackgraphFailure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FailureCause {
    /// Over the size limit or minified/generated: skipped before any build, expected.
    TooLarge,
    /// The graph-builder step budget was spent.
    StepCap,
    /// The stitcher phase budget was spent.
    StitchCap,
    /// The partial-path budget was spent.
    PathCap,
    /// The per-file wall-clock budget ran out.
    Deadline,
    /// The source does not parse cleanly.
    SyntaxError,
    /// The source is not valid UTF-8.
    NonUtf8,
    /// The language has no stack-graph ruleset.
    Unsupported,
    /// Any other engine failure: a rule defect until shown otherwise.
    Other,
}

impl FailureCause {
    /// The snake_case name used in the sweep output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::StepCap => "step_cap",
            Self::StitchCap => "stitch_cap",
            Self::PathCap => "path_cap",
            Self::Deadline => "deadline",
            Self::SyntaxError => "syntax_error",
            Self::NonUtf8 => "non_utf8",
            Self::Unsupported => "unsupported",
            Self::Other => "other",
        }
    }
}

/// Failures counted per [`FailureCause`], with a one-line [`CauseCounts::summary`] in the style of
/// the budget counters the engine logs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CauseCounts {
    counts: BTreeMap<FailureCause, usize>,
}

impl CauseCounts {
    /// Count one failure of `cause`.
    pub fn record(&mut self, cause: FailureCause) {
        *self.counts.entry(cause).or_default() += 1;
    }

    /// Failures recorded for `cause`.
    pub fn count(&self, cause: FailureCause) -> usize {
        self.counts.get(&cause).copied().unwrap_or(0)
    }

    /// Failures recorded in all.
    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }

    /// `cause=count` for every cause seen, in a stable order, or `none` when nothing failed.
    pub fn summary(&self) -> String {
        if self.counts.is_empty() {
            return "none".to_owned();
        }
        let parts: Vec<String> = self
            .counts
            .iter()
            .map(|(cause, n)| format!("{}={n}", cause.as_str()))
            .collect();
        parts.join(" ")
    }
}

#[cfg(test)]
#[path = "stackgraph_cause_tests.rs"]
mod tests;
