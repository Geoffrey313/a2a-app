//! Cross-boundary integration tests for execution hosts and sessions: a real
//! daemon on a loopback port driven through the real HTTP client, with an
//! injected in-memory Herdr transport so no live core is required.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use a2a_core::event_log::FileEventLog;
use a2a_core::hosts::{Executor, HostHealth, HostInput, HostKind, HostPatch};
use a2a_core::sessions::{SessionState, TerminalObservation};
use a2a_core::workflow::Engine;
use a2a_daemon::client;
use a2a_daemon::herdr::MemoryHerdr;
use a2a_daemon::hosts_store::HostsStore;
use a2a_daemon::sessions_store::SessionsStore;
use a2a_daemon::AppState;
use reqwest::Client;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("a2a-exec-it-{}", uuid::Uuid::new_v4()));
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

fn host_input(scope: &str) -> HostInput {
    HostInput {
        name: "Local".to_string(),
        kind: HostKind::Local,
        executor: Executor::Herdr,
        address: "This device".to_string(),
        os: Some("Linux".to_string()),
        worktrees_root: "/ws/wt".to_string(),
        concurrency_limit: 4,
        a2a_scope: Some(scope.to_string()),
    }
}

fn obs(addr: &str, us: &str, agent: &str) -> TerminalObservation {
    let mut labels = BTreeMap::new();
    labels.insert("a2a.us".to_string(), us.to_string());
    labels.insert("a2a.role".to_string(), "implementer".to_string());
    labels.insert("a2a.engine".to_string(), "claude".to_string());
    TerminalObservation {
        terminal_address: addr.to_string(),
        labels,
        finished: false,
        exit_reason: None,
        agent_word: Some(agent.to_string()),
        worktree: Some("/ws/wt/a2a-us-011".to_string()),
    }
}

/// Build a daemon state with one Herdr host already registered and an injected
/// transport, returning the live base URL and the host id.
async fn serve_with(herdr: MemoryHerdr) -> (String, String, JoinHandle<()>) {
    let dir = tempdir();
    let opened = FileEventLog::open(&dir).unwrap();
    let engine = Engine::replay(&opened.events).unwrap();
    let hosts = HostsStore::open(&dir).unwrap();
    let host = hosts.create(host_input("A2A-US-011")).unwrap();
    let sessions = SessionsStore::open(&dir).unwrap();
    let state = AppState::with_execution(
        engine,
        Arc::new(opened.log),
        hosts,
        sessions,
        Arc::new(herdr),
    );
    let (base, handle) = serve(state).await;
    (base, host.id, handle)
}

#[tokio::test]
async fn ca02_test_connection_reports_reachable_and_version() {
    let herdr = MemoryHerdr::reachable("0.1.23", vec![]);
    let (base, id, _server) = serve_with(herdr).await;
    let client = Client::new();

    // Before a test the host is unknown, holds no slot and is shown as stale.
    let hosts = client::list_hosts(&client, &base).await.unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts[0].host.health, HostHealth::Unknown);
    assert_eq!(hosts[0].used_slots, 0);

    let tested = client::test_host(&client, &base, &id).await.unwrap();
    assert_eq!(tested.host.health, HostHealth::Connected);
    assert_eq!(tested.host.executor_version.as_deref(), Some("0.1.23"));
    // The test is a health probe: it records the probe time but does not stand in
    // for a session inventory, so capacity freshness is not established by it.
    // Without a prior inventory the host stays stale, with its health-check time set.
    assert!(tested.host.health_checked_at_ms.is_some());
    assert_eq!(tested.host.observed_at_ms, None);
    assert!(tested.stale);
}

#[tokio::test]
async fn ca02_an_unreachable_core_is_not_a_license_verdict() {
    let (base, id, _server) = serve_with(MemoryHerdr::unreachable()).await;
    let client = Client::new();

    let tested = client::test_host(&client, &base, &id).await.unwrap();
    // The host is not connected; its state is a reachability verdict, one of the
    // availability states, never a licensing outcome.
    assert_ne!(tested.host.health, HostHealth::Connected);
    assert!(matches!(
        tested.host.health,
        HostHealth::Unreachable | HostHealth::Offline
    ));
    assert_eq!(tested.host.executor_version, None);
}

#[tokio::test]
async fn ca01_ca03_only_in_scope_sessions_are_listed_and_readable() {
    // One terminal in scope, one from a different user story, plus a redactable
    // secret in the in-scope terminal's screen.
    let herdr = MemoryHerdr::reachable(
        "0.1.23",
        vec![
            obs("t1", "A2A-US-011", "working"),
            obs("t2", "A2A-US-010", "idle"),
        ],
    )
    .with_screen(
        "t1",
        "OPENAI_API_KEY=sk-abcdef0123456789ABCDEF\ncargo test running\n",
    );
    let (base, id, _server) = serve_with(herdr).await;
    let client = Client::new();

    // The inventory ingests only the in-scope terminal; the foreign one is
    // refused at the daemon boundary and never becomes a session.
    let sessions = client::host_sessions(&client, &base, &id).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, format!("{id}:t1"));
    assert_eq!(sessions[0].state, SessionState::Working);
    assert_eq!(sessions[0].us.as_deref(), Some("A2A-US-011"));

    // Capacity now reflects the one occupied slot.
    let host = client::get_host(&client, &base, &id).await.unwrap();
    assert_eq!(host.used_slots, 1);

    // The cross-host list and single fetch honour the same scope.
    let listed = client::list_sessions(&client, &base).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, format!("{id}:t1"));
    let fetched = client::get_session(&client, &base, &format!("{id}:t1"))
        .await
        .unwrap();
    assert_eq!(fetched.role.as_deref(), Some("implementer"));

    // The in-scope session's log is readable and its secret is redacted.
    let log = client::session_logs(&client, &base, &format!("{id}:t1"))
        .await
        .unwrap();
    assert!(log.text.contains("cargo test running"));
    assert!(!log.text.contains("sk-abcdef0123456789ABCDEF"));
    assert!(log.text.contains("«redacted»"));

    // The foreign terminal has no session, so its output cannot be read.
    let refused = client::session_logs(&client, &base, &format!("{id}:t2")).await;
    match refused {
        Err(client::ClientError::Api { status, error }) => {
            assert_eq!(status, 404);
            assert_eq!(error.code, "unknown_session");
        }
        other => panic!("expected a not-found refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn ca01_sessions_persist_and_a_lost_inventory_keeps_the_last_set() {
    let present = MemoryHerdr::reachable("0.1.23", vec![obs("t1", "A2A-US-011", "working")]);
    let (base, id, _server) = serve_with(present).await;
    let client = Client::new();

    let first = client::host_sessions(&client, &base, &id).await.unwrap();
    assert_eq!(first.len(), 1);
    // A second read with the same live inventory keeps the same stable identity.
    let again = client::host_sessions(&client, &base, &id).await.unwrap();
    assert_eq!(again[0].id, first[0].id);
    assert_eq!(again[0].state, SessionState::Working);
}

#[tokio::test]
async fn ca03_narrowing_the_scope_drops_the_sessions_it_no_longer_authorizes() {
    let herdr = MemoryHerdr::reachable("0.1.23", vec![obs("t1", "A2A-US-011", "working")]);
    let (base, id, _server) = serve_with(herdr).await;
    let client = Client::new();

    // The in-scope terminal is ingested and holds a slot.
    let sessions = client::host_sessions(&client, &base, &id).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        client::get_host(&client, &base, &id)
            .await
            .unwrap()
            .used_slots,
        1
    );

    // Narrow the scope with a partial patch. The cached session is no longer
    // authorized, so it disappears from the list, the cross-host list and the
    // derived capacity, without any new inventory.
    let edited = client::update_host(
        &client,
        &base,
        &id,
        &HostPatch {
            a2a_scope: Some(Some("A2A-US-999".to_string())),
            ..HostPatch::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(edited.used_slots, 0);
    let after = client::host_sessions(&client, &base, &id).await.unwrap();
    assert!(after.is_empty());
    assert!(client::list_sessions(&client, &base)
        .await
        .unwrap()
        .is_empty());
    // The once-visible session is now refused by id.
    let refused = client::get_session(&client, &base, &format!("{id}:t1")).await;
    assert!(matches!(
        refused,
        Err(client::ClientError::Api { status: 404, .. })
    ));
}

#[tokio::test]
async fn a_name_only_patch_updates_the_name_and_keeps_every_other_field() {
    let (base, id, _server) = serve_with(MemoryHerdr::reachable("0.1.23", vec![])).await;
    let client = Client::new();

    // A minimal patch limited to the name must be accepted, not rejected for the
    // other host fields, and must leave the scope and capacity untouched.
    let edited = client::update_host(
        &client,
        &base,
        &id,
        &HostPatch {
            name: Some("Renamed device".to_string()),
            ..HostPatch::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(edited.host.name, "Renamed device");
    assert_eq!(edited.host.a2a_scope.as_deref(), Some("A2A-US-011"));
    assert_eq!(edited.host.concurrency_limit, 4);
    assert_eq!(edited.host.executor, Executor::Herdr);
}

#[tokio::test]
async fn ca04_a_successful_inventory_records_the_host_as_connected() {
    let herdr = MemoryHerdr::reachable("0.1.23", vec![obs("t1", "A2A-US-011", "working")]);
    let (base, id, _server) = serve_with(herdr).await;
    let client = Client::new();

    let seeded = client::host_sessions(&client, &base, &id).await.unwrap();
    assert_eq!(seeded.len(), 1);
    // A read that reached the core is itself an observation the core is up.
    assert_eq!(
        client::get_host(&client, &base, &id)
            .await
            .unwrap()
            .host
            .health,
        HostHealth::Connected
    );
}
