//! A process-wide span recorder for the tests that check the spans a call opens and the thread hops
//! it makes. Tracing context does not cross a thread, so a thread-local subscriber would never see
//! the spans of a blocking thread; this one is installed globally, once, and a test selects its own
//! spans by the workspace key of its own temporary root.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Record};
use tracing::{Id, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::{LookupSpan, SpanRef};

/// One recorded span: a key of the recorder's own (the registry recycles a closed span's id), the
/// key of its parent and every field recorded on it.
#[derive(Debug, Clone)]
pub(crate) struct SpanRecord {
    pub(crate) id: u64,
    pub(crate) name: &'static str,
    pub(crate) parent: Option<u64>,
    pub(crate) fields: BTreeMap<String, String>,
}

impl SpanRecord {
    /// The recorded value of `name`, or `""` when the span has no such field.
    pub(crate) fn field(&self, name: &str) -> &str {
        self.fields.get(name).map_or("", String::as_str)
    }
}

struct Seq(u64);

#[derive(Default)]
struct Fields(BTreeMap<String, String>);

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_string(), format!("{value:?}"));
    }
}

struct Recorder;

fn recording() -> MutexGuard<'static, Vec<SpanRecord>> {
    static RECORDING: OnceLock<Mutex<Vec<SpanRecord>>> = OnceLock::new();
    RECORDING
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn seq_of<S: for<'a> LookupSpan<'a>>(span: &SpanRef<'_, S>) -> Option<u64> {
    span.extensions().get::<Seq>().map(|seq| seq.0)
}

impl<S: Subscriber + for<'a> LookupSpan<'a>> tracing_subscriber::Layer<S> for Recorder {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut fields = Fields::default();
        attrs.record(&mut fields);
        let Some(span) = ctx.span(id) else { return };
        let key = NEXT.fetch_add(1, Ordering::Relaxed);
        span.extensions_mut().insert(Seq(key));
        recording().push(SpanRecord {
            id: key,
            name: attrs.metadata().name(),
            parent: span.parent().as_ref().and_then(seq_of),
            fields: fields.0,
        });
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        values.record(&mut fields);
        let Some(key) = ctx.span(id).as_ref().and_then(seq_of) else { return };
        if let Some(span) = recording().iter_mut().find(|span| span.id == key) {
            span.fields.extend(fields.0);
        }
    }
}

/// Install the recorder as the process's subscriber, once.
pub(crate) fn install() {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Recorder))
            .expect("no other test installs a global subscriber");
    });
}

/// Every span recorded so far whose name is `name`, in creation order.
pub(crate) fn named(name: &str) -> Vec<SpanRecord> {
    recording().iter().filter(|span| span.name == name).cloned().collect()
}

/// The span recorded under the key `id`.
pub(crate) fn by_id(id: u64) -> Option<SpanRecord> {
    recording().iter().find(|span| span.id == id).cloned()
}
