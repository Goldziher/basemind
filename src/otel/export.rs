//! The exporter: finished spans go through a bounded queue to one background thread, which batches
//! them, exports each batch to every sink and exports the metric snapshot on an interval. A full
//! queue drops the span and counts it; a sink that fails is reported once and the export goes on,
//! so an unreachable collector never fails or slows the command that produced the telemetry.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::config::{Settings, Sink};
use super::encode::{self, FinishedSpan};
use super::file::FileSink;
use super::wire::Node;
use super::{capture, metrics, transport};

/// How long past the longest export a shutdown waits for the queue to drain.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

enum Message {
    Span(Box<FinishedSpan>),
    Shutdown(SyncSender<()>),
}

/// The handle spans are submitted to.
pub(super) struct Exporter {
    queue: SyncSender<Message>,
    dropped: Arc<AtomicU64>,
    shutdown_wait: Duration,
    stopped: Mutex<bool>,
}

impl Exporter {
    /// Start the background thread for `settings`, or `None` when the thread cannot be spawned.
    pub(super) fn start(settings: Settings) -> Option<Self> {
        let (queue, receiver) = sync_channel(settings.queue_size.max(1));
        let dropped = Arc::new(AtomicU64::new(0));
        let shutdown_wait = settings.longest_timeout() * 2 + SHUTDOWN_GRACE;
        let worker = Worker::new(settings, Arc::clone(&dropped));
        std::thread::Builder::new()
            .name("basemind-otel".into())
            .spawn(move || worker.run(&receiver))
            .ok()?;
        Some(Self {
            queue,
            dropped,
            shutdown_wait,
            stopped: Mutex::new(false),
        })
    }

    /// Queue `span`; a full queue drops it.
    pub(super) fn submit(&self, span: FinishedSpan) {
        match self.queue.try_send(Message::Span(Box::new(span))) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Export what is queued and recorded and close the sinks, waiting a bounded time. Idempotent.
    pub(super) fn shutdown(&self) {
        let mut stopped = self.stopped.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::replace(&mut *stopped, true) {
            return;
        }
        let (done, finished) = sync_channel(1);
        if self.queue.send(Message::Shutdown(done)).is_ok() {
            let _ = finished.recv_timeout(self.shutdown_wait);
        }
    }
}

/// A sink with its once-only failure report.
struct Target<K> {
    kind: K,
    reported: bool,
}

struct Worker {
    resource: Vec<(String, String)>,
    http_traces: Vec<Target<super::config::HttpTarget>>,
    file_traces: Vec<Target<FileSink>>,
    http_metrics: Vec<Target<super::config::HttpTarget>>,
    file_metrics: Vec<Target<FileSink>>,
    batch_size: usize,
    schedule_delay: Duration,
    metric_interval: Duration,
    dropped: Arc<AtomicU64>,
    started_nanos: u64,
    runtime: Option<tokio::runtime::Runtime>,
    pending: Vec<FinishedSpan>,
}

impl Worker {
    fn new(settings: Settings, dropped: Arc<AtomicU64>) -> Self {
        let mut worker = Self {
            resource: settings.resource,
            http_traces: Vec::new(),
            file_traces: Vec::new(),
            http_metrics: Vec::new(),
            file_metrics: Vec::new(),
            batch_size: settings.batch_size,
            schedule_delay: settings.schedule_delay,
            metric_interval: settings.metric_interval,
            dropped,
            started_nanos: capture::now_nanos(),
            runtime: None,
            pending: Vec::new(),
        };
        for sink in settings.traces {
            match sink {
                Sink::Http(target) => worker.http_traces.push(Target::new(target)),
                Sink::File(target) => worker.add_file(&target, true),
            }
        }
        for sink in settings.metrics {
            match sink {
                Sink::Http(target) => worker.http_metrics.push(Target::new(target)),
                Sink::File(target) => worker.add_file(&target, false),
            }
        }
        worker
    }

    fn add_file(&mut self, target: &super::config::FileTarget, traces: bool) {
        let (sink, problem) = FileSink::open(target);
        if let Some(problem) = problem {
            tracing::warn!("{problem}; the file export is dropped");
        }
        let sinks = if traces {
            &mut self.file_traces
        } else {
            &mut self.file_metrics
        };
        sinks.push(Target::new(sink));
    }

    fn run(mut self, receiver: &Receiver<Message>) {
        let mut next_batch = Instant::now() + self.schedule_delay;
        let mut next_metrics = Instant::now() + self.metric_interval;
        let exports_metrics = !self.http_metrics.is_empty() || !self.file_metrics.is_empty();
        loop {
            let deadline = if exports_metrics {
                next_batch.min(next_metrics)
            } else {
                next_batch
            };
            match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Message::Span(span)) => {
                    self.pending.push(*span);
                    if self.pending.len() >= self.batch_size {
                        self.export_spans();
                        next_batch = Instant::now() + self.schedule_delay;
                    }
                }
                Ok(Message::Shutdown(done)) => {
                    self.finish();
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {
                    let now = Instant::now();
                    if now >= next_batch {
                        self.export_spans();
                        next_batch = now + self.schedule_delay;
                    }
                    if exports_metrics && now >= next_metrics {
                        self.export_metrics();
                        next_metrics = now + self.metric_interval;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    self.finish();
                    return;
                }
            }
        }
    }

    fn finish(&mut self) {
        self.export_spans();
        self.export_metrics();
        let dropped =
            self.dropped.load(Ordering::Relaxed) + self.file_traces.iter().map(|sink| sink.kind.dropped()).sum::<u64>();
        let record = encode::dropped_record(&self.resource, dropped);
        if dropped == 0 {
            return;
        }
        for sink in &mut self.file_traces {
            if let Some(problem) = sink.kind.finish(&record) {
                tracing::warn!("{problem}");
            }
        }
    }

    fn export_spans(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.pending);
        let request = encode::trace_request(&self.resource, &batch);
        self.send(&request, batch.len() as u64, true);
    }

    fn export_metrics(&mut self) {
        let now = capture::now_nanos();
        let Some(request) = metrics::request(&self.resource, &metrics::snapshot(), self.started_nanos, now) else {
            return;
        };
        self.send(&request, 0, false);
    }

    /// Send `request` to every sink of the signal. `items` is the span count a file sink counts as
    /// dropped when the request does not fit.
    fn send(&mut self, request: &Node, items: u64, traces: bool) {
        let (http_sinks, file_sinks) = if traces {
            (&mut self.http_traces, &mut self.file_traces)
        } else {
            (&mut self.http_metrics, &mut self.file_metrics)
        };
        for sink in file_sinks {
            if let Some(problem) = sink.kind.write(request, items) {
                tracing::warn!("{problem}");
            }
        }
        if http_sinks.is_empty() {
            return;
        }
        let body = request.to_protobuf();
        if self.runtime.is_none() {
            match transport::runtime() {
                Ok(runtime) => self.runtime = Some(runtime),
                Err(error) => {
                    tracing::warn!("cannot start the OTLP exporter's runtime: {error}");
                    return;
                }
            }
        }
        let Some(runtime) = self.runtime.as_ref() else { return };
        for sink in http_sinks {
            if let Err(error) = transport::post(runtime, &sink.kind, body.clone()) {
                sink.report(&format!("OTLP export to {} failed: {error}", sink.kind.authority));
            }
        }
    }
}

impl<K> Target<K> {
    fn new(kind: K) -> Self {
        Self { kind, reported: false }
    }

    /// Log `message` at `warn` the first time only.
    fn report(&mut self, message: &str) {
        if !self.reported {
            self.reported = true;
            tracing::warn!("{message}; further failures of this export are not logged");
        }
    }
}
