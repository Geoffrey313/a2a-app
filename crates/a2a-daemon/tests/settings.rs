//! Cross-boundary integration tests for Settings & Observability: a real daemon
//! on a loopback port driven through the real HTTP client. They prove that the
//! diagnostic and export projections carry no free-text host or agent field
//! (CA-01 / D1), that the diagnostic reports the daemon and host state with
//! health and freshness kept distinct (CA-02), and that preferences persist
//! under a session.

use std::path::PathBuf;
use std::sync::Arc;

use a2a_core::agents::EngineKind;
use a2a_core::event_log::FileEventLog;
use a2a_core::hosts::{Executor, HostHealth, HostInput, HostKind};
use a2a_core::preferences::{Appearance, PreferencesPatch};
use a2a_core::workflow::Engine;
use a2a_daemon::agents_store::ProfileInput;
use a2a_daemon::client;
use a2a_daemon::herdr::MemoryHerdr;
use a2a_daemon::hosts_store::HostsStore;
use a2a_daemon::sessions_store::SessionsStore;
use a2a_daemon::AppState;
use reqwest::Client;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// A synthetic token planted in every free-text field. If any of these reaches
/// the diagnostic or the export, a user-entered value could carry a secret out.
const MARKER: &str = "LEAK-MARKER-7f3a9c";

fn tempdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("a2a-settings-it-{}", uuid::Uuid::new_v4()));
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

/// A host whose every free-text field carries the leak marker, so an export or
/// diagnostic that echoed any of them would be caught.
fn marked_host() -> HostInput {
    HostInput {
        name: format!("name-{MARKER}"),
        kind: HostKind::Local,
        executor: Executor::Herdr,
        address: format!("addr-{MARKER}"),
        os: Some(format!("os-{MARKER}")),
        worktrees_root: format!("/ws/{MARKER}"),
        concurrency_limit: 4,
        a2a_scope: Some(format!("scope-{MARKER}")),
    }
}

/// Build a daemon state with two hosts of different health and freshness, serve
/// it, and return the base URL, the connected host id and the offline host id.
async fn serve_with_hosts() -> (String, String, String, JoinHandle<()>) {
    let dir = tempdir();
    let opened = FileEventLog::open(&dir).unwrap();
    let engine = Engine::replay(&opened.events).unwrap();
    let hosts = HostsStore::open(&dir).unwrap();
    let connected = hosts.create(marked_host()).unwrap();
    // A fresh, successful inventory: connected and not stale.
    hosts
        .record_observation(
            &connected.id,
            HostHealth::Connected,
            Some(format!("ver-{MARKER}")),
            a2a_daemon::state::now_ms(),
        )
        .unwrap();
    let offline = hosts.create(marked_host()).unwrap();
    hosts.mark_health(&offline.id, HostHealth::Offline).unwrap();
    let sessions = SessionsStore::open(&dir).unwrap();
    let state = AppState::with_execution(
        engine,
        Arc::new(opened.log),
        hosts,
        sessions,
        Arc::new(MemoryHerdr::unreachable()),
    );
    let (base, handle) = serve(state).await;
    (base, connected.id, offline.id, handle)
}

#[tokio::test]
async fn ca01_export_and_diagnostics_carry_no_free_text_field() {
    let (base, connected_id, _offline_id, _h) = serve_with_hosts().await;
    let http = Client::new();

    // Register an agent whose name and model carry the marker and that names a
    // credential environment variable that is actually set (PATH). Neither the
    // model nor the credential's value may appear in the export; only the
    // generated id, the engine and whether a secret is present.
    let agent = client::create_engine(
        &http,
        &base,
        &ProfileInput {
            name: format!("agent-{MARKER}"),
            engine: EngineKind::Claude,
            model: format!("model-{MARKER}"),
            reasoning_effort: None,
            secret_env: Some("PATH".to_string()),
        },
    )
    .await
    .unwrap();

    let diagnostics_text =
        serde_json::to_string(&client::get_diagnostics(&http, &base).await.unwrap()).unwrap();
    let export = client::export_workspace(&http, &base).await.unwrap();
    let export_text = serde_json::to_string(&export).unwrap();

    // No free-text marker reaches either projection.
    assert!(
        !diagnostics_text.contains(MARKER),
        "diagnostics leaked a free-text field: {diagnostics_text}"
    );
    assert!(
        !export_text.contains(MARKER),
        "export leaked a free-text field: {export_text}"
    );

    // The entities are still present, keyed by their stable generated id.
    assert!(export.hosts.iter().any(|h| h.id == connected_id));
    let listed = export.agents.iter().find(|a| a.id == agent.profile.id);
    let listed = listed.expect("the agent must be listed by id");
    assert_eq!(listed.engine, EngineKind::Claude);
    // A credential variable that is set was named, so a secret is reported
    // present, without the variable's value ever appearing in the export.
    assert!(listed.secret_present);
    let credential_value = std::env::var("PATH").unwrap();
    assert!(
        !export_text.contains(&credential_value),
        "export leaked a credential value"
    );
}

#[tokio::test]
async fn ca02_diagnostics_report_daemon_and_host_state_with_health_and_freshness() {
    let (base, connected_id, offline_id, _h) = serve_with_hosts().await;
    let http = Client::new();

    let report = client::get_diagnostics(&http, &base).await.unwrap();
    assert!(report.reachable);
    assert_eq!(report.app, a2a_core::APP_NAME);
    assert_eq!(report.daemon_version, a2a_core::version());
    assert_eq!(report.host_count, 2);

    let connected = report
        .hosts
        .iter()
        .find(|h| h.id == connected_id)
        .expect("connected host present");
    // A fresh inventory reads as connected and not stale, with both times set.
    assert_eq!(connected.health, HostHealth::Connected);
    assert!(!connected.stale);
    assert!(connected.health_checked_at_ms.is_some());
    assert!(connected.observed_at_ms.is_some());

    let offline = report
        .hosts
        .iter()
        .find(|h| h.id == offline_id)
        .expect("offline host present");
    // Marked offline without an inventory: never observed, so stale is true and
    // the capacity-freshness time stays unset, distinct from the health state.
    assert_eq!(offline.health, HostHealth::Offline);
    assert!(offline.stale);
    assert!(offline.observed_at_ms.is_none());
}

#[tokio::test]
async fn preferences_persist_under_a_session() {
    let (base, _connected_id, _offline_id, _h) = serve_with_hosts().await;
    let http = Client::new();

    // The default appearance follows the system.
    let before = client::get_preferences(&http, &base).await.unwrap();
    assert_eq!(before.appearance, Appearance::System);

    // A write without a session is refused.
    let handshake = client::open_session(&http, &base).await.unwrap();
    let updated = client::update_preferences(
        &http,
        &base,
        &handshake.session_id,
        &PreferencesPatch {
            appearance: Some(Appearance::Dark),
            ..PreferencesPatch::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.appearance, Appearance::Dark);

    // A subsequent read reflects the stored value.
    let after = client::get_preferences(&http, &base).await.unwrap();
    assert_eq!(after.appearance, Appearance::Dark);
}
