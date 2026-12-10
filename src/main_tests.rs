#[cfg(test)]
mod log_directive_tests {
    use crate::{Verbosity, default_log_directive};
    use tracing::Level;
    use tracing_subscriber::{EnvFilter, layer::SubscriberExt};

    fn enabled_by_default() -> [bool; 9] {
        let subscriber = tracing_subscriber::registry().with(EnvFilter::new(default_log_directive(Verbosity::Default)));
        tracing::subscriber::with_default(subscriber, || {
            [
                tracing::enabled!(target: "basemind::comms::daemon", Level::INFO),
                tracing::enabled!(target: "lance::dataset_events", Level::INFO),
                tracing::enabled!(target: "lancedb::table", Level::INFO),
                tracing::enabled!(target: "rmcp::service", Level::INFO),
                tracing::enabled!(target: "lance::dataset::scanner", Level::WARN),
                tracing::enabled!(target: "rmcp::service", Level::WARN),
                tracing::enabled!(target: "lsm_tree::tree", Level::INFO),
                tracing::enabled!(target: "fjall::db", Level::INFO),
                tracing::enabled!(target: "fjall::db", Level::WARN),
            ]
        })
    }

    #[test]
    fn default_verbosity_keeps_basemind_info_and_dependency_warnings_only() {
        assert_eq!(
            enabled_by_default(),
            [true, false, false, false, true, true, false, false, true]
        );
    }
}

#[cfg(test)]
mod serve_args_tests {
    use clap::Parser as _;

    use crate::Cli;

    #[test]
    fn agents_policy_needs_lead() {
        let without = Cli::try_parse_from(["basemind", "serve", "--agents-policy", "/tmp/agents.toml"]);
        assert_eq!(
            without.unwrap_err().kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert!(Cli::try_parse_from(["basemind", "serve", "--lead", "--agents-policy", "/tmp/agents.toml"]).is_ok());
    }
}

#[cfg(test)]
mod allocator_tests {
    /// The binary's heap is mimalloc's in every shipped feature set, and the system allocator's in
    /// the leak-check build: these tests link the binary's own `#[global_allocator]`.
    #[test]
    fn installs_mimalloc_unless_built_for_leak_checking() {
        let block = Box::new([7u8; 64]);
        assert_eq!(
            basemind::allocator::owned_by_mimalloc(block.as_ptr()),
            !cfg!(feature = "system-allocator")
        );
    }
}
