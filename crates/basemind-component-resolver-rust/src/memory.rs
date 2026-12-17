//! The helper's own resident-set reading, which the session compares with the `[components.limits]
//! memory_mb` ceiling.
//!
//! The host's watchdog reads a helper's resident set between calls, so a workspace load that
//! allocates several gigabytes inside one call is invisible to it until the load has finished. The
//! session therefore reads its own resident set while it loads, and gives the load up when the
//! ceiling is passed (ADR-0063, #842).

/// A reading of this process's resident set in MiB; `None` when the platform offers none.
pub type Reader = fn() -> Option<u64>;

/// The resident set of this process in MiB, read through `ps`, or `None` where `ps` is missing or
/// answers something else. An unmeasurable helper is never given up: the reading is advisory and
/// the host's own watchdog still applies.
#[must_use]
pub fn resident_mb() -> Option<u64> {
    #[cfg(unix)]
    {
        let output = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        output.status.success().then_some(())?;
        parse_kib(&String::from_utf8_lossy(&output.stdout))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// `ps -o rss=`'s kibibytes as whole MiB.
#[cfg(any(unix, test))]
fn parse_kib(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok().map(|kib| kib / 1024)
}

/// How far over `limit_mb` the reading `used_mb` is, as the message the host shows beside the
/// component's name; `None` while it is within the ceiling.
#[must_use]
pub fn exceeded(used_mb: Option<u64>, limit_mb: Option<u64>) -> Option<String> {
    let (used, limit) = (used_mb?, limit_mb?);
    (used > limit).then(|| {
        format!(
            "memory: the helper's resident set reached {used} MiB, over its {limit} MiB ceiling; \
             raise `memory_mb` under `[components.limits]` in basemind.toml to let it run"
        )
    })
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
