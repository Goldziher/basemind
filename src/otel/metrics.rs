//! The metric set: in-process aggregation behind a lock, and the `ExportMetricsServiceRequest` of
//! a snapshot. Every attribute value is a `&'static str` chosen by the code that records, so no
//! path, symbol, query or repository path can become a label, and the series count is capped.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use super::encode::{Attr, key_value, resource, scope};
use super::wire::{Node, Val};

/// Duration of one scan phase, in seconds; attribute `phase`.
pub(crate) const SCAN_PHASE_DURATION: &str = "basemind.scan.phase.duration";
/// Files by outcome in one scan; attribute `state`.
pub(crate) const SCAN_FILES: &str = "basemind.scan.files";
/// Latency of one tool call, in seconds; attributes `tool` and `outcome`.
pub(crate) const TOOL_CALL_DURATION: &str = "basemind.tool.call.duration";
/// Time a tool call waited for admission, in seconds.
pub(crate) const ADMISSION_WAIT_DURATION: &str = "basemind.admission.wait.duration";
/// Embedding batches run, one per model call.
pub(crate) const EMBED_BATCHES: &str = "basemind.embed.batches";
/// Wall time of one embedding batch, in seconds.
pub(crate) const EMBED_BATCH_DURATION: &str = "basemind.embed.batch.duration";
/// Size of the workspace index on disk, in bytes.
pub(crate) const INDEX_SIZE: &str = "basemind.index.size";
/// Size of the vector stores on disk, in bytes.
pub(crate) const VECTOR_SIZE: &str = "basemind.vector.size";

/// Upper bounds of the duration histograms, in seconds.
const BOUNDS: [f64; 12] = [0.001, 0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0];
/// The most series the table holds; a new series past it is dropped.
const MAX_SERIES: usize = 512;
/// `AGGREGATION_TEMPORALITY_CUMULATIVE`.
const CUMULATIVE: i32 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Counter,
    Gauge,
    Histogram,
}

struct Spec {
    name: &'static str,
    unit: &'static str,
    description: &'static str,
    kind: Kind,
}

const SPECS: &[Spec] = &[
    Spec {
        name: SCAN_PHASE_DURATION,
        unit: "s",
        description: "Wall time of one scan phase.",
        kind: Kind::Histogram,
    },
    Spec {
        name: SCAN_FILES,
        unit: "{file}",
        description: "Files a scan visited, by outcome.",
        kind: Kind::Counter,
    },
    Spec {
        name: TOOL_CALL_DURATION,
        unit: "s",
        description: "Latency of one tool call.",
        kind: Kind::Histogram,
    },
    Spec {
        name: ADMISSION_WAIT_DURATION,
        unit: "s",
        description: "Time a tool call waited for admission.",
        kind: Kind::Histogram,
    },
    Spec {
        name: EMBED_BATCHES,
        unit: "{batch}",
        description: "Embedding batches run.",
        kind: Kind::Counter,
    },
    Spec {
        name: EMBED_BATCH_DURATION,
        unit: "s",
        description: "Wall time of one embedding batch.",
        kind: Kind::Histogram,
    },
    Spec {
        name: INDEX_SIZE,
        unit: "By",
        description: "Size of the workspace index on disk.",
        kind: Kind::Gauge,
    },
    Spec {
        name: VECTOR_SIZE,
        unit: "By",
        description: "Size of the vector stores on disk.",
        kind: Kind::Gauge,
    },
];

type Labels = Vec<(&'static str, &'static str)>;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Value {
    Sum(u64),
    Gauge(u64),
    Histogram(Histogram),
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Histogram {
    counts: [u64; BOUNDS.len() + 1],
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
}

impl Histogram {
    fn new() -> Self {
        Self {
            counts: [0; BOUNDS.len() + 1],
            count: 0,
            sum: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
        }
    }

    fn record(&mut self, value: f64) {
        let bucket = BOUNDS.iter().position(|bound| value <= *bound).unwrap_or(BOUNDS.len());
        self.counts[bucket] += 1;
        self.count += 1;
        self.sum += value;
        self.min = self.min.min(value);
        self.max = self.max.max(value);
    }
}

type Table = BTreeMap<(&'static str, Labels), Value>;

static TABLE: LazyLock<Mutex<Table>> = LazyLock::new(|| Mutex::new(Table::new()));

fn update(name: &'static str, labels: Labels, change: impl FnOnce(&mut Value), new: impl FnOnce() -> Value) {
    if !super::metrics_enabled() {
        return;
    }
    let mut table = TABLE.lock().unwrap_or_else(PoisonError::into_inner);
    let at_capacity = table.len() >= MAX_SERIES;
    match table.get_mut(&(name, labels.clone())) {
        Some(value) => change(value),
        None if at_capacity => {}
        None => {
            let mut value = new();
            change(&mut value);
            table.insert((name, labels), value);
        }
    }
}

fn observe(name: &'static str, labels: Labels, elapsed: Duration) {
    let seconds = elapsed.as_secs_f64();
    update(
        name,
        labels,
        |value| {
            if let Value::Histogram(histogram) = value {
                histogram.record(seconds);
            }
        },
        || Value::Histogram(Histogram::new()),
    );
}

/// Add `count` to a counter.
fn add(name: &'static str, labels: Labels, count: u64) {
    update(
        name,
        labels,
        |value| {
            if let Value::Sum(total) = value {
                *total = total.saturating_add(count);
            }
        },
        || Value::Sum(0),
    );
}

fn set_gauge(name: &'static str, bytes: u64) {
    update(
        name,
        Vec::new(),
        |value| *value = Value::Gauge(bytes),
        || Value::Gauge(bytes),
    );
}

pub(crate) fn scan_phase(phase: &'static str, elapsed: Duration) {
    observe(SCAN_PHASE_DURATION, vec![("phase", phase)], elapsed);
}

pub(crate) fn scan_files(state: &'static str, count: u64) {
    add(SCAN_FILES, vec![("state", state)], count);
}

pub(crate) fn tool_call(tool: &'static str, outcome: &'static str, elapsed: Duration) {
    observe(TOOL_CALL_DURATION, vec![("tool", tool), ("outcome", outcome)], elapsed);
}

pub(crate) fn admission_wait(elapsed: Duration) {
    observe(ADMISSION_WAIT_DURATION, Vec::new(), elapsed);
}

pub(crate) fn embedding_batch(elapsed: Duration) {
    add(EMBED_BATCHES, Vec::new(), 1);
    observe(EMBED_BATCH_DURATION, Vec::new(), elapsed);
}

pub(crate) fn store_size(index_bytes: u64, vector_bytes: u64) {
    set_gauge(INDEX_SIZE, index_bytes);
    set_gauge(VECTOR_SIZE, vector_bytes);
}

/// Record the sizes of the index and vector stores of `root` on disk.
pub(crate) fn record_store_size(root: &Path) {
    if !super::metrics_enabled() {
        return;
    }
    let workspace = crate::store_layout::workspace_cache_dir(root);
    let vectors = [
        crate::store_layout::group_lance_dir_of(&workspace),
        crate::store_layout::group_code_lance_dir_of(&workspace),
    ];
    store_size(
        dir_bytes(&workspace),
        vectors.iter().flatten().map(|dir| dir_bytes(dir)).sum(),
    );
}

/// Best-effort sum of the file sizes under `dir`; what cannot be read counts as nothing.
fn dir_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => total += entry.metadata().map_or(0, |meta| meta.len()),
                _ => {}
            }
        }
    }
    total
}

/// Every series recorded so far.
pub(super) fn snapshot() -> Vec<((&'static str, Labels), Value)> {
    let table = TABLE.lock().unwrap_or_else(PoisonError::into_inner);
    table.iter().map(|(key, value)| (key.clone(), value.clone())).collect()
}

fn attributes(labels: &Labels) -> Val {
    Val::List(
        labels
            .iter()
            .map(|(key, value)| key_value(key, &Attr::Str((*value).to_string())))
            .collect(),
    )
}

fn point(labels: &Labels, start: u64, now: u64, value: &Value) -> Node {
    match value {
        Value::Sum(number) | Value::Gauge(number) => Node::new()
            .with(7, "attributes", attributes(labels))
            .with(2, "startTimeUnixNano", Val::Fixed64(start))
            .with(3, "timeUnixNano", Val::Fixed64(now))
            .with(6, "asInt", Val::Fixed64(*number)),
        Value::Histogram(histogram) => Node::new()
            .with(9, "attributes", attributes(labels))
            .with(2, "startTimeUnixNano", Val::Fixed64(start))
            .with(3, "timeUnixNano", Val::Fixed64(now))
            .with(4, "count", Val::Fixed64(histogram.count))
            .with(5, "sum", Val::F64(histogram.sum))
            .with(6, "bucketCounts", Val::PackedFixed64(histogram.counts.to_vec()))
            .with(7, "explicitBounds", Val::PackedF64(BOUNDS.to_vec()))
            .with(11, "min", Val::F64(histogram.min))
            .with(12, "max", Val::F64(histogram.max)),
    }
}

fn metric(spec: &Spec, points: Vec<Node>) -> Node {
    let node = Node::new()
        .with(1, "name", Val::Str(spec.name.to_string()))
        .with(2, "description", Val::Str(spec.description.to_string()))
        .with(3, "unit", Val::Str(spec.unit.to_string()));
    match spec.kind {
        Kind::Counter => node.with(
            7,
            "sum",
            Val::Msg(
                Node::new()
                    .with(1, "dataPoints", Val::List(points))
                    .with(2, "aggregationTemporality", Val::Enum(CUMULATIVE))
                    .with(3, "isMonotonic", Val::Bool(true)),
            ),
        ),
        Kind::Gauge => node.with(
            5,
            "gauge",
            Val::Msg(Node::new().with(1, "dataPoints", Val::List(points))),
        ),
        Kind::Histogram => node.with(
            9,
            "histogram",
            Val::Msg(Node::new().with(1, "dataPoints", Val::List(points)).with(
                2,
                "aggregationTemporality",
                Val::Enum(CUMULATIVE),
            )),
        ),
    }
}

/// The `ExportMetricsServiceRequest` of `series`, cumulative since `start_nanos`; `None` when
/// nothing has been recorded.
pub(super) fn request(
    resource_attributes: &[(String, String)],
    series: &[((&'static str, Labels), Value)],
    start_nanos: u64,
    now_nanos: u64,
) -> Option<Node> {
    let metrics: Vec<Node> = SPECS
        .iter()
        .filter_map(|spec| {
            let points: Vec<Node> = series
                .iter()
                .filter(|((name, _), _)| *name == spec.name)
                .map(|((_, labels), value)| point(labels, start_nanos, now_nanos, value))
                .collect();
            (!points.is_empty()).then(|| metric(spec, points))
        })
        .collect();
    if metrics.is_empty() {
        return None;
    }
    let scope_metrics = Node::new()
        .with(1, "scope", Val::Msg(scope()))
        .with(2, "metrics", Val::List(metrics));
    let resource_metrics = Node::new()
        .with(1, "resource", Val::Msg(resource(resource_attributes, &[])))
        .with(2, "scopeMetrics", Val::List(vec![scope_metrics]));
    Some(Node::new().with(1, "resourceMetrics", Val::List(vec![resource_metrics])))
}

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;
