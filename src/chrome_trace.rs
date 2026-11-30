//! Self-profiling: the engine's spans as a Chrome trace file.
//!
//! With the `profiling` feature and `BASEMIND_TRACE=<path>` in the environment, [`layer`] returns a
//! `tracing` layer that writes every engine span (see `basemind_engine::spans`) to `<path>` in the
//! Chrome trace event format, which Perfetto (`ui.perfetto.dev`) and `chrome://tracing` load. The
//! layer carries its own filter, so the spans are recorded whatever `RUST_LOG` and `-v` say and the
//! stderr output is the same with or without it.
//!
//! The file records span names, timing and thread names only: span fields (workspace keys, view,
//! phase and lane names) and source locations are left out, and events are not recorded. The
//! returned [`Guard`] finishes the file when it is dropped; hold it for the whole command. Without
//! the feature, or without the variable, [`layer`] answers `None`.

use tracing::Subscriber;
use tracing_subscriber::Layer;
use tracing_subscriber::registry::LookupSpan;

/// The environment variable naming the trace file.
pub const ENV_TRACE: &str = "BASEMIND_TRACE";

/// Finishes and flushes the trace file on drop.
#[cfg(feature = "profiling")]
pub type Guard = tracing_chrome::FlushGuard;
/// Finishes and flushes the trace file on drop.
#[cfg(not(feature = "profiling"))]
pub type Guard = ();

/// The trace layer and its guard when `BASEMIND_TRACE` names a writable file, else `None`.
///
/// A file that cannot be created is reported on stderr and profiling stays off; it never fails the
/// command.
#[cfg(feature = "profiling")]
pub fn layer<S>() -> Option<(impl Layer<S>, Guard)>
where
    S: Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    let path = std::env::var_os(ENV_TRACE).filter(|path| !path.is_empty())?;
    let file = match std::fs::File::create(&path) {
        Ok(file) => file,
        Err(error) => {
            eprintln!(
                "warning: {ENV_TRACE}: cannot create {}: {error}",
                path.to_string_lossy()
            );
            return None;
        }
    };
    let (layer, guard) = tracing_chrome::ChromeLayerBuilder::new()
        .writer(std::io::BufWriter::new(file))
        .include_args(false)
        .include_locations(false)
        .build();
    Some((layer.with_filter(tracing_subscriber::filter::filter_fn(admits)), guard))
}

/// Always `None`: the build has no `profiling` feature.
#[cfg(not(feature = "profiling"))]
pub fn layer<S>() -> Option<(impl Layer<S>, Guard)>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    None::<(tracing_subscriber::layer::Identity, Guard)>
}

/// Spans of the engine and the binary at `debug` or coarser. Events are left out: their names carry
/// a source location.
#[cfg(feature = "profiling")]
fn admits(metadata: &tracing::Metadata<'_>) -> bool {
    metadata.is_span() && *metadata.level() <= tracing::Level::DEBUG && in_scope(metadata.target())
}

#[cfg(feature = "profiling")]
fn in_scope(target: &str) -> bool {
    ["basemind", "basemind_engine"].iter().any(|root| {
        target
            .strip_prefix(root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with("::"))
    })
}

#[cfg(all(test, feature = "profiling"))]
mod tests {
    use super::in_scope;

    #[test]
    fn in_scope_admits_the_engine_and_the_binary_only() {
        for (target, expected) in [
            ("basemind", true),
            ("basemind::scanner", true),
            ("basemind_engine", true),
            ("basemind_engine::spans", true),
            ("basemind_engineering", false),
            ("basemindx", false),
            ("lance::dataset", false),
            ("", false),
        ] {
            assert_eq!(in_scope(target), expected, "{target}");
        }
    }
}
