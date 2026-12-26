//! Cross-boundary integration tests: a real daemon on a loopback port driven
//! through the real HTTP client, with ephemeral ports and temp directories.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use a2a_core::event_log::{EventStore, FileEventLog};
use a2a_core::projects::{HostPolicy, ProjectRegistry, ProjectStore};
use a2a_core::workflow::{Command, Engine, Event, FlowState};
use a2a_daemon::api::EVENTS_PAGE_LIMIT;
use a2a_daemon::config::DaemonConfig;
use a2a_daemon::{client, startup, AppState};
use reqwest::Client;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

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
        allowed_root: None,
        worktrees_root: None,
    };
    startup(&config).unwrap()
}

/// A project registry for the direct-construction tests that only exercise the
/// flow endpoints; no host root is configured, so project mutations are refused.
fn projects_in(dir: &Path) -> ProjectRegistry {
    ProjectRegistry::load(ProjectStore::new(dir), HostPolicy::default()).unwrap()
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
    // The rejection keeps the typed error contract, not a plain-text body.
    let body: a2a_daemon::dto::ApiError = resp.json().await.unwrap();
    assert_eq!(body.code, "unknown_command");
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
    // Stop the first daemon and wait for it to drop, releasing the journal lock.
    server.abort();
    let _ = server.await;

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
    fn load_from(&self, after_seq: u64, limit: usize) -> io::Result<Vec<Event>> {
        self.inner.load_from(after_seq, limit)
    }
}

/// A store whose reads can be made to fail, to exercise read-failure handling.
struct FlakyReadStore {
    inner: FileEventLog,
    fail_reads: AtomicBool,
}

impl EventStore for FlakyReadStore {
    fn append(&self, event: &Event) -> io::Result<()> {
        self.inner.append(event)
    }
    fn load(&self) -> io::Result<Vec<Event>> {
        if self.fail_reads.load(Ordering::SeqCst) {
            return Err(io::Error::other("injected read failure"));
        }
        self.inner.load()
    }
    fn load_from(&self, after_seq: u64, limit: usize) -> io::Result<Vec<Event>> {
        if self.fail_reads.load(Ordering::SeqCst) {
            return Err(io::Error::other("injected read failure"));
        }
        self.inner.load_from(after_seq, limit)
    }
}

#[tokio::test]
async fn c005_01_a_second_daemon_on_the_same_directory_is_refused() {
    let dir = tempdir();
    let _first = state_in(&dir); // holds the exclusive journal lock
    let config = DaemonConfig {
        addr: "127.0.0.1:0".parse().unwrap(),
        data_dir: dir.clone(),
        allowed_root: None,
        worktrees_root: None,
    };
    assert!(
        startup(&config).is_err(),
        "a second daemon on the same journal must be refused"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn c005_03_sse_read_failure_does_not_skip_a_confirmed_event() {
    let dir = tempdir();
    let store = Arc::new(FlakyReadStore {
        inner: FileEventLog::open(&dir).unwrap().log,
        fail_reads: AtomicBool::new(false),
    });
    let state = AppState::new_with_projects(Engine::new(), store.clone(), projects_in(&dir));
    let (base, _server) = serve(state).await;
    let client = Client::new();
    let handshake = client::open_session(&client, &base).await.unwrap();
    client::send_command(&client, &base, &handshake.session_id, Command::Start)
        .await
        .unwrap(); // seq 1 confirmed

    // While the journal is unreadable, the stream must not return a 200 that
    // skips the confirmed event.
    store.fail_reads.store(true, Ordering::SeqCst);
    let resp = client
        .get(format!("{base}/api/v1/events?cursor=0"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 500);

    // Once readable again, the first event delivered from cursor 0 is seq 1.
    store.fail_reads.store(false, Ordering::SeqCst);
    let received = client::read_events(&client, &base, 0, 1, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(received[0].seq, 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn c005_05_events_since_is_bounded_and_pages_contiguously() {
    let dir = tempdir();
    let state = state_in(&dir);
    let handshake = state.open_session();
    let session = Uuid::parse_str(&handshake.session_id).unwrap();
    state.submit(session, Command::Start).unwrap();
    // Cycle pause/resume to produce more events than one page holds.
    for _ in 0..EVENTS_PAGE_LIMIT {
        state.submit(session, Command::Pause).unwrap();
        state.submit(session, Command::Resume).unwrap();
    }

    let first = state.events_since(0, EVENTS_PAGE_LIMIT).unwrap();
    assert_eq!(first.len(), EVENTS_PAGE_LIMIT, "page must be bounded");
    assert_eq!(first.first().unwrap().seq, 1);

    // Paging to the end stays contiguous with no gap or overlap.
    let mut cursor = first.last().unwrap().seq;
    let mut total = first.len() as u64;
    loop {
        let page = state.events_since(cursor, EVENTS_PAGE_LIMIT).unwrap();
        if page.is_empty() {
            break;
        }
        assert_eq!(page.first().unwrap().seq, cursor + 1);
        cursor = page.last().unwrap().seq;
        total += page.len() as u64;
    }
    assert_eq!(
        total, cursor,
        "every event seen exactly once up to the last seq"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn p005_03_failed_persist_is_503_and_next_command_succeeds() {
    let dir = tempdir();
    let store = FailFirstStore {
        inner: FileEventLog::open(&dir).unwrap().log,
        fail_next: AtomicBool::new(true),
    };
    let state = AppState::new_with_projects(Engine::new(), Arc::new(store), projects_in(&dir));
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

/// A true relay reconnection: the fake daemon streams the events newer than the
/// requested cursor and then ends the stream, as a dropped connection would.
/// `follow_events` must reopen from the last delivered seq and resume without a
/// gap or a duplicate.
#[tokio::test]
async fn c005_follow_events_reconnects_from_cursor_after_a_stream_cut() {
    use axum::extract::{Query, State};
    use axum::response::sse::{Event as SseEvent, Sse};
    use axum::routing::get;
    use std::collections::HashMap;
    use std::convert::Infallible;
    use std::sync::Mutex;

    async fn stream_events(
        State(log): State<Arc<Mutex<Vec<Event>>>>,
        Query(params): Query<HashMap<String, String>>,
    ) -> Sse<impl futures_util::Stream<Item = Result<SseEvent, Infallible>>> {
        let cursor: u64 = params
            .get("cursor")
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let newer: Vec<Event> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.seq > cursor)
            .cloned()
            .collect();
        // The stream completes after the current batch, closing the connection.
        let body = futures_util::stream::iter(
            newer
                .into_iter()
                .map(|e| Ok(SseEvent::default().data(serde_json::to_string(&e).unwrap()))),
        );
        Sse::new(body)
    }

    // Two confirmed events to hand out across two connections.
    let mut engine = Engine::new();
    let e1 = engine.prepare(Command::Start, 0).unwrap();
    engine.commit(&e1).unwrap();
    let e2 = engine.prepare(Command::Pause, 1).unwrap();
    engine.commit(&e2).unwrap();
    assert_eq!((e1.seq, e2.seq), (1, 2));

    let log: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(vec![e1]));
    let app = axum::Router::new()
        .route("/api/v1/events", get(stream_events))
        .with_state(log.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let base = format!("http://{addr}");

    let seen: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_cl = seen.clone();
    let client = Client::new();
    let follow = tokio::spawn(async move {
        client::follow_events(&client, &base, 0, move |event| {
            seen_cl.lock().unwrap().push(event.seq);
        })
        .await;
    });

    // First connection delivers seq 1, then ends.
    wait_until(Duration::from_secs(3), || seen.lock().unwrap().contains(&1)).await;
    // A new event appears; the reconnection from the cursor delivers it.
    log.lock().unwrap().push(e2);
    wait_until(Duration::from_secs(3), || seen.lock().unwrap().contains(&2)).await;

    assert_eq!(*seen.lock().unwrap(), vec![1, 2], "no gap and no duplicate");
    follow.abort();
}

/// Poll `pred` until it holds or the budget elapses, then panic.
async fn wait_until(budget: Duration, pred: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + budget;
    while std::time::Instant::now() < deadline {
        if pred() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("condition not met within {budget:?}");
}

// --- Agent engines, model profiles, test and role assignment ---

use a2a_core::agents::{EngineKind, ProfileTestStatus, ReasoningEffort, Role, RoleAssignments};
use a2a_daemon::agents_store::{AgentsStore, ProfileInput};

fn profile_input(name: &str, engine: EngineKind, secret: Option<&str>) -> ProfileInput {
    ProfileInput {
        name: name.to_string(),
        engine,
        model: "example-model".to_string(),
        reasoning_effort: Some(ReasoningEffort::High),
        secret_env: secret.map(str::to_string),
    }
}

#[tokio::test]
async fn profiles_round_trip_without_leaking_a_secret_value() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    // The engine catalog lists the three engines.
    let kinds: Vec<_> = client::list_engine_types(&client, &base)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.engine)
        .collect();
    assert_eq!(
        kinds,
        vec![EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
    );

    let created = client::create_engine(
        &client,
        &base,
        &profile_input(
            "My Claude",
            EngineKind::Claude,
            Some("A2A_TEST_ABSENT_SECRET_ENV"),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        created.profile.secret_env.as_deref(),
        Some("A2A_TEST_ABSENT_SECRET_ENV")
    );
    assert!(
        !created.secret_present,
        "unset variable reads as not present"
    );

    // The raw response carries the variable name and a presence flag, never a value.
    let raw = client
        .get(format!("{base}/api/v1/engines"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(raw.contains("\"secret_env\":\"A2A_TEST_ABSENT_SECRET_ENV\""));
    assert!(raw.contains("\"secret_present\":false"));

    let renamed = client::update_engine(
        &client,
        &base,
        &created.profile.id,
        &profile_input("Renamed", EngineKind::Codex, None),
    )
    .await
    .unwrap();
    assert_eq!(renamed.profile.id, created.profile.id);
    assert_eq!(renamed.profile.name, "Renamed");
    assert_eq!(renamed.profile.engine, EngineKind::Codex);

    // Updating a missing profile is a typed 404.
    let err = client::update_engine(
        &client,
        &base,
        "no-such-id",
        &profile_input("x", EngineKind::Qwen, None),
    )
    .await
    .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 404);
            assert_eq!(error.code, "unknown_engine");
        }
        other => panic!("expected a typed 404, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn unavailable_is_distinct_from_license_error() {
    let dir = tempdir();
    // Only Codex is available on this host snapshot.
    let agents = AgentsStore::in_memory([EngineKind::Codex].into_iter().collect());
    let store = Arc::new(FileEventLog::open(&dir).unwrap().log);
    let state = AppState::new_with_agents(Engine::new(), store, agents);
    let (base, _server) = serve(state).await;
    let client = Client::new();

    let claude = client::create_engine(
        &client,
        &base,
        &profile_input("c", EngineKind::Claude, None),
    )
    .await
    .unwrap();
    let codex = client::create_engine(&client, &base, &profile_input("x", EngineKind::Codex, None))
        .await
        .unwrap();

    // Claude is not available -> unavailable (not a license problem).
    let unavailable = client::test_engine(&client, &base, &claude.profile.id, false)
        .await
        .unwrap();
    assert_eq!(unavailable.status, ProfileTestStatus::Unavailable);

    // Codex is available; a simulated invalid license -> license_error.
    let license = client::test_engine(&client, &base, &codex.profile.id, true)
        .await
        .unwrap();
    assert_eq!(license.status, ProfileTestStatus::LicenseError);
    assert_ne!(unavailable.status, license.status);

    // With a valid simulated license, the available engine tests as available.
    let ok = client::test_engine(&client, &base, &codex.profile.id, false)
        .await
        .unwrap();
    assert_eq!(ok.status, ProfileTestStatus::Available);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn test_endpoint_defaults_on_empty_body_but_rejects_a_malformed_one() {
    let dir = tempdir();
    let agents = AgentsStore::in_memory([EngineKind::Codex].into_iter().collect());
    let store = Arc::new(FileEventLog::open(&dir).unwrap().log);
    let state = AppState::new_with_agents(Engine::new(), store, agents);
    let (base, _server) = serve(state).await;
    let client = Client::new();

    let codex = client::create_engine(&client, &base, &profile_input("x", EngineKind::Codex, None))
        .await
        .unwrap();
    let url = format!("{base}/api/v1/engines/{}/test", codex.profile.id);

    // A bare request with no body runs with default parameters.
    let bare = client.post(&url).send().await.unwrap();
    assert_eq!(bare.status(), 200);
    assert!(bare
        .text()
        .await
        .unwrap()
        .contains("\"status\":\"available\""));

    // A valid body is honored.
    let valid = client
        .post(&url)
        .header("content-type", "application/json")
        .body(r#"{"simulate_license_invalid":true}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), 200);
    assert!(valid
        .text()
        .await
        .unwrap()
        .contains("\"status\":\"license_error\""));

    // A body that is present but malformed is a typed contract error, not a
    // silent default that would report the engine as available.
    let malformed = client
        .post(&url)
        .header("content-type", "application/json")
        .body(r#"{"simulate_license_invalid":"nope"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), 422);
    let body = malformed.text().await.unwrap();
    assert!(body.contains("\"code\":\"invalid_body\""), "got {body}");
    assert!(!body.contains("\"status\":\"available\""));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn role_assignment_resolves_engine_model_and_effort() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let created = client::create_engine(
        &client,
        &base,
        &profile_input("impl", EngineKind::Claude, None),
    )
    .await
    .unwrap();

    let mut assign = RoleAssignments::default();
    assign
        .by_role
        .insert(Role::Implementer, created.profile.id.clone());
    let stored = client::set_role_assignments(&client, &base, &assign)
        .await
        .unwrap();
    assert_eq!(
        stored.by_role.get(&Role::Implementer),
        Some(&created.profile.id)
    );

    // A consumer resolves the engine from the role via the typed surface.
    let roles = client::get_role_assignments(&client, &base).await.unwrap();
    let profiles: Vec<_> = client::list_engines(&client, &base)
        .await
        .unwrap()
        .into_iter()
        .map(|dto| dto.profile)
        .collect();
    let resolved = roles.resolve(Role::Implementer, &profiles).unwrap();
    assert_eq!(resolved.engine, EngineKind::Claude);
    assert_eq!(resolved.model, "example-model");
    assert_eq!(resolved.reasoning_effort, Some(ReasoningEffort::High));

    // Assigning an unknown profile id is a typed 409 and changes nothing.
    let mut bad = RoleAssignments::default();
    bad.by_role.insert(Role::Auditor, "ghost".to_string());
    let err = client::set_role_assignments(&client, &base, &bad)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 409);
            assert_eq!(error.code, "unknown_engine");
        }
        other => panic!("expected a typed 409, got {other:?}"),
    }
    let after = client::get_role_assignments(&client, &base).await.unwrap();
    assert!(!after.by_role.contains_key(&Role::Auditor));
    std::fs::remove_dir_all(&dir).ok();
}

// --- Skills catalog, bounded detail, import validation and role availability ---

use a2a_core::skills::{SkillOrigin, SkillProvenance, ValidationStatus, MAX_CONTENT_BYTES};
use a2a_daemon::skills_store::SkillInput;
use std::collections::BTreeSet;

const SKILL_BODY: &str = "# Title\n\nFollow the pinned workflow.\n";

fn skill_input(name: &str, origin: SkillOrigin, content: &str) -> SkillInput {
    SkillInput {
        name: name.to_string(),
        version: "1.0".to_string(),
        provenance: SkillProvenance {
            origin,
            reference: "SKILL.md".to_string(),
        },
        description: "a reusable skill".to_string(),
        content: content.to_string(),
        engines: Vec::new(),
        roles: BTreeSet::new(),
    }
}

// CA-01: an invalid import is rejected with a reason and never stored.
#[tokio::test]
async fn ca009_01_invalid_skill_import_is_rejected_with_a_reason() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    // A body without a heading is a 422 invalid_skill carrying the reason.
    let resp = client
        .post(format!("{base}/api/v1/skills"))
        .json(&skill_input("bad", SkillOrigin::Local, "no heading here\n"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 422);
    let body = resp.text().await.unwrap();
    assert!(body.contains("\"code\":\"invalid_skill\""));
    assert!(body.contains("malformed"));

    // An oversize body is rejected too, naming the byte limit.
    let big = format!("# T\n{}", "x".repeat(MAX_CONTENT_BYTES));
    let resp = client
        .post(format!("{base}/api/v1/skills"))
        .json(&skill_input("big", SkillOrigin::Local, &big))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 422);
    assert!(resp.text().await.unwrap().contains("exceeds the maximum"));

    // Nothing was stored.
    assert!(client::list_skills(&client, &base)
        .await
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

// CA-02: a validated skill bound to a role is available for that role only.
#[tokio::test]
async fn ca009_02_a_skill_is_available_only_for_its_bound_role() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let created = client::import_skill(
        &client,
        &base,
        &skill_input("review", SkillOrigin::Local, SKILL_BODY),
    )
    .await
    .unwrap();
    // Provenance, version and fingerprint are visible in the catalog metadata.
    assert_eq!(created.version, "1.0");
    assert_eq!(created.provenance.origin, SkillOrigin::Local);
    assert!(!created.content_hash.is_empty());
    assert_eq!(created.status, ValidationStatus::Pending);

    // Bind to implementer, then validate the local copy.
    let mut roles = BTreeSet::new();
    roles.insert(Role::Implementer);
    let bound = client::set_skill_roles(&client, &base, &created.id, &roles)
        .await
        .unwrap();
    assert_eq!(bound.roles, vec![Role::Implementer]);
    let verdict = client::validate_skill(&client, &base, &created.id)
        .await
        .unwrap();
    assert_eq!(verdict.status, ValidationStatus::Validated);

    // The catalog now shows the skill validated and bound to implementer only:
    // available for implementer, not for auditor.
    let listed = client::list_skills(&client, &base).await.unwrap();
    let s = listed.iter().find(|s| s.id == created.id).unwrap();
    let available_for =
        |role: Role| s.status == ValidationStatus::Validated && s.roles.contains(&role);
    assert!(available_for(Role::Implementer));
    assert!(!available_for(Role::Auditor));

    // The bounded detail read returns the body; an unknown id is 404.
    let detail = client::get_skill(&client, &base, &created.id)
        .await
        .unwrap();
    assert_eq!(detail.content, SKILL_BODY);
    let resp = client
        .get(format!("{base}/api/v1/skills/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);
    std::fs::remove_dir_all(&dir).ok();
}

// A remote reference cannot be verified offline and stays pending, so it is
// never available even when bound to a role.
#[tokio::test]
async fn ca009_remote_reference_stays_pending_and_unavailable() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let created = client::import_skill(
        &client,
        &base,
        &skill_input("remote", SkillOrigin::Remote, SKILL_BODY),
    )
    .await
    .unwrap();
    let mut roles = BTreeSet::new();
    roles.insert(Role::Implementer);
    client::set_skill_roles(&client, &base, &created.id, &roles)
        .await
        .unwrap();
    let verdict = client::validate_skill(&client, &base, &created.id)
        .await
        .unwrap();
    assert_eq!(verdict.status, ValidationStatus::Pending);
    assert!(verdict.message.contains("remote"));

    let listed = client::list_skills(&client, &base).await.unwrap();
    let s = listed.iter().find(|s| s.id == created.id).unwrap();
    assert_eq!(s.status, ValidationStatus::Pending);
    std::fs::remove_dir_all(&dir).ok();
}

// The imported catalog survives a daemon restart over the same data directory.
#[tokio::test]
async fn ca009_skills_are_restored_after_restart() {
    let dir = tempdir();
    let client = Client::new();
    let (base, server) = serve(state_in(&dir)).await;
    let id = client::import_skill(
        &client,
        &base,
        &skill_input("kept", SkillOrigin::Local, SKILL_BODY),
    )
    .await
    .unwrap()
    .id;
    // Stop the first daemon and wait for it to drop, releasing the journal lock.
    server.abort();
    let _ = server.await;

    // A fresh daemon over the same directory restores the catalog.
    let (base2, _server2) = serve(state_in(&dir)).await;
    let listed = client::list_skills(&client, &base2).await.unwrap();
    assert!(listed.iter().any(|s| s.id == id));
    std::fs::remove_dir_all(&dir).ok();
}

// --- Workflow templates ---

const WORKFLOW_YAML: &str = r#"
version: 1
name: demo-review
description: A demo workflow
initial_state: START
terminal_states: [DONE]
state_owner: implementer
role_files:
  implementer: implementer.md
protocol_file: protocol.md
parameters:
  review_mode:
    config_key: orchestration.review_mode
    default: single
    allowed: [single, multi]
states:
  START:
    agent: implementer
    transitions:
      GO: DONE
  DONE:
    agent: implementer
"#;

fn workflow_files() -> std::collections::BTreeMap<String, String> {
    [("protocol.md", "protocol"), ("implementer.md", "impl")]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn import_request() -> a2a_daemon::dto::ImportWorkflowRequest {
    a2a_daemon::dto::ImportWorkflowRequest {
        manifest_yaml: WORKFLOW_YAML.to_string(),
        files: workflow_files(),
    }
}

#[tokio::test]
async fn ca01_importing_an_invalid_workflow_is_refused_with_a_message() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let mut req = import_request();
    req.files.remove("protocol.md"); // referenced protocol file absent
    let err = client::import_workflow(&client, &base, &req)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 422);
            assert_eq!(error.code, "invalid_workflow");
            assert!(error.message.contains("protocol.md"));
        }
        other => panic!("expected an API error, got {other:?}"),
    }
    // Nothing was stored.
    let list = client::list_workflows(&client, &base).await.unwrap();
    assert!(list.is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn importing_a_manifest_without_a_state_owner_is_refused_with_a_message() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    // The plan requires a declared owner role; an absent state_owner is refused.
    let yaml = WORKFLOW_YAML.replace("state_owner: implementer\n", "");
    let req = a2a_daemon::dto::ImportWorkflowRequest {
        manifest_yaml: yaml,
        files: workflow_files(),
    };
    let err = client::import_workflow(&client, &base, &req)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 422);
            assert_eq!(error.code, "invalid_workflow");
            assert!(error.message.contains("state_owner"));
        }
        other => panic!("expected an API error, got {other:?}"),
    }
    assert!(client::list_workflows(&client, &base)
        .await
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn importing_an_unknown_per_mode_role_is_refused_with_a_message() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    // A per-mode role that is not declared in role_files must be refused, like a
    // bad transition target, across import, versioning and validate.
    let yaml = WORKFLOW_YAML.replace(
        "  START:\n    agent: implementer\n",
        "  START:\n    agent: implementer\n    agent_by_mode:\n      multi: ghost_role\n",
    );
    let req = a2a_daemon::dto::ImportWorkflowRequest {
        manifest_yaml: yaml,
        files: workflow_files(),
    };
    let err = client::import_workflow(&client, &base, &req)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 422);
            assert_eq!(error.code, "invalid_workflow");
            assert!(error.message.contains("ghost_role"));
        }
        other => panic!("expected an API error, got {other:?}"),
    }
    assert!(client::list_workflows(&client, &base)
        .await
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn l1_import_list_and_detail_expose_pipeline_and_roles() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let detail = client::import_workflow(&client, &base, &import_request())
        .await
        .unwrap();
    assert_eq!(detail.revision, 1);
    assert_eq!(detail.review_mode, "single");
    assert_eq!(detail.roles, vec!["implementer".to_string()]);
    assert_eq!(detail.pipeline.first().unwrap().label, "Plan");
    assert!(detail.manifest_yaml.contains("name: demo-review"));
    assert!(detail.files.contains_key("protocol.md"));

    let list = client::list_workflows(&client, &base).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "demo-review");
    assert_eq!(list[0].revision, 1);

    let same = client::get_workflow(&client, &base, &detail.id)
        .await
        .unwrap();
    assert_eq!(same.id, detail.id);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn ca02_a_new_version_is_immutable_and_history_lists_both() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let v1 = client::import_workflow(&client, &base, &import_request())
        .await
        .unwrap();
    let v1_sha = v1.versions[0].manifest_sha256.clone();

    // Edit a default observably and store it as a new version.
    let mut manifest = v1.manifest.clone();
    manifest.parameters.get_mut("review_mode").unwrap().default = serde_json::json!("multi");
    let req = a2a_daemon::dto::NewVersionRequest {
        base_revision: 1,
        manifest,
        files: workflow_files(),
    };
    let v2 = client::add_workflow_version(&client, &base, &v1.id, &req)
        .await
        .unwrap();
    assert_eq!(v2.revision, 2);
    assert_eq!(v2.review_mode, "multi");

    let versions = client::list_workflow_versions(&client, &base, &v1.id)
        .await
        .unwrap();
    assert_eq!(versions.len(), 2);
    // The first version's content hash is unchanged by the new version.
    assert_eq!(versions[0].manifest_sha256, v1_sha);
    assert_ne!(versions[1].manifest_sha256, v1_sha);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn a_stale_base_revision_is_rejected_as_a_conflict() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let v1 = client::import_workflow(&client, &base, &import_request())
        .await
        .unwrap();
    let req = a2a_daemon::dto::NewVersionRequest {
        base_revision: 0, // stale: current is 1
        manifest: v1.manifest.clone(),
        files: workflow_files(),
    };
    let err = client::add_workflow_version(&client, &base, &v1.id, &req)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 409);
            assert_eq!(error.code, "revision_conflict");
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn validate_reports_an_invalid_candidate_with_a_message() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let v1 = client::import_workflow(&client, &base, &import_request())
        .await
        .unwrap();
    let mut manifest = v1.manifest.clone();
    manifest.parameters.get_mut("review_mode").unwrap().default = serde_json::json!("triple");
    let req = a2a_daemon::dto::WorkflowBodyRequest {
        manifest,
        files: workflow_files(),
    };
    let outcome = client::validate_workflow(&client, &base, &v1.id, &req)
        .await
        .unwrap();
    assert!(!outcome.valid);
    assert!(outcome.message.unwrap().contains("review_mode"));
    std::fs::remove_dir_all(&dir).ok();
}

// --- Local ticket tracker: CRUD, dependency graph, flow attachment ---

use a2a_daemon::tickets_store::{TicketInput, TicketPatch, TicketsStore};

fn ticket_input(title: &str, deps: Vec<String>, run_id: Option<&str>) -> TicketInput {
    TicketInput {
        title: title.to_string(),
        state: a2a_core::tickets::TicketState::Todo,
        deps,
        run_id: run_id.map(|r| r.to_string()),
        acceptance: String::new(),
    }
}

// CA-01: a ticket is created, changes state and exposes its dependencies.
#[tokio::test]
async fn ca020_01_ticket_is_created_changes_state_and_exposes_dependencies() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let a = client::create_ticket(&client, &base, &ticket_input("base", vec![], None))
        .await
        .unwrap();
    assert_eq!(a.state, a2a_core::tickets::TicketState::Todo);

    // A dependent ticket exposes its prerequisite.
    let b = client::create_ticket(
        &client,
        &base,
        &ticket_input("dependent", vec![a.id.clone()], None),
    )
    .await
    .unwrap();
    assert_eq!(b.deps, vec![a.id.clone()]);

    // Changing state is an explicit mutation surfaced on read-back.
    let patch = TicketPatch {
        state: Some(a2a_core::tickets::TicketState::InProgress),
        ..Default::default()
    };
    let moved = client::update_ticket(&client, &base, &a.id, &patch)
        .await
        .unwrap();
    assert_eq!(moved.state, a2a_core::tickets::TicketState::InProgress);
    let read = client::get_ticket(&client, &base, &a.id).await.unwrap();
    assert_eq!(read.state, a2a_core::tickets::TicketState::InProgress);

    assert_eq!(
        client::list_tickets(&client, &base, None)
            .await
            .unwrap()
            .len(),
        2
    );
    std::fs::remove_dir_all(&dir).ok();
}

// CA-02: a cyclic dependency is refused with a typed 409 and the graph is kept.
#[tokio::test]
async fn ca020_02_cyclic_dependency_is_refused_and_graph_preserved() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let a = client::create_ticket(&client, &base, &ticket_input("a", vec![], None))
        .await
        .unwrap();
    let b = client::create_ticket(&client, &base, &ticket_input("b", vec![a.id.clone()], None))
        .await
        .unwrap();

    // a -> b would close a cycle b -> a -> b: a 409 dependency_cycle.
    let resp = client
        .patch(format!("{base}/api/v1/tickets/{}", a.id))
        .json(&TicketPatch {
            deps: Some(vec![b.id.clone()]),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409);
    assert!(resp
        .text()
        .await
        .unwrap()
        .contains("\"code\":\"dependency_cycle\""));

    // The rejected mutation left the stored graph untouched.
    assert!(client::get_ticket(&client, &base, &a.id)
        .await
        .unwrap()
        .deps
        .is_empty());
    assert_eq!(
        client::get_ticket(&client, &base, &b.id)
            .await
            .unwrap()
            .deps,
        vec![a.id]
    );

    // An unknown dependency is likewise refused as a 409 conflict in the graph.
    let resp = client
        .post(format!("{base}/api/v1/tickets"))
        .json(&ticket_input("c", vec!["ghost".to_string()], None))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409);
    assert!(resp
        .text()
        .await
        .unwrap()
        .contains("\"code\":\"unknown_dependency\""));
    std::fs::remove_dir_all(&dir).ok();
}

// CA-del: deleting a still-referenced ticket is refused; an unreferenced one is
// removed. An unknown id is a 404.
#[tokio::test]
async fn ca020_del_referenced_delete_refused_unreferenced_delete_succeeds() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let a = client::create_ticket(&client, &base, &ticket_input("a", vec![], None))
        .await
        .unwrap();
    let b = client::create_ticket(&client, &base, &ticket_input("b", vec![a.id.clone()], None))
        .await
        .unwrap();

    // a is referenced by b: a 409 ticket_referenced, a survives.
    let resp = client
        .delete(format!("{base}/api/v1/tickets/{}", a.id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409);
    assert!(resp
        .text()
        .await
        .unwrap()
        .contains("\"code\":\"ticket_referenced\""));
    assert!(client::get_ticket(&client, &base, &a.id).await.is_ok());

    // b depends on nothing else: delete succeeds with 204, then a can go too.
    let resp = client
        .delete(format!("{base}/api/v1/tickets/{}", b.id))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 204);
    client::delete_ticket(&client, &base, &a.id).await.unwrap();
    assert!(client::list_tickets(&client, &base, None)
        .await
        .unwrap()
        .is_empty());

    // Deleting an unknown id is a 404.
    let resp = client
        .delete(format!("{base}/api/v1/tickets/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);
    std::fs::remove_dir_all(&dir).ok();
}

// L3: a ticket is attached to the daemon's single flow by its stable id, is
// retrieved by that flow after a reload, and the attachment leaves the flow
// state unchanged.
#[tokio::test]
async fn ca020_l3_ticket_attaches_to_the_flow_and_survives_reload() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    // The flow identity is sourced from the daemon, not hardcoded by callers.
    let before = client::get_state(&client, &base).await.unwrap();
    assert_eq!(before.state, FlowState::Idle);
    let flow_id = before.flow_id.clone();
    assert!(!flow_id.is_empty());

    client::create_ticket(
        &client,
        &base,
        &ticket_input("attached", vec![], Some(&flow_id)),
    )
    .await
    .unwrap();

    // Attaching a ticket does not move the flow's own state.
    let after = client::get_state(&client, &base).await.unwrap();
    assert_eq!(after.state, FlowState::Idle);

    // The flow's tickets are listed by the flow id over the wire.
    let listed = client::list_tickets(&client, &base, Some(&flow_id))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);

    // Reload: a fresh store opened on the same data dir still finds the ticket
    // attached to its flow. The live daemon keeps the journal lock, so the
    // reload is proven at the persisted store rather than by a second daemon.
    let reloaded = TicketsStore::open(&dir).unwrap().list(Some(&flow_id));
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded[0].run_id.as_deref(), Some(flow_id.as_str()));
    std::fs::remove_dir_all(&dir).ok();
}

// C020-01: a flow id the daemon does not serve is refused on create and on
// update, and a refused update keeps the existing attachment.
#[tokio::test]
async fn ca020_flow_attachment_is_restricted_to_the_served_flow() {
    let dir = tempdir();
    let (base, _server) = serve(state_in(&dir)).await;
    let client = Client::new();

    let flow_id = client::get_state(&client, &base).await.unwrap().flow_id;

    // Creating a ticket attached to an unknown flow is a 409 unknown_flow.
    let resp = client
        .post(format!("{base}/api/v1/tickets"))
        .json(&ticket_input("x", vec![], Some("unknown-flow")))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409);
    assert!(resp
        .text()
        .await
        .unwrap()
        .contains("\"code\":\"unknown_flow\""));
    // Nothing was stored.
    assert!(client::list_tickets(&client, &base, None)
        .await
        .unwrap()
        .is_empty());

    // A ticket attached to the served flow, then an update to an unknown flow.
    let t = client::create_ticket(&client, &base, &ticket_input("y", vec![], Some(&flow_id)))
        .await
        .unwrap();
    let resp = client
        .patch(format!("{base}/api/v1/tickets/{}", t.id))
        .json(&TicketPatch {
            run_id: Some("unknown-flow".to_string()),
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 409);
    // The refused update left the existing attachment intact.
    let read = client::get_ticket(&client, &base, &t.id).await.unwrap();
    assert_eq!(read.run_id.as_deref(), Some(flow_id.as_str()));

    // A blank run_id still detaches the ticket from its flow.
    let detached = client::update_ticket(
        &client,
        &base,
        &t.id,
        &TicketPatch {
            run_id: Some("   ".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(detached.run_id.is_none());

    // A padded form of the served id is accepted and stored canonically, so the
    // exact-match flow filter still finds it, now and after a reload.
    let padded_flow = format!("  {flow_id}  ");
    let padded = client::create_ticket(
        &client,
        &base,
        &ticket_input("z", vec![], Some(&padded_flow)),
    )
    .await
    .unwrap();
    assert_eq!(padded.run_id.as_deref(), Some(flow_id.as_str()));
    assert!(client::list_tickets(&client, &base, Some(&flow_id))
        .await
        .unwrap()
        .iter()
        .any(|t| t.id == padded.id));
    let reloaded = TicketsStore::open(&dir).unwrap().list(Some(&flow_id));
    assert!(reloaded.iter().any(|t| t.id == padded.id));
    std::fs::remove_dir_all(&dir).ok();
}
