//! The supervisor's deadline, against a child that neither answers nor honors `stop`.

use super::*;

/// A child that neither answers nor honors `stop`, the case a scoped join used to hang on.
struct Deaf;

impl Sidecar for Deaf {
    fn describe(&self) -> Result<basemind_component_protocol::Describe, HostError> {
        Err(HostError::Refused("no description".to_owned()))
    }

    fn invoke(&self, _header: &[u8], _body: &[u8]) -> Result<Vec<u8>, HostError> {
        thread::sleep(Duration::from_secs(2));
        Ok(Vec::new())
    }

    fn restart_count(&self) -> u32 {
        0
    }

    fn rss_mb(&self) -> Option<u64> {
        None
    }

    fn stop(&self) {}
}

/// The deadline is the caller's, even when the kill does not land: a scoped worker join would
/// block the resolve pass until the child gave up.
#[test]
fn a_deadline_is_kept_when_the_kill_does_not_reach_the_child() {
    let started = Instant::now();
    let result = call_timed(
        Arc::new(Deaf),
        Vec::new(),
        Vec::new(),
        "slow",
        Duration::from_millis(50),
    );
    assert!(matches!(result, Err(HostError::Timeout { .. })), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(1), "returned at the deadline");
}
