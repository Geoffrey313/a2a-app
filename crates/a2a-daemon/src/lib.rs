//! A2A core daemon: typed configuration, service-owned state, the HTTP API and
//! the loopback client used by the desktop shell.

pub mod agents_store;
pub mod api;
pub mod canonical_run;
pub mod client;
pub mod config;
pub mod control_store;
pub mod dto;
pub mod flow_store;
pub mod herdr;
pub mod hosts_store;
pub mod preferences_store;
pub mod review_store;
pub mod sessions_store;
pub mod skills_store;
pub mod state;
pub mod templates_store;
pub mod tickets_store;

use std::net::SocketAddr;

use tokio::net::TcpListener;

pub use config::{DaemonConfig, DaemonConfigError};
pub use state::{startup, AppState};

/// Bind the API on `addr` and serve until the process is stopped.
pub async fn serve(state: AppState, addr: SocketAddr) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr).await?;
    axum::serve(listener, api::router(state)).await
}
