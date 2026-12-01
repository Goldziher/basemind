//! The export configuration, read from the standard `OTEL_*` variables and the two file-exporter
//! variables of this tool. Parsing takes a lookup function, so it is tested without touching the
//! process environment.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

/// The service name a resource carries when `OTEL_SERVICE_NAME` is unset.
pub(super) const DEFAULT_SERVICE: &str = "basemind";
/// Where the file exporter writes spans.
pub(super) const FILE_ENV: &str = "BASEMIND_OTEL_FILE";
/// Where the file exporter writes metrics; defaults to the span file with `.metrics` appended.
pub(super) const METRICS_FILE_ENV: &str = "BASEMIND_OTEL_METRICS_FILE";
/// The size past which the file exporter drops what it would write.
pub(super) const FILE_MAX_BYTES_ENV: &str = "BASEMIND_OTEL_FILE_MAX_BYTES";
/// The default of [`FILE_MAX_BYTES_ENV`].
pub(super) const DEFAULT_FILE_MAX_BYTES: u64 = 64 * 1024 * 1024;

const DEFAULT_QUEUE_SIZE: usize = 2048;
const DEFAULT_BATCH_SIZE: usize = 512;
const DEFAULT_SCHEDULE_DELAY: Duration = Duration::from_secs(5);
const DEFAULT_METRIC_INTERVAL: Duration = Duration::from_secs(60);
/// Shorter than the SDK default of ten seconds: a command never waits long on a collector.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);

/// A signal this exporter carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Signal {
    Traces,
    Metrics,
}

impl Signal {
    fn exporter_var(self) -> &'static str {
        match self {
            Self::Traces => "OTEL_TRACES_EXPORTER",
            Self::Metrics => "OTEL_METRICS_EXPORTER",
        }
    }

    fn endpoint_var(self) -> &'static str {
        match self {
            Self::Traces => "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
            Self::Metrics => "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
        }
    }

    fn protocol_var(self) -> &'static str {
        match self {
            Self::Traces => "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
            Self::Metrics => "OTEL_EXPORTER_OTLP_METRICS_PROTOCOL",
        }
    }

    fn headers_var(self) -> &'static str {
        match self {
            Self::Traces => "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
            Self::Metrics => "OTEL_EXPORTER_OTLP_METRICS_HEADERS",
        }
    }

    fn timeout_var(self) -> &'static str {
        match self {
            Self::Traces => "OTEL_EXPORTER_OTLP_TRACES_TIMEOUT",
            Self::Metrics => "OTEL_EXPORTER_OTLP_METRICS_TIMEOUT",
        }
    }

    /// The path the signal is posted to under a generic endpoint.
    fn path(self) -> &'static str {
        match self {
            Self::Traces => "v1/traces",
            Self::Metrics => "v1/metrics",
        }
    }
}

/// How a root span is chosen for export (`OTEL_TRACES_SAMPLER`).
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Sampler {
    AlwaysOn,
    AlwaysOff,
    Ratio(f64),
    /// Follow the remote parent's sampled flag; decide with the inner sampler when there is none.
    ParentBased(Box<Sampler>),
}

impl Sampler {
    fn parse(name: &str, arg: Option<&str>, warnings: &mut Vec<String>) -> Self {
        let mut ratio = || match arg.map(str::parse::<f64>) {
            None => Self::Ratio(1.0),
            Some(Ok(ratio)) if (0.0..=1.0).contains(&ratio) => Self::Ratio(ratio),
            Some(_) => {
                warnings.push(format!(
                    "OTEL_TRACES_SAMPLER_ARG is not a ratio between 0 and 1 ({arg:?}); sampling every trace"
                ));
                Self::AlwaysOn
            }
        };
        match name.to_ascii_lowercase().as_str() {
            "always_on" => Self::AlwaysOn,
            "always_off" => Self::AlwaysOff,
            "traceidratio" => ratio(),
            "parentbased_always_on" => Self::ParentBased(Box::new(Self::AlwaysOn)),
            "parentbased_always_off" => Self::ParentBased(Box::new(Self::AlwaysOff)),
            "parentbased_traceidratio" => Self::ParentBased(Box::new(ratio())),
            other => {
                warnings.push(format!(
                    "OTEL_TRACES_SAMPLER `{other}` is not supported; using parentbased_always_on"
                ));
                Self::default()
            }
        }
    }

    /// Whether the trace `trace_id` is exported; `remote_sampled` is the sampled flag of the
    /// `traceparent` the trace continues, if any.
    pub(super) fn decide(&self, trace_id: &[u8; 16], remote_sampled: Option<bool>) -> bool {
        match self {
            Self::AlwaysOn => true,
            Self::AlwaysOff => false,
            Self::Ratio(ratio) => {
                let mut tail = [0u8; 8];
                tail.copy_from_slice(&trace_id[8..]);
                let value = u64::from_be_bytes(tail) & (u64::MAX >> 1);
                // The ratio scaled onto the 63 bits the comparison uses.
                let bound = (*ratio * (1u64 << 63) as f64) as u64;
                value < bound
            }
            Self::ParentBased(root) => remote_sampled.unwrap_or_else(|| root.decide(trace_id, None)),
        }
    }
}

impl Default for Sampler {
    fn default() -> Self {
        Self::ParentBased(Box::new(Self::AlwaysOn))
    }
}

/// An OTLP/HTTP collector.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct HttpTarget {
    /// `host:port`, what the connection dials.
    pub(super) connect: String,
    /// The `Host` header.
    pub(super) authority: String,
    /// The request target.
    pub(super) path: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) timeout: Duration,
}

/// A file written as OTLP JSON Lines.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct FileTarget {
    pub(super) path: PathBuf,
    pub(super) max_bytes: u64,
}

/// Where a signal goes.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Sink {
    Http(HttpTarget),
    File(FileTarget),
}

/// Everything the exporter reads from the environment.
pub(super) struct Settings {
    pub(super) resource: Vec<(String, String)>,
    pub(super) sampler: Sampler,
    pub(super) traces: Vec<Sink>,
    pub(super) metrics: Vec<Sink>,
    pub(super) queue_size: usize,
    pub(super) batch_size: usize,
    pub(super) schedule_delay: Duration,
    pub(super) metric_interval: Duration,
    /// Problems found while reading, logged once the subscriber is installed.
    pub(super) warnings: Vec<String>,
}

impl Settings {
    /// Whether any signal has somewhere to go.
    pub(super) fn is_active(&self) -> bool {
        !self.traces.is_empty() || !self.metrics.is_empty()
    }

    /// The longest time one export may take, over every collector.
    pub(super) fn longest_timeout(&self) -> Duration {
        self.traces
            .iter()
            .chain(&self.metrics)
            .filter_map(|sink| match sink {
                Sink::Http(target) => Some(target.timeout),
                Sink::File(_) => None,
            })
            .max()
            .unwrap_or_default()
    }

    /// Read the settings from the process environment.
    pub(super) fn from_env() -> Self {
        Self::from_lookup(&|name| std::env::var(name).ok().filter(|value| !value.trim().is_empty()))
    }

    pub(super) fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut warnings = Vec::new();
        let disabled = lookup("OTEL_SDK_DISABLED").is_some_and(|value| value.trim().eq_ignore_ascii_case("true"));
        let (traces, metrics) = if disabled {
            (Vec::new(), Vec::new())
        } else {
            (
                sinks(lookup, Signal::Traces, &mut warnings),
                sinks(lookup, Signal::Metrics, &mut warnings),
            )
        };
        let sampler = lookup("OTEL_TRACES_SAMPLER").map_or_else(Sampler::default, |name| {
            Sampler::parse(&name, lookup("OTEL_TRACES_SAMPLER_ARG").as_deref(), &mut warnings)
        });
        Self {
            resource: resource(lookup, &mut warnings),
            sampler,
            traces,
            metrics,
            queue_size: number(lookup, "OTEL_BSP_MAX_QUEUE_SIZE", &mut warnings).unwrap_or(DEFAULT_QUEUE_SIZE),
            batch_size: number(lookup, "OTEL_BSP_MAX_EXPORT_BATCH_SIZE", &mut warnings)
                .unwrap_or(DEFAULT_BATCH_SIZE)
                .max(1),
            schedule_delay: millis(lookup, "OTEL_BSP_SCHEDULE_DELAY", &mut warnings).unwrap_or(DEFAULT_SCHEDULE_DELAY),
            metric_interval: millis(lookup, "OTEL_METRIC_EXPORT_INTERVAL", &mut warnings)
                .unwrap_or(DEFAULT_METRIC_INTERVAL),
            warnings,
        }
    }
}

fn number<T: FromStr>(lookup: &dyn Fn(&str) -> Option<String>, name: &str, warnings: &mut Vec<String>) -> Option<T> {
    let raw = lookup(name)?;
    match raw.trim().parse() {
        Ok(value) => Some(value),
        Err(_) => {
            warnings.push(format!("{name} is not a number ({raw:?}); using the default"));
            None
        }
    }
}

fn millis(lookup: &dyn Fn(&str) -> Option<String>, name: &str, warnings: &mut Vec<String>) -> Option<Duration> {
    number::<u64>(lookup, name, warnings).map(Duration::from_millis)
}

/// `service.name` from `OTEL_SERVICE_NAME`, over `OTEL_RESOURCE_ATTRIBUTES`, over the default.
fn resource(lookup: &dyn Fn(&str) -> Option<String>, warnings: &mut Vec<String>) -> Vec<(String, String)> {
    let mut attributes = lookup("OTEL_RESOURCE_ATTRIBUTES")
        .map(|raw| key_values("OTEL_RESOURCE_ATTRIBUTES", &raw, warnings))
        .unwrap_or_default();
    let service = lookup("OTEL_SERVICE_NAME");
    let named = attributes.iter().any(|(key, _)| key == "service.name");
    attributes.retain(|(key, _)| key != "service.name" || service.is_none());
    if service.is_some() || !named {
        attributes.insert(
            0,
            (
                "service.name".to_string(),
                service.unwrap_or_else(|| DEFAULT_SERVICE.to_string()),
            ),
        );
    }
    if !attributes.iter().any(|(key, _)| key == "service.version") {
        attributes.push(("service.version".to_string(), env!("CARGO_PKG_VERSION").to_string()));
    }
    attributes
}

/// `key=value,key=value`, values percent-decoded; a malformed pair is reported and skipped.
fn key_values(name: &str, raw: &str, warnings: &mut Vec<String>) -> Vec<(String, String)> {
    raw.split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| match pair.split_once('=') {
            Some((key, value)) if !key.trim().is_empty() => {
                Some((key.trim().to_string(), percent_decode(value.trim())))
            }
            _ => {
                warnings.push(format!("{name} has a pair without a key or an `=`; skipped"));
                None
            }
        })
        .collect()
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let escaped = (bytes[at] == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                at += 3;
            }
            None => {
                decoded.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The sinks `signal` is exported to, from `OTEL_<SIGNAL>_EXPORTER` (a comma list) and the
/// endpoint and file variables. With the exporter variable unset, `otlp` is implied and so is
/// `file` when [`FILE_ENV`] names a path, so that variable alone turns the file export on. A
/// variable that is set without `file` while a path is configured warns that the path is unused.
fn sinks(lookup: &dyn Fn(&str) -> Option<String>, signal: Signal, warnings: &mut Vec<String>) -> Vec<Sink> {
    let listed: Vec<String> = lookup(signal.exporter_var())
        .map(|raw| {
            raw.split(',')
                .map(|name| name.trim().to_ascii_lowercase())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut sinks = Vec::new();
    if listed.iter().any(|name| name == "none") {
        return sinks;
    }
    for name in &listed {
        if !matches!(name.as_str(), "otlp" | "file") {
            warnings.push(format!(
                "{} names the `{name}` exporter, which this build does not provide; `otlp` and `file` are available",
                signal.exporter_var()
            ));
        }
    }
    if listed.is_empty() || listed.iter().any(|name| name == "otlp") {
        match http_target(lookup, signal, warnings) {
            Ok(Some(target)) => sinks.push(Sink::Http(target)),
            Ok(None) => {}
            Err(problem) => warnings.push(problem),
        }
    }
    let file_selected = listed.iter().any(|name| name == "file");
    if !listed.is_empty() && !file_selected && lookup(FILE_ENV).is_some() {
        warnings.push(format!(
            "{FILE_ENV} is set but {} does not list `file`; {signal:?} are not exported to a file",
            signal.exporter_var()
        ));
    }
    if file_selected || (listed.is_empty() && lookup(FILE_ENV).is_some()) {
        match file_target(lookup, signal, warnings) {
            Some(target) => sinks.push(Sink::File(target)),
            None => warnings.push(format!(
                "{} is `file` but {FILE_ENV} names no path; {signal:?} are not exported to a file",
                signal.exporter_var()
            )),
        }
    }
    sinks
}

fn file_target(
    lookup: &dyn Fn(&str) -> Option<String>,
    signal: Signal,
    warnings: &mut Vec<String>,
) -> Option<FileTarget> {
    let traces = lookup(FILE_ENV).map(PathBuf::from)?;
    let path = match signal {
        Signal::Traces => traces,
        Signal::Metrics => lookup(METRICS_FILE_ENV).map_or_else(
            || {
                let mut name = traces.into_os_string();
                name.push(".metrics");
                PathBuf::from(name)
            },
            PathBuf::from,
        ),
    };
    let max_bytes = number(lookup, FILE_MAX_BYTES_ENV, warnings).unwrap_or(DEFAULT_FILE_MAX_BYTES);
    Some(FileTarget { path, max_bytes })
}

/// The OTLP/HTTP collector of `signal`: `Ok(None)` when no endpoint is configured.
fn http_target(
    lookup: &dyn Fn(&str) -> Option<String>,
    signal: Signal,
    warnings: &mut Vec<String>,
) -> Result<Option<HttpTarget>, String> {
    let specific = lookup(signal.endpoint_var());
    let Some(endpoint) = specific.clone().or_else(|| lookup("OTEL_EXPORTER_OTLP_ENDPOINT")) else {
        return Ok(None);
    };
    let protocol = lookup(signal.protocol_var()).or_else(|| lookup("OTEL_EXPORTER_OTLP_PROTOCOL"));
    if let Some(protocol) = protocol.filter(|protocol| protocol.trim() != "http/protobuf") {
        return Err(format!(
            "the OTLP protocol `{}` is not supported; only `http/protobuf` is, so {signal:?} are not exported to {endpoint}",
            protocol.trim()
        ));
    }
    let uri: http::Uri = endpoint
        .trim()
        .parse()
        .map_err(|error| format!("the OTLP endpoint {endpoint:?} is not a URL: {error}"))?;
    if uri.scheme_str() != Some("http") {
        return Err(format!(
            "the OTLP endpoint {endpoint:?} is not an `http://` URL; this build has no TLS, so {signal:?} are not exported there"
        ));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| format!("the OTLP endpoint {endpoint:?} names no host"))?;
    let port = authority.port_u16().unwrap_or(80);
    let path = if specific.is_some() {
        match uri.path() {
            "" => "/".to_string(),
            path => path.to_string(),
        }
    } else {
        format!("{}/{}", uri.path().trim_end_matches('/'), signal.path())
    };
    let mut headers = lookup("OTEL_EXPORTER_OTLP_HEADERS")
        .map(|raw| key_values("OTEL_EXPORTER_OTLP_HEADERS", &raw, warnings))
        .unwrap_or_default();
    headers.extend(
        lookup(signal.headers_var())
            .map(|raw| key_values(signal.headers_var(), &raw, warnings))
            .unwrap_or_default(),
    );
    let timeout = millis(lookup, signal.timeout_var(), warnings)
        .or_else(|| millis(lookup, "OTEL_EXPORTER_OTLP_TIMEOUT", warnings))
        .unwrap_or(DEFAULT_TIMEOUT);
    Ok(Some(HttpTarget {
        connect: format!("{}:{port}", authority.host()),
        authority: authority.as_str().to_string(),
        path,
        headers,
        timeout,
    }))
}

#[cfg(test)]
#[path = "config_tests.rs"]
mod tests;
