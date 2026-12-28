//! Shared application metadata for A2A Studio.

pub mod agents;
pub mod bounded_read;
pub mod config;
pub mod event_log;
pub mod flow_launch;
pub mod hosts;
pub mod multi_audit;
pub mod onboarding;
pub mod preferences;
pub mod projects;
pub mod review_cycle;
pub mod sessions;
pub mod skills;
pub mod spec;
pub mod storage;
pub mod templates;
pub mod tickets;
pub mod workflow;

/// Display name of the application, used by the CLI and the daemon.
pub const APP_NAME: &str = "A2A Studio";

/// Return the package version resolved at build time.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_name_is_the_product_name() {
        assert_eq!(APP_NAME, "A2A Studio");
    }

    #[test]
    fn version_is_not_empty() {
        assert!(!version().is_empty());
    }
}
