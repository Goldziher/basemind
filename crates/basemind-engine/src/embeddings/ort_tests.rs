use super::{
    DAEMON_ORT_THREADS, EmbedProcess, OnnxProvider, acceleration, bound_ort_memory, ort_intra_threads,
    resolve_embed_threads,
};

#[test]
fn provider_setting_maps_onto_xberg_acceleration() {
    use xberg::core::config::ExecutionProviderType as Provider;
    assert!(
        acceleration(OnnxProvider::Auto).is_none(),
        "auto defers to xberg's platform default"
    );
    for (setting, expected) in [
        (OnnxProvider::Cpu, Provider::Cpu),
        (OnnxProvider::CoreMl, Provider::CoreMl),
        (OnnxProvider::Cuda, Provider::Cuda),
        (OnnxProvider::TensorRt, Provider::TensorRt),
    ] {
        assert_eq!(acceleration(setting).expect("pinned provider").provider, expected);
    }
    assert_eq!(
        OnnxProvider::default(),
        OnnxProvider::Cpu,
        "the bounded-memory provider is the default"
    );
}

#[test]
fn bound_ort_memory_is_first_call_wins() {
    bound_ort_memory(2);
    // A second call with another value is a no-op (it must not clear live engine caches).
    bound_ort_memory(7);
}

#[test]
fn a_one_shot_scan_gives_ort_the_cores_the_embed_pool_leaves() {
    use EmbedProcess::OneShotScan;
    // W = max(2, cores / 4) callers plus n - 1 spawned ORT threads add up to the core count.
    assert_eq!(ort_intra_threads(OneShotScan, 0, 4), 3);
    assert_eq!(ort_intra_threads(OneShotScan, 0, 10), 9);
    assert_eq!(ort_intra_threads(OneShotScan, 0, 16), 13);
    assert_eq!(ort_intra_threads(OneShotScan, 0, 2), 1);
    assert_eq!(ort_intra_threads(OneShotScan, 0, 1), 1);
    assert_eq!(ort_intra_threads(OneShotScan, 0, 0), 1);
}

#[test]
fn the_daemon_keeps_its_fixed_ort_budget_whatever_is_configured() {
    assert_eq!(ort_intra_threads(EmbedProcess::Daemon, 0, 16), DAEMON_ORT_THREADS);
    assert_eq!(ort_intra_threads(EmbedProcess::Daemon, 12, 16), DAEMON_ORT_THREADS);
}

#[test]
fn an_interactive_process_keeps_the_embed_pool_width() {
    assert_eq!(ort_intra_threads(EmbedProcess::Interactive, 0, 16), 4);
    assert_eq!(ort_intra_threads(EmbedProcess::Interactive, 0, 4), 2);
    assert_eq!(
        ort_intra_threads(EmbedProcess::Interactive, 0, rayon::current_num_threads()),
        resolve_embed_threads(0)
    );
}

#[test]
fn an_explicit_embed_thread_setting_wins_outside_the_daemon() {
    assert_eq!(ort_intra_threads(EmbedProcess::OneShotScan, 3, 16), 3);
    assert_eq!(ort_intra_threads(EmbedProcess::Interactive, 6, 4), 6);
}
