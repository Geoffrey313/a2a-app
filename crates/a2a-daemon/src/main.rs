//! a2ad: local A2A Studio daemon. Bootstrap skeleton exposing a health endpoint.

use axum::{routing::get, Json, Router};
use serde::Serialize;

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

/// Address the daemon binds to. Loopback only, overridable at the startup boundary.
fn bind_addr() -> String {
    std::env::var("A2AD_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".to_string())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind(bind_addr()).await?;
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
}
