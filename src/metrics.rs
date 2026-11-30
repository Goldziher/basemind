//! The places that record a metric. With the `otel` feature and an exporter configured each call
//! records into the exported set (`basemind manual observability` lists it); otherwise each is a
//! no-op, so a call site needs no `cfg`. Every label is a `&'static str` the caller chose, so nothing
//! a user typed or a file path can reach a label.

use std::path::Path;
use std::time::Duration;

use crate::scanner::ScanReport;

/// Record a finished scan of `root`: the wall time of each phase it entered, the files it visited by
/// outcome, and the size of the index and vector stores on disk.
pub fn scan_report(root: &Path, report: &ScanReport) {
    #[cfg(feature = "otel")]
    crate::otel::metrics::record_scan(root, report);
    #[cfg(not(feature = "otel"))]
    let _ = (root, report);
}

/// Record one tool call: its latency and whether it succeeded.
pub fn tool_call(tool: &'static str, succeeded: bool, elapsed: Duration) {
    #[cfg(feature = "otel")]
    crate::otel::metrics::tool_call(tool, if succeeded { "ok" } else { "error" }, elapsed);
    #[cfg(not(feature = "otel"))]
    let _ = (tool, succeeded, elapsed);
}

/// Record the time a tool call waited for admission.
pub fn admission_wait(elapsed: Duration) {
    #[cfg(feature = "otel")]
    crate::otel::metrics::admission_wait(elapsed);
    #[cfg(not(feature = "otel"))]
    let _ = elapsed;
}
