//! Opt-in OpenTelemetry export (the `otel` feature; `basemind manual observability`).
//!
//! The engine emits `tracing` spans and nothing else; this module, which only the root crate has, turns
//! them into OTLP. It is active when the feature is compiled in and the standard `OTEL_*` variables name
//! an endpoint or the file exporter; otherwise [`layer`] is `None` and the process pays nothing.
//!
//! Spans leave through a bounded queue to one background thread that batches them and posts them over
//! HTTP/protobuf, or appends them as OTLP JSON Lines to a file. The metrics in the `metrics` module leave the
//! same way. An unreachable collector costs a warning, once, and never fails or slows a command.
//!
//! Without the feature every public item here exists and does nothing, so callers need no `cfg`.

use tracing_subscriber::Layer;

/// The type of [`layer`]'s layer, the same with and without the feature.
pub type ExportLayer<S> = Box<dyn Layer<S> + Send + Sync + 'static>;

#[cfg(feature = "otel")]
mod active;
#[cfg(feature = "otel")]
mod capture;
#[cfg(feature = "otel")]
mod config;
#[cfg(feature = "otel")]
mod encode;
#[cfg(feature = "otel")]
mod export;
#[cfg(feature = "otel")]
mod file;
#[cfg(feature = "otel")]
pub(crate) mod metrics;
#[cfg(feature = "otel")]
mod transport;
#[cfg(feature = "otel")]
mod wire;

#[cfg(feature = "otel")]
pub use active::{CommandGuard, Guard, enter_command, guard, layer};
#[cfg(feature = "otel")]
use active::{metrics_enabled, state};
#[cfg(feature = "otel")]
pub(crate) use capture::{current_traceparent, set_parent, traceparent_from_env};

#[cfg(not(feature = "otel"))]
mod inactive;
#[cfg(not(feature = "otel"))]
pub use inactive::{CommandGuard, Guard, enter_command, guard, layer};
