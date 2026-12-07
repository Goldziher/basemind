//! The git operations behind `git_log`, `git_blame`, `git_diff` and the CLI's `git churn` /
//! `git by-path`: synchronous reads of the workspace's repository, its git cache and its
//! git-history index.
//!
//! `log.rs` holds the three tool bodies and the commit-log family (`status`, `recent`, `touching`,
//! `search`); `churn.rs` the CLI-only `git churn` ranking; `file.rs` the operations scoped to one
//! path (`diff`, `diff_outline`, `blame`, `blame_symbol`); `symbol_history.rs` a symbol's history and
//! the file renames / definition moves it follows; `by_path.rs` the windowed pickaxe; `show.rs` one commit in
//! full and the commit-list budget; `fingerprint.rs` the symbol-body hashes symbol history compares;
//! `hotspots.rs` the CLI-only `git hotspots` ranking; `cochange.rs` the CLI-only `git cochange`
//! coupling; `symbol_diff.rs` the CLI-only `git symbol-diff` and `outline_at`; `search.rs` the
//! tolerant commit search; `mailmap.rs` the author aliases `ownership` folds on request.

mod by_path;
mod churn;
pub(crate) mod cochange;
pub(crate) mod common;
mod file;
mod fingerprint;
mod hotspots;
mod hotspots_symbol;
mod log;
mod mailmap;
mod search;
mod show;
mod symbol_diff;
mod symbol_history;
