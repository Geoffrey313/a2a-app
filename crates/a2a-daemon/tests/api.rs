//! Cross-boundary integration tests: a real daemon on a loopback port driven
//! through the real HTTP client, with ephemeral ports and temp directories.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use a2a_core::event_log::{EventStore, FileEventLog};
use a2a_core::workflow::{Command, Engine, Event, FlowState};
use a2a_daemon::config::DaemonConfig;
use a2a_daemon::{client, startup, AppState};
use reqwest::Client;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("a2a-daemon-it-{}", uuid::Uuid::new_v4()));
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
    };
    startup(&config).unwrap()
}

#[tokio::test]
async fn ca01_round_trip_across_the_loopback_boundary() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let handshake = client::open_session(&client, &base).await.unwrap();
    assert_eq!(handshake.state, FlowState::Idle);
    assert_eq!(handshake.cursor, 0);

    let event = client::send_command(&client, &base, &handshake.session_id, Command::Start)
        .await
        .unwrap();
    assert_eq!(event.seq, 1);
    assert_eq!(event.state, FlowState::Running);

    let view = client::get_state(&client, &base).await.unwrap();
    assert_eq!(view.state, FlowState::Running);
    assert_eq!(view.cursor, 1);

    let since = client::events_since(&client, &base, 0).await.unwrap();
    assert_eq!(since.len(), 1);
    assert_eq!(since[0].seq, 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn ca04_invalid_transition_is_409_and_leaves_state_intact() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();
    let handshake = client::open_session(&client, &base).await.unwrap();

    let err = client::send_command(&client, &base, &handshake.session_id, Command::Pause)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 409);
            assert_eq!(error.code, "invalid_transition");
        }
        other => panic!("expected an API error, got {other}"),
    }
    let view = client::get_state(&client, &base).await.unwrap();
    assert_eq!(view.state, FlowState::Idle);
    assert_eq!(view.cursor, 0);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn ca04_unknown_command_is_422() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();
    let handshake = client::open_session(&client, &base).await.unwrap();

    let resp = client
        .post(format!("{base}/api/v1/commands"))
        .header("x-a2a-session", &handshake.session_id)
        .json(&serde_json::json!({ "command": "explode" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 422);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn ca02_state_is_restored_after_restart() {
    let dir = tempdir();
    let (base, server) = serve(state_in(&dir)).await;
    let client = Client::new();
    let handshake = client::open_session(&client, &base).await.unwrap();
    client::send_command(&client, &base, &handshake.session_id, Command::Start)
        .await
        .unwrap();
    client::send_command(&client, &base, &handshake.session_id, Command::Pause)
        .await
        .unwrap();
    server.abort();

    // A fresh process over the same data directory restores the history.
    let (base2, _server2) = serve(state_in(&dir)).await;
    let view = client::get_state(&client, &base2).await.unwrap();
    assert_eq!(view.state, FlowState::Paused);
    assert_eq!(view.cursor, 2);
    std::fs::remove_dir_all(&dir).ok();
}

/// A store that fails its first append, then delegates to a real journal.
struct FailFirstStore {
    inner: FileEventLog,
    fail_next: AtomicBool,
}

impl EventStore for FailFirstStore {
    fn append(&self, event: &Event) -> io::Result<()> {
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(io::Error::other("injected persist failure"));
        }
        self.inner.append(event)
    }
    fn load(&self) -> io::Result<Vec<Event>> {
        self.inner.load()
    }
}

#[tokio::test]
async fn p005_03_failed_persist_is_503_and_next_command_succeeds() {
    let dir = tempdir();
    let store = FailFirstStore {
        inner: FileEventLog::open(&dir).unwrap().log,
        fail_next: AtomicBool::new(true),
    };
    let state = AppState::new(Engine::new(), Arc::new(store));
    let (base, _server) = serve(state).await;
    let client = Client::new();
    let handshake = client::open_session(&client, &base).await.unwrap();

    let err = client::send_command(&client, &base, &handshake.session_id, Command::Start)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 503);
            assert_eq!(error.code, "persist_failed");
        }
        other => panic!("expected a 503 API error, got {other}"),
    }
    // The failed persist left state untouched.
    let view = client::get_state(&client, &base).await.unwrap();
    assert_eq!(view.state, FlowState::Idle);
    assert_eq!(view.cursor, 0);

    // The next command, in the same process, commits cleanly.
    let event = client::send_command(&client, &base, &handshake.session_id, Command::Start)
        .await
        .unwrap();
    assert_eq!(event.seq, 1);
    assert_eq!(event.state, FlowState::Running);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn p005_04_event_produced_during_subscribe_is_delivered_once() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();
    let handshake = client::open_session(&client, &base).await.unwrap();

    let reader_base = base.clone();
    let reader = tokio::spawn(async move {
        let c = Client::new();
        client::read_events(&c, &reader_base, 0, 1, Duration::from_secs(3)).await
    });
    // Let the subscription attach, then produce an event.
    tokio::time::sleep(Duration::from_millis(100)).await;
    client::send_command(&client, &base, &handshake.session_id, Command::Start)
        .await
        .unwrap();

    let received = reader.await.unwrap().unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].seq, 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn p005_04_reconnect_from_cursor_delivers_only_newer_events() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();
    let handshake = client::open_session(&client, &base).await.unwrap();
    client::send_command(&client, &base, &handshake.session_id, Command::Start)
        .await
        .unwrap();
    client::send_command(&client, &base, &handshake.session_id, Command::Pause)
        .await
        .unwrap();

    // Reopening from cursor 1 replays only seq 2, with no duplicate of seq 1.
    let received = client::read_events(&client, &base, 1, 1, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].seq, 2);
    assert_eq!(received[0].state, FlowState::Paused);

    let since = client::events_since(&client, &base, 1).await.unwrap();
    assert_eq!(since.len(), 1);
    assert_eq!(since[0].seq, 2);
    std::fs::remove_dir_all(&dir).ok();
}
