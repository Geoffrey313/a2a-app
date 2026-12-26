//! Cross-boundary integration tests for the specification API: resolve with a
//! bounded preview, typed error codes, and attach/read under a session.

use std::path::{Path, PathBuf};

use a2a_daemon::client::{self, ClientError};
use a2a_daemon::config::DaemonConfig;
use a2a_daemon::{startup, AppState};
use reqwest::Client;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("a2a-spec-api-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn serve(state: AppState) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, a2a_daemon::api::router(state))
            .await
            .unwrap();
    });
    (format!("http://{addr}"), handle)
}

fn state_in(dir: &Path) -> AppState {
    let config = DaemonConfig {
        addr: "127.0.0.1:0".parse().unwrap(),
        data_dir: dir.to_path_buf(),
        allowed_root: None,
        worktrees_root: None,
    };
    startup(&config).unwrap()
}

fn expect_api_error(err: ClientError) -> (u16, String) {
    match err {
        ClientError::Api { status, error } => (status, error.code),
        other => panic!("expected an API error, got {other:?}"),
    }
}

#[tokio::test]
async fn ca01_resolve_returns_a_bounded_preview() {
    let dir = tempdir();
    let spec = dir.join("spec.md");
    std::fs::write(&spec, b"# Local Spec\n\nFirst line.\nSecond line.\n").unwrap();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let resolved = client::resolve_spec(&client, &base, spec.to_str().unwrap())
        .await
        .unwrap();

    assert_eq!(resolved.title, "Local Spec");
    assert_eq!(resolved.source, spec.to_string_lossy());
    assert_eq!(resolved.preview.title, "Local Spec");
    assert!(resolved.preview.excerpt.contains("First line."));
    assert!(!resolved.preview.truncated);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn ca02_missing_source_is_404_spec_not_found() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let err = client::resolve_spec(&client, &base, dir.join("absent.md").to_str().unwrap())
        .await
        .unwrap_err();

    assert_eq!(expect_api_error(err), (404, "spec_not_found".to_string()));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn ca02_non_markdown_is_422_not_markdown() {
    let dir = tempdir();
    let other = dir.join("spec.txt");
    std::fs::write(&other, b"# not markdown by extension\n").unwrap();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let err = client::resolve_spec(&client, &base, other.to_str().unwrap())
        .await
        .unwrap_err();

    assert_eq!(expect_api_error(err), (422, "not_markdown".to_string()));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn attach_under_session_then_read_back() {
    let dir = tempdir();
    let spec = dir.join("spec.md");
    std::fs::write(&spec, b"# Attached Spec\n").unwrap();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    assert!(client::get_attached_spec(&client, &base)
        .await
        .unwrap()
        .attached
        .is_none());

    let handshake = client::open_session(&client, &base).await.unwrap();
    let attached = client::attach_spec(
        &client,
        &base,
        &handshake.session_id,
        spec.to_str().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(attached.title, "Attached Spec");

    let view = client::get_attached_spec(&client, &base).await.unwrap();
    assert_eq!(view.attached.unwrap().source, spec.to_string_lossy());
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn attach_without_session_is_400_missing_session() {
    let dir = tempdir();
    let spec = dir.join("spec.md");
    std::fs::write(&spec, b"# Spec\n").unwrap();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let resp = client
        .post(format!("{base}/api/v1/spec/attach"))
        .json(&serde_json::json!({ "source": spec.to_string_lossy() }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status().as_u16(), 400);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["code"], "missing_session");
    std::fs::remove_dir_all(&dir).ok();
}
