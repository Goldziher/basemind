//! The `tracing` layer: it turns the engine's spans into finished OTLP spans and hands them to the
//! exporter. It exports only the spans of [`ALLOWED_SPANS`] and only the fields of
//! [`ALLOWED_FIELDS`], which are the ones the engine's `spans` module declares and documents as free
//! of paths, symbols and query text; everything else a span or an event carries is dropped here.
//!
//! Live spans sit in a table keyed by span id, so the trace context functions can find a span
//! without access to the subscriber: [`set_parent`] adopts a remote parent for a span and
//! [`current_traceparent`] formats the span current on the thread.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use basemind_engine::spans;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Span, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use super::encode::{Attr, FinishedSpan};

/// The span of one command, parented from `TRACEPARENT`; the name it exports comes from its
/// [`NAME_FIELD`].
pub(crate) const COMMAND_SPAN: &str = "command";
/// The field of [`COMMAND_SPAN`] that names the exported span.
pub(crate) const NAME_FIELD: &str = "otel.name";

/// The spans that are exported.
const ALLOWED_SPANS: &[&str] = &[
    COMMAND_SPAN,
    spans::SCAN,
    spans::SCAN_PHASE,
    spans::SCAN_LANE,
    spans::GIT_HISTORY_BUILD,
    spans::EMBED_PASS,
    spans::GC,
    spans::OP,
];

/// The span fields that become attributes.
const ALLOWED_FIELDS: &[&str] = &[
    spans::FIELD_WORKSPACE,
    spans::FIELD_VIEW,
    spans::FIELD_PHASE,
    spans::FIELD_LANE,
    spans::FIELD_OP,
    spans::FIELD_WAITED_MS,
];

struct Live {
    trace_id: [u8; 16],
    span_id: [u8; 8],
    parent_span_id: Option<[u8; 8]>,
    sampled: bool,
    name: String,
    start_nanos: u64,
    attributes: Vec<(&'static str, Attr)>,
}

static LIVE: LazyLock<Mutex<HashMap<u64, Live>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn live() -> MutexGuard<'static, HashMap<u64, Live>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn now_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
}

/// Random ids from the OS; an all-zero id is invalid in W3C trace context, so one is nudged.
fn random_id<const N: usize>() -> [u8; N] {
    let mut id = [0u8; N];
    if getrandom::fill(&mut id).is_err() || id == [0u8; N] {
        id[N - 1] = 1;
    }
    id
}

/// Collects the allowlisted fields of a span, and the exported name of a [`COMMAND_SPAN`].
#[derive(Default)]
struct Fields {
    attributes: Vec<(&'static str, Attr)>,
    name: Option<String>,
}

impl Fields {
    fn put(&mut self, field: &Field, value: Attr) {
        if field.name() == NAME_FIELD {
            if let Attr::Str(name) = value {
                self.name = Some(name);
            }
            return;
        }
        let Some(key) = ALLOWED_FIELDS.iter().copied().find(|allowed| *allowed == field.name()) else {
            return;
        };
        self.attributes.retain(|(existing, _)| *existing != key);
        self.attributes.push((key, value));
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Attr::Str(value.to_string()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, Attr::Int(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, Attr::Int(i64::try_from(value).unwrap_or(i64::MAX)));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, Attr::Bool(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.put(field, Attr::Str(format!("{value:?}")));
    }
}

/// The layer. It holds no state of its own: the exporter and sampler are the process's, and
/// reached through [`super::state`].
pub struct OtelLayer;

impl<S> Layer<S> for OtelLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let metadata = attrs.metadata();
        if !ALLOWED_SPANS.contains(&metadata.name()) {
            return;
        }
        let Some(state) = super::state() else { return };
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        let parent = match attrs.parent() {
            Some(parent) => ctx.span(parent),
            None if attrs.is_contextual() => ctx.lookup_current(),
            None => None,
        };
        let mut table = live();
        // The nearest ancestor that is exported: spans this layer ignores do not break the tree.
        let inherited = parent.and_then(|parent| {
            parent.scope().find_map(|ancestor| {
                table
                    .get(&ancestor.id().into_u64())
                    .map(|entry| (entry.trace_id, entry.span_id, entry.sampled))
            })
        });
        let (trace_id, parent_span_id, sampled) = match inherited {
            Some((trace_id, parent_span_id, sampled)) => (trace_id, Some(parent_span_id), sampled),
            None => {
                let trace_id = random_id::<16>();
                (trace_id, None, state.sampler.decide(&trace_id, None))
            }
        };
        table.insert(
            id.into_u64(),
            Live {
                trace_id,
                span_id: random_id::<8>(),
                parent_span_id,
                sampled,
                name: fields.name.unwrap_or_else(|| metadata.name().to_string()),
                start_nanos: now_nanos(),
                attributes: fields.attributes,
            },
        );
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
        let mut table = live();
        let Some(span) = table.get_mut(&id.into_u64()) else {
            return;
        };
        let mut fields = Fields::default();
        values.record(&mut fields);
        for (key, value) in fields.attributes {
            span.attributes.retain(|(existing, _)| *existing != key);
            span.attributes.push((key, value));
        }
    }

    fn on_close(&self, id: Id, _ctx: Context<'_, S>) {
        let Some(span) = live().remove(&id.into_u64()) else {
            return;
        };
        let Some(state) = super::state() else { return };
        if !span.sampled {
            return;
        }
        state.submit(FinishedSpan {
            trace_id: span.trace_id,
            span_id: span.span_id,
            parent_span_id: span.parent_span_id,
            name: span.name,
            start_nanos: span.start_nanos,
            end_nanos: now_nanos(),
            attributes: span.attributes,
        });
    }
}

/// A parsed W3C `traceparent`.
#[derive(Debug, PartialEq)]
pub(super) struct TraceContext {
    pub(super) trace_id: [u8; 16],
    pub(super) span_id: [u8; 8],
    pub(super) sampled: bool,
}

fn lower_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut bytes = [0u8; N];
    hex::decode_to_slice(text, &mut bytes).ok()?;
    (bytes != [0u8; N]).then_some(bytes)
}

/// Parse `00-<trace id>-<span id>-<flags>`. A version other than `00` may carry more fields, which
/// are ignored, as the W3C recommendation says; `ff` is invalid.
pub(super) fn parse_traceparent(text: &str) -> Option<TraceContext> {
    let mut parts = text.trim().split('-');
    let version = parts.next()?;
    let trace_id = lower_hex::<16>(parts.next()?)?;
    let span_id = lower_hex::<8>(parts.next()?)?;
    let flags = parts.next()?;
    let known_version =
        version.len() == 2 && version != "ff" && version.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    let flag_bits = u8::from_str_radix(flags, 16).ok().filter(|_| flags.len() == 2)?;
    let exact = version != "00" || parts.next().is_none();
    (known_version && exact).then_some(TraceContext {
        trace_id,
        span_id,
        sampled: flag_bits & 1 == 1,
    })
}

/// The W3C `traceparent` the process was started under, if it is well formed.
pub(crate) fn traceparent_from_env() -> Option<String> {
    let value = std::env::var("TRACEPARENT").ok()?;
    parse_traceparent(&value).map(|_| value.trim().to_string())
}

/// Make `traceparent` the parent of `span`, and its trace the trace of the spans opened under it
/// afterwards.
pub(crate) fn set_parent(span: &Span, traceparent: &str) {
    let (Some(context), Some(id), Some(state)) = (parse_traceparent(traceparent), span.id(), super::state()) else {
        return;
    };
    if let Some(entry) = live().get_mut(&id.into_u64()) {
        entry.trace_id = context.trace_id;
        entry.parent_span_id = Some(context.span_id);
        entry.sampled = state.sampler.decide(&context.trace_id, Some(context.sampled));
    }
}

/// The `traceparent` of the span current on this thread, if it is exported.
pub(crate) fn current_traceparent() -> Option<String> {
    let id = Span::current().id()?;
    let table = live();
    let span = table.get(&id.into_u64()).filter(|span| span.sampled)?;
    Some(format!(
        "00-{}-{}-01",
        hex::encode(span.trace_id),
        hex::encode(span.span_id)
    ))
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
