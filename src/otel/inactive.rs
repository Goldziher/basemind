//! The entry points of a build without the `otel` feature: they exist and do nothing.

use tracing_subscriber::registry::LookupSpan;

use super::ExportLayer;

/// Always `None`: this build does not export.
pub fn layer<S>() -> Option<ExportLayer<S>>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    None
}

/// Holds nothing in this build.
#[must_use = "the exporter flushes when this is dropped"]
pub struct Guard;

/// Returns a guard that does nothing.
pub fn guard() -> Guard {
    Guard
}

/// Holds nothing in this build.
#[must_use = "the span closes when this is dropped"]
pub struct CommandGuard;

/// Opens no span in this build.
pub fn enter_command(_subcommand: Option<&str>) -> CommandGuard {
    CommandGuard
}
