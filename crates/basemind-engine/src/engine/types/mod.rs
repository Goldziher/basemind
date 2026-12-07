//! The engine's request and response types. Their doc comments are what an agent reads: a params
//! struct's field docs are its tool's schema descriptions (ADR-0018), so they move byte for byte.

pub mod change;
pub mod change_impact;
pub mod cochange;
pub mod code;
pub mod contracts;
pub mod deadcode;
pub mod explain;
pub mod files;
pub mod git;
mod git_blame;
pub mod graph;
pub mod grep;
pub mod hotspots;
pub mod index;
pub mod memory;
pub mod migration;
pub mod overview;
pub mod path;
pub mod refs;
pub mod search;
pub mod symbol_diff;
pub mod task_context;
pub mod telemetry;
pub mod tests_reach;

use serde::{Deserialize, Serialize};

use crate::engine::Lifecycle;

/// Lifecycle label attached to a read-tool response when the server is not fully [`Ready`]. Lets an
/// agent distinguish "index still loading — retry" from a genuine empty result, so a query issued during
/// startup warmup or a from-scratch index build is never misread as "no matches".
///
/// [`Ready`]: crate::engine::Lifecycle::Ready
#[derive(Debug, Clone, Serialize, PartialEq, schemars::JsonSchema)]
pub struct LifecycleNotice {
    /// Machine-readable state tag: `"warming_up"`, `"building_index"`, `"rescanning"`, `"index_rebuilding"`, or `"watch_degraded"`.
    pub state: String,
    /// Human/agent-readable explanation of what the server is doing and what it means for this result.
    pub message: String,
    /// `true` when the caller should retry shortly for complete results (warming / building), `false`
    /// when the current result is usable but may be a moment stale (rescanning).
    pub retry: bool,
}

/// The notice's wire form, read back: its `state` is the only field the constructed notice does not
/// derive from itself, so a parsed notice is rebuilt from it and the message and retry flag follow.
#[derive(Deserialize)]
struct LifecycleNoticeWire {
    state: String,
}

impl<'de> Deserialize<'de> for LifecycleNotice {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let wire = LifecycleNoticeWire::deserialize(deserializer)?;
        let notice = match wire.state.as_str() {
            "warming_up" => LifecycleNotice::for_state(Lifecycle::WarmingUp),
            "building_index" => LifecycleNotice::for_state(Lifecycle::BuildingIndex),
            "rescanning" => LifecycleNotice::for_state(Lifecycle::Rescanning),
            "empty_index" => Some(LifecycleNotice::empty_index()),
            "watch_degraded" => Some(LifecycleNotice::watch_degraded()),
            "index_rebuilding" => Some(LifecycleNotice::index_rebuilding()),
            other => {
                return Err(D::Error::unknown_variant(
                    other,
                    &[
                        "warming_up",
                        "building_index",
                        "rescanning",
                        "empty_index",
                        "watch_degraded",
                        "index_rebuilding",
                    ],
                ));
            }
        };
        notice.ok_or_else(|| D::Error::custom("a state with no notice"))
    }
}

impl LifecycleNotice {
    /// Build the notice for `state`, or `None` when [`Ready`](Lifecycle::Ready) (the common path,
    /// so no notice field is serialized on a healthy response).
    pub fn for_state(state: Lifecycle) -> Option<Self> {
        match state {
            Lifecycle::Ready => None,
            Lifecycle::WarmingUp => Some(Self {
                state: ("warming_up").to_string(),
                message: ("Index is warming up (loading the code map into memory). Results may be \
                          incomplete — retry in a moment for the full set.")
                    .to_string(),
                retry: true,
            }),
            Lifecycle::BuildingIndex => Some(Self {
                state: ("building_index").to_string(),
                message: ("Index is building for the first time. Results are incomplete — call \
                          `index_status {}` until `indexing` is false, then retry.")
                    .to_string(),
                retry: true,
            }),
            Lifecycle::Rescanning => Some(Self {
                state: ("rescanning").to_string(),
                message: ("An incremental rescan is in progress after a file change. Results are usable \
                          but may be a moment stale.")
                    .to_string(),
                retry: false,
            }),
        }
    }

    /// `index_rebuilding` when `status` records a degraded scan, else `None`
    /// (healthy, or no sidecar yet: the never-scanned case belongs to the building-index lifecycle).
    pub fn for_scan_status(status: Option<&crate::store::StatusSidecar>) -> Option<Self> {
        status
            .is_some_and(crate::store::StatusSidecar::is_degraded)
            .then(Self::index_rebuilding)
    }

    /// The notice attached when nothing has been scanned: every list is empty for that reason, not
    /// because the query matched nothing.
    pub(crate) fn empty_index() -> Self {
        Self {
            state: ("empty_index").to_string(),
            message: ("The index is empty: nothing has been scanned for this workspace, so this result \
                      says nothing about the code. Run `index_rescan {}` (or `basemind scan` \
                      in a shell) and retry.")
                .to_string(),
            retry: true,
        }
    }

    /// The notice for a workspace whose working-tree watcher exited, or whose janitor walk found a
    /// file that no longer matches its indexed stamp: the index may lag the tree until a rescan.
    pub(crate) fn watch_degraded() -> Self {
        Self {
            state: ("watch_degraded").to_string(),
            message: ("The file watcher is not keeping the index current (it stopped, or files changed \
                      without an event), so this result may not reflect recent edits. Run \
                      `index_rescan {}` (or `basemind scan` in a shell) to refresh it.")
                .to_string(),
            retry: false,
        }
    }

    /// The notice for a workspace whose last scan is partial or whose resolve pass has not
    /// committed, notably an index wiped by a schema revision bump and rebuilding. Reference-shaped
    /// reads (`references` / `callers` / `implementations`) answer empty or short until it finishes.
    pub(crate) fn index_rebuilding() -> Self {
        Self {
            state: ("index_rebuilding").to_string(),
            message: ("index rebuilding — results incomplete. A full scan is rebuilding the symbol / \
                      reference index; an empty `references` / `callers` / `implementations` answer \
                      does not mean there are none. Call `index_status {}` until `degraded` clears, then \
                      retry.")
                .to_string(),
            retry: true,
        }
    }
}

/// `skip_serializing_if` for a count that is reported only when something was left out.
pub(crate) fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// `serde(default)` for a flag that is on unless the caller turns it off.
#[cfg(feature = "memory")]
pub(crate) fn default_true() -> bool {
    true
}

/// `truncated_reason` of a scan that stopped at its cap before the end of the matches.
pub(crate) const SCAN_CAP: &str = "scan_cap";

/// `truncated_reason` of a git answer that the git-history index could not serve, so a bounded
/// scan of the newest commits answered instead.
pub(crate) const UNINDEXED_SCAN: &str = "unindexed_scan";

/// `truncated_reason` of a history page that used up its span of commits before filling: older
/// commits were not inspected, and `next_cursor` continues with them.
pub(crate) const SPAN_LIMIT: &str = "span_limit";

#[cfg(test)]
mod tests {
    #[test]
    fn a_symbol_change_whose_summary_opens_a_bracket_is_marked_modified() {
        let row = |summary: &str, change: &'static str| {
            serde_json::to_value(super::git::SymbolHistoryEntry {
                sha: "0123456789ab".into(),
                summary: summary.into(),
                author: "a".into(),
                author_time_unix: 0,
                change: (change).to_string(),
            })
            .expect("a row")
        };
        assert_eq!(row("fix it", "modified"), "0123456789ab fix it");
        assert_eq!(row("add it", "introduced"), "0123456789ab [introduced] add it");
        assert_eq!(
            row("[removed] typo", "modified"),
            "0123456789ab [modified] [removed] typo"
        );
    }

    /// A forwarded call reaches the daemon of an older release, whose strict parameters reject a
    /// field it does not know, even a defaulted one: a request that sets none of the newer fields
    /// must not carry them.
    #[test]
    fn a_git_log_request_without_the_newer_fields_does_not_serialise_them() {
        let params: super::git::GitLogParams =
            serde_json::from_value(serde_json::json!({"path": "src/"})).expect("params");
        let json = serde_json::to_value(&params).expect("json");
        for field in ["since", "until", "files"] {
            assert!(json.get(field).is_none(), "{field} is serialised: {json}");
        }
        let params: super::git::GitLogParams =
            serde_json::from_value(serde_json::json!({"files": true, "since": "7d"})).expect("params");
        let json = serde_json::to_value(&params).expect("json");
        assert_eq!(json["files"], true);
        assert_eq!(json["since"], "7d");
    }
}
