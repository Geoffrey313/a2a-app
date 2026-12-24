//! a2ad: local A2A Studio daemon. Bootstrap skeleton exposing a health endpoint.

use axum::{routing::get, Json, Router};
use serde::Serialize;
use std::net::SocketAddr;

#[derive(Serialize)]
struct Health {
    status: &'static str,
    app: &'static str,
    version: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        app: a2a_core::APP_NAME,
        version: a2a_core::version(),
    })
}

/// Build the HTTP router exposed by the daemon.
fn router() -> Router {
    Router::new().route("/health", get(health))
}

/// Parse a bind address and require a loopback interface. The port stays free
/// to change, including 0 in tests; a non-loopback address is rejected so the
/// daemon cannot be exposed on an external interface.
fn parse_loopback(raw: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = raw
        .parse()
        .map_err(|e| format!("invalid bind address '{raw}': {e}"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "bind address must be a loopback interface, got {}",
            addr.ip()
        ));
    }
    Ok(addr)
}

/// Resolve the daemon bind address from the environment, loopback only.
fn bind_addr() -> Result<SocketAddr, String> {
    let raw = std::env::var("A2AD_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".to_string());
    parse_loopback(&raw)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = bind_addr().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!(
        "{} daemon listening on http://{}",
        a2a_core::APP_NAME,
        listener.local_addr()?
    );
    axum::serve(listener, router()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn health_reports_ok_with_app_metadata() {
        let Json(body) = health().await;
        assert_eq!(body.status, "ok");
        assert_eq!(body.app, a2a_core::APP_NAME);
        assert_eq!(body.version, a2a_core::version());
    }

    #[test]
    fn parse_loopback_accepts_loopback_with_any_port() {
        assert!(parse_loopback("127.0.0.1:0").is_ok());
        assert!(parse_loopback("127.0.0.1:8787").is_ok());
    }

    #[test]
    fn parse_loopback_rejects_non_loopback() {
        assert!(parse_loopback("0.0.0.0:8787").is_err());
        assert!(parse_loopback("192.168.1.10:8787").is_err());
    }
}
