use std::collections::HashMap;

use super::*;

fn settings(vars: &[(&str, &str)]) -> Settings {
    let vars: HashMap<String, String> = vars.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    Settings::from_lookup(&|name| vars.get(name).cloned())
}

#[test]
fn nothing_is_exported_without_an_endpoint_or_a_file() {
    let settings = settings(&[]);
    assert!(!settings.is_active());
    assert!(settings.warnings.is_empty(), "{:?}", settings.warnings);
}

#[test]
fn a_generic_endpoint_gets_the_signal_path() {
    let settings = settings(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318")]);
    let [Sink::Http(traces)] = settings.traces.as_slice() else {
        panic!("one http sink: {:?}", settings.traces);
    };
    assert_eq!(traces.connect, "127.0.0.1:4318");
    assert_eq!(traces.path, "/v1/traces");
    let [Sink::Http(metrics)] = settings.metrics.as_slice() else {
        panic!("one http sink: {:?}", settings.metrics);
    };
    assert_eq!(metrics.path, "/v1/metrics");
}

#[test]
fn a_signal_endpoint_is_used_as_given() {
    let settings = settings(&[("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", "http://collector:9/custom")]);
    let [Sink::Http(traces)] = settings.traces.as_slice() else {
        panic!("one http sink: {:?}", settings.traces);
    };
    assert_eq!(traces.path, "/custom");
    assert_eq!(traces.connect, "collector:9");
    assert!(settings.metrics.is_empty());
}

#[test]
fn an_https_endpoint_and_a_grpc_protocol_are_refused_with_a_warning() {
    let https = settings(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector:4318")]);
    assert!(!https.is_active());
    assert!(https.warnings.iter().any(|w| w.contains("TLS")), "{:?}", https.warnings);
    let grpc = settings(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4317"),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
    ]);
    assert!(!grpc.is_active());
    assert!(grpc.warnings.iter().any(|w| w.contains("grpc")), "{:?}", grpc.warnings);
}

#[test]
fn the_none_exporter_turns_a_signal_off() {
    let settings = settings(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4318"),
        ("OTEL_TRACES_EXPORTER", "none"),
    ]);
    assert!(settings.traces.is_empty());
    assert_eq!(settings.metrics.len(), 1);
}

#[test]
fn a_disabled_sdk_exports_nothing() {
    let settings = settings(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4318"),
        ("OTEL_SDK_DISABLED", "true"),
    ]);
    assert!(!settings.is_active());
}

#[test]
fn the_file_exporter_needs_its_path_variable() {
    let without = settings(&[("OTEL_TRACES_EXPORTER", "file")]);
    assert!(without.traces.is_empty());
    assert!(without.warnings.iter().any(|w| w.contains("BASEMIND_OTEL_FILE")));
    let with = settings(&[
        ("OTEL_TRACES_EXPORTER", "file"),
        ("OTEL_METRICS_EXPORTER", "file"),
        ("BASEMIND_OTEL_FILE", "/tmp/out.jsonl"),
        ("BASEMIND_OTEL_FILE_MAX_BYTES", "1000"),
    ]);
    assert_eq!(
        with.traces,
        [Sink::File(FileTarget {
            path: PathBuf::from("/tmp/out.jsonl"),
            max_bytes: 1000
        })]
    );
    assert_eq!(
        with.metrics,
        [Sink::File(FileTarget {
            path: PathBuf::from("/tmp/out.jsonl.metrics"),
            max_bytes: 1000
        })]
    );
}

#[test]
fn headers_are_percent_decoded_and_malformed_pairs_skipped() {
    let settings = settings(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4318"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=Bearer%20abc,broken"),
    ]);
    let [Sink::Http(traces)] = settings.traces.as_slice() else {
        panic!("one http sink");
    };
    assert_eq!(
        traces.headers,
        [("authorization".to_string(), "Bearer abc".to_string())]
    );
    assert!(
        settings
            .warnings
            .iter()
            .any(|w| w.contains("OTEL_EXPORTER_OTLP_HEADERS"))
    );
}

#[test]
fn the_service_name_variable_wins_over_the_resource_attributes() {
    let settings = settings(&[
        ("OTEL_SERVICE_NAME", "from-variable"),
        ("OTEL_RESOURCE_ATTRIBUTES", "service.name=from-attributes,team=a"),
    ]);
    let names: Vec<&str> = settings
        .resource
        .iter()
        .filter(|(key, _)| key == "service.name")
        .map(|(_, value)| value.as_str())
        .collect();
    assert_eq!(names, ["from-variable"]);
    assert!(settings.resource.contains(&("team".to_string(), "a".to_string())));
}

#[test]
fn the_service_name_defaults_to_basemind() {
    let settings = settings(&[]);
    assert_eq!(
        settings.resource[0],
        ("service.name".to_string(), "basemind".to_string())
    );
}

#[test]
fn samplers_parse_and_decide() {
    let mut warnings = Vec::new();
    let trace = [0u8; 16];
    assert!(Sampler::parse("always_on", None, &mut warnings).decide(&trace, Some(false)));
    assert!(!Sampler::parse("always_off", None, &mut warnings).decide(&trace, Some(true)));
    let parent_based = Sampler::default();
    assert!(!parent_based.decide(&trace, Some(false)));
    assert!(parent_based.decide(&trace, None));
    let half = Sampler::parse("traceidratio", Some("0.5"), &mut warnings);
    let mut high = [0u8; 16];
    high[8] = 0x7f;
    assert!(half.decide(&trace, None));
    assert!(!half.decide(&high, None));
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn an_unknown_sampler_warns_and_falls_back() {
    let mut warnings = Vec::new();
    assert_eq!(Sampler::parse("jaeger_remote", None, &mut warnings), Sampler::default());
    assert_eq!(warnings.len(), 1);
}

#[test]
fn the_file_path_alone_selects_the_file_exporter() {
    let settings = settings(&[("BASEMIND_OTEL_FILE", "/tmp/out.jsonl")]);
    assert_eq!(
        settings.traces,
        [Sink::File(FileTarget {
            path: PathBuf::from("/tmp/out.jsonl"),
            max_bytes: DEFAULT_FILE_MAX_BYTES
        })]
    );
    assert_eq!(settings.metrics.len(), 1);
    assert!(settings.warnings.is_empty());
    assert!(settings.is_active());
}

#[test]
fn a_file_path_with_an_exporter_list_lacking_file_warns() {
    let settings = settings(&[
        ("BASEMIND_OTEL_FILE", "/tmp/out.jsonl"),
        ("OTEL_TRACES_EXPORTER", "otlp"),
    ]);
    assert!(settings.traces.is_empty());
    assert!(
        settings
            .warnings
            .iter()
            .any(|w| w.contains("BASEMIND_OTEL_FILE is set but OTEL_TRACES_EXPORTER does not list `file`"))
    );
    assert_eq!(settings.metrics.len(), 1);
}

#[test]
fn the_none_exporter_does_not_warn_about_a_file_path() {
    let settings = settings(&[
        ("BASEMIND_OTEL_FILE", "/tmp/out.jsonl"),
        ("OTEL_TRACES_EXPORTER", "none"),
    ]);
    assert!(settings.traces.is_empty());
    assert!(settings.warnings.is_empty());
}
