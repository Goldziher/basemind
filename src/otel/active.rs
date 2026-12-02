//! The process state of the `otel` feature and the entry points `main` calls.

use std::sync::OnceLock;

use tracing::Level;
use tracing::span::EnteredSpan;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::Targets;
use tracing_subscriber::registry::LookupSpan;

use super::ExportLayer;
use super::capture::OtelLayer;
use super::config::{Sampler, Settings};
use super::encode::FinishedSpan;
use super::export::Exporter;

/// What the environment asked for, and the exporter that serves it.
pub(super) struct State {
    pub(super) sampler: Sampler,
    traces: bool,
    metrics: bool,
    warnings: Vec<String>,
    exporter: Option<Exporter>,
}

impl State {
    pub(super) fn submit(&self, span: FinishedSpan) {
        if let Some(exporter) = &self.exporter {
            exporter.submit(span);
        }
    }
}

static STATE: OnceLock<State> = OnceLock::new();

fn init() -> State {
    let mut settings = Settings::from_env();
    let warnings = std::mem::take(&mut settings.warnings);
    let sampler = settings.sampler.clone();
    let (traces, metrics) = (!settings.traces.is_empty(), !settings.metrics.is_empty());
    let exporter = settings.is_active().then(|| Exporter::start(settings)).flatten();
    let started = exporter.is_some();
    State {
        sampler,
        traces: traces && started,
        metrics: metrics && started,
        warnings,
        exporter,
    }
}

fn process() -> &'static State {
    STATE.get_or_init(init)
}

/// The process state, when an exporter is running.
pub(super) fn state() -> Option<&'static State> {
    Some(process()).filter(|state| state.exporter.is_some())
}

/// Whether metrics are being exported; the recording functions of [`super::metrics`] check it.
pub(super) fn metrics_enabled() -> bool {
    process().metrics
}

/// The layer that exports the engine's spans, or `None` when no span export is configured.
///
/// It carries its own filter (`debug` for the engine and this crate), so the spans reach it whatever
/// `RUST_LOG` says, and `RUST_LOG` filters the stderr output only.
pub fn layer<S>() -> Option<ExportLayer<S>>
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    process().traces.then(|| {
        let filter = Targets::new()
            .with_target("basemind_engine", Level::DEBUG)
            .with_target("basemind", Level::DEBUG);
        Layer::<S>::with_filter(OtelLayer, filter).boxed()
    })
}

/// Flushes the exporter when dropped: hold it for the life of the process.
#[must_use = "the exporter flushes when this is dropped"]
pub struct Guard(());

/// Report what the export configuration got wrong, through the installed subscriber, and return the
/// guard that flushes the exporter on exit, after a failed or cancelled command too.
pub fn guard() -> Guard {
    for warning in &process().warnings {
        tracing::warn!("{warning}");
    }
    if metrics_enabled() {
        crate::embed_observer::set_batch_observer(crate::metrics::record_embedding_batch);
    }
    Guard(())
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(exporter) = &process().exporter {
            exporter.shutdown();
        }
    }
}

/// The root span of the running command, entered until the guard drops.
#[must_use = "the span closes when this is dropped"]
pub struct CommandGuard(#[allow(dead_code, reason = "held to keep the span entered")] Option<EnteredSpan>);

/// Open the root span of the command `subcommand` names, as a child of the `TRACEPARENT` of the
/// environment when it has one. Without a span export it opens nothing.
pub fn enter_command(subcommand: Option<&str>) -> CommandGuard {
    if !state().is_some_and(|state| state.traces) {
        return CommandGuard(None);
    }
    let name = format!("basemind {}", subcommand.unwrap_or_default());
    let span = tracing::debug_span!("command", otel.name = name.trim_end());
    if let Some(traceparent) = crate::trace_context::traceparent_from_env() {
        crate::trace_context::set_parent(&span, &traceparent);
    }
    CommandGuard(Some(span.entered()))
}
