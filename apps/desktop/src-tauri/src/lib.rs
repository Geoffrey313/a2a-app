//! A2A Studio desktop shell: a thin, typed IPC bridge between the WebView and
//! the loopback daemon. Commands forward to the daemon client; a background
//! relay pushes live daemon events to the WebView as `flow-event`.
//!
//! The daemon base URL is read from `A2AD_BASE` (default `http://127.0.0.1:8787`)
//! and must target a loopback host; a non-loopback destination is refused so the
//! shell never exchanges a session with a remote host. To point the shell at a
//! daemon started on a custom loopback port (its `A2AD_ADDR`), set `A2AD_BASE`
//! to the matching `http://127.0.0.1:<port>`.
//!
//! The HTTP client follows no redirects and ignores ambient proxy settings, so
//! the validated loopback base is the only destination reached: a redirect to
//! another origin is surfaced as a non-success status, never followed.

use a2a_core::agents::{EngineType, ProfileTest, RoleAssignments};
use a2a_core::workflow::{Command, Event};
use a2a_daemon::agents_store::ProfileInput;
use a2a_daemon::client::{self, ClientError};
use a2a_daemon::dto::{
    EngineProfileDto, ImportWorkflowRequest, NewVersionRequest, SessionHandshake, StateView,
    ValidationOutcome, WorkflowBodyRequest, WorkflowDetail, WorkflowSummary, WorkflowVersionMeta,
};
use reqwest::Client;
use tauri::{AppHandle, Emitter, Manager, State};

const DEFAULT_BASE: &str = "http://127.0.0.1:8787";
const FLOW_EVENT: &str = "flow-event";

/// Shell-side state: the HTTP client and the daemon base URL.
pub struct DesktopState {
    client: Client,
    base: String,
}

impl DesktopState {
    /// Build state from the environment, requiring a loopback daemon base.
    pub fn from_env() -> Result<Self, String> {
        let base = resolve_base(std::env::var("A2AD_BASE").ok())?;
        Ok(Self {
            client: local_client(),
            base,
        })
    }
}

/// An HTTP client pinned to the local daemon: it follows no redirects and uses
/// no ambient proxy, so a redirect to another origin cannot divert a request
/// away from the validated loopback base.
fn local_client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("loopback HTTP client builds")
}

/// Resolve and validate the daemon base URL, enforcing a loopback host.
fn resolve_base(raw: Option<String>) -> Result<String, String> {
    let base = raw.unwrap_or_else(|| DEFAULT_BASE.to_string());
    let url = reqwest::Url::parse(&base).map_err(|e| format!("invalid A2AD_BASE '{base}': {e}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| format!("A2AD_BASE has no host: {base}"))?;
    let is_loopback = host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    if !is_loopback {
        return Err(format!(
            "A2AD_BASE must target a loopback host, got '{base}'"
        ));
    }
    Ok(base)
}

fn to_message(err: ClientError) -> String {
    err.to_string()
}

#[tauri::command]
async fn open_session(state: State<'_, DesktopState>) -> Result<SessionHandshake, String> {
    client::open_session(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn get_state(state: State<'_, DesktopState>) -> Result<StateView, String> {
    client::get_state(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn send_command(
    state: State<'_, DesktopState>,
    session_id: String,
    command: Command,
) -> Result<Event, String> {
    client::send_command(&state.client, &state.base, &session_id, command)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn events_since(state: State<'_, DesktopState>, cursor: u64) -> Result<Vec<Event>, String> {
    client::events_since(&state.client, &state.base, cursor)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn list_engine_types(state: State<'_, DesktopState>) -> Result<Vec<EngineType>, String> {
    client::list_engine_types(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn list_engines(state: State<'_, DesktopState>) -> Result<Vec<EngineProfileDto>, String> {
    client::list_engines(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn create_engine(
    state: State<'_, DesktopState>,
    input: ProfileInput,
) -> Result<EngineProfileDto, String> {
    client::create_engine(&state.client, &state.base, &input)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn update_engine(
    state: State<'_, DesktopState>,
    id: String,
    input: ProfileInput,
) -> Result<EngineProfileDto, String> {
    client::update_engine(&state.client, &state.base, &id, &input)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn test_engine(
    state: State<'_, DesktopState>,
    id: String,
    simulate_license_invalid: bool,
) -> Result<ProfileTest, String> {
    client::test_engine(&state.client, &state.base, &id, simulate_license_invalid)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn get_role_assignments(state: State<'_, DesktopState>) -> Result<RoleAssignments, String> {
    client::get_role_assignments(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn set_role_assignments(
    state: State<'_, DesktopState>,
    assignments: RoleAssignments,
) -> Result<RoleAssignments, String> {
    client::set_role_assignments(&state.client, &state.base, &assignments)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn list_workflows(state: State<'_, DesktopState>) -> Result<Vec<WorkflowSummary>, String> {
    client::list_workflows(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn get_workflow(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<WorkflowDetail, String> {
    client::get_workflow(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn import_workflow(
    state: State<'_, DesktopState>,
    request: ImportWorkflowRequest,
) -> Result<WorkflowDetail, String> {
    client::import_workflow(&state.client, &state.base, &request)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn list_workflow_versions(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<Vec<WorkflowVersionMeta>, String> {
    client::list_workflow_versions(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn add_workflow_version(
    state: State<'_, DesktopState>,
    id: String,
    request: NewVersionRequest,
) -> Result<WorkflowDetail, String> {
    client::add_workflow_version(&state.client, &state.base, &id, &request)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn validate_workflow(
    state: State<'_, DesktopState>,
    id: String,
    request: WorkflowBodyRequest,
) -> Result<ValidationOutcome, String> {
    client::validate_workflow(&state.client, &state.base, &id, &request)
        .await
        .map_err(to_message)
}

/// Relay live daemon events to the WebView, reconnecting from the last
/// delivered seq. Runs for the lifetime of the shell.
async fn relay<R: tauri::Runtime>(app: AppHandle<R>, client: Client, base: String) {
    client::follow_events(&client, &base, 0, move |event| {
        let _ = app.emit(FLOW_EVENT, event);
    })
    .await;
}

/// Register commands and the event relay on a Tauri builder.
pub fn configure<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder
        .setup(|app| {
            let state =
                DesktopState::from_env().map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
            let handle = app.handle().clone();
            let client = state.client.clone();
            let base = state.base.clone();
            app.manage(state);
            tauri::async_runtime::spawn(relay(handle, client, base));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            open_session,
            get_state,
            send_command,
            events_since,
            list_engine_types,
            list_engines,
            create_engine,
            update_engine,
            test_engine,
            get_role_assignments,
            set_role_assignments,
            list_workflows,
            get_workflow,
            import_workflow,
            list_workflow_versions,
            add_workflow_version,
            validate_workflow
        ])
}

/// Launch the desktop shell.
pub fn run() {
    configure(tauri::Builder::default())
        .run(tauri::generate_context!())
        .expect("error while running the A2A Studio desktop shell");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use a2a_daemon::config::DaemonConfig;
    use serde_json::json;
    use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};
    use tauri::test::{get_ipc_response, mock_builder, mock_context, noop_assets, INVOKE_KEY};
    use tauri::webview::InvokeRequest;
    use tauri::{Listener, WebviewWindowBuilder};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    async fn spawn_daemon() -> String {
        let dir = std::env::temp_dir().join(format!("a2a-shell-it-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = DaemonConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            data_dir: dir,
        };
        let state = a2a_daemon::startup(&config).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, a2a_daemon::api::router(state))
                .await
                .unwrap();
        });
        format!("http://{addr}")
    }

    fn invoke(
        webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
        cmd: &str,
        body: serde_json::Value,
    ) -> Result<InvokeResponseBody, serde_json::Value> {
        get_ipc_response(
            webview,
            InvokeRequest {
                cmd: cmd.into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                // The local origin differs by platform; a non-local URL would
                // make the ACL treat these app commands as remote.
                url: if cfg!(any(windows, target_os = "android")) {
                    "http://tauri.localhost".parse().unwrap()
                } else {
                    "tauri://localhost".parse().unwrap()
                },
                body: InvokeBody::Json(body),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            },
        )
    }

    fn body_json(response: InvokeResponseBody) -> serde_json::Value {
        match response {
            InvokeResponseBody::Json(s) => serde_json::from_str(&s).unwrap(),
            InvokeResponseBody::Raw(bytes) => serde_json::from_slice(&bytes).unwrap(),
        }
    }

    // Multi-thread: get_ipc_response blocks the calling thread while the async
    // command performs a loopback request, so the daemon server must run on
    // another worker thread to accept it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ipc_commands_drive_the_daemon_and_relay_emits_flow_event() {
        let base = spawn_daemon().await;

        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");

        // Start the relay against the live daemon with this app's handle.
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(relay(handle, local_client(), base.clone()));

        let (tx, mut rx) = mpsc::unbounded_channel::<Event>();
        app.listen(FLOW_EVENT, move |event| {
            if let Ok(parsed) = serde_json::from_str::<Event>(event.payload()) {
                let _ = tx.send(parsed);
            }
        });

        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        // open_session reaches the daemon through the real IPC command.
        let handshake: SessionHandshake = serde_json::from_value(body_json(
            invoke(&webview, "open_session", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(handshake.cursor, 0);

        // send_command drives a real transition across the boundary.
        let event: Event = serde_json::from_value(body_json(
            invoke(
                &webview,
                "send_command",
                json!({ "sessionId": handshake.session_id, "command": "start" }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(event.seq, 1);

        // get_state and events_since are reachable through the same IPC layer.
        let view: StateView =
            serde_json::from_value(body_json(invoke(&webview, "get_state", json!({})).unwrap()))
                .unwrap();
        assert_eq!(view.cursor, 1);
        let caught_up: Vec<Event> = serde_json::from_value(body_json(
            invoke(&webview, "events_since", json!({ "cursor": 0 })).unwrap(),
        ))
        .unwrap();
        assert_eq!(caught_up.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1]);

        // The relay emits that event to the WebView as a flow-event.
        let emitted = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("flow-event not emitted in time")
            .expect("relay channel closed");
        assert_eq!(emitted.seq, 1);
    }

    // The local client must not follow a redirect to another origin: it returns
    // the redirect status rather than chasing the Location header.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn local_client_does_not_follow_redirects() {
        use axum::response::IntoResponse;
        use axum::routing::get;

        async fn redirect_away() -> impl IntoResponse {
            (
                axum::http::StatusCode::FOUND,
                [(axum::http::header::LOCATION, "http://127.0.0.1:9/landed")],
            )
        }
        async fn landed() -> &'static str {
            "landed"
        }
        let app = axum::Router::new()
            .route("/start", get(redirect_away))
            .route("/landed", get(landed));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = local_client();
        let resp = client
            .get(format!("http://{addr}/start"))
            .send()
            .await
            .expect("request completes");
        // The redirect is surfaced, not followed to the other origin.
        assert_eq!(resp.status().as_u16(), 302);
    }

    #[test]
    fn resolve_base_requires_a_loopback_host() {
        assert!(resolve_base(None).is_ok());
        assert!(resolve_base(Some("http://127.0.0.1:9001".into())).is_ok());
        assert!(resolve_base(Some("http://localhost:9001".into())).is_ok());
        assert!(resolve_base(Some("http://[::1]:9001".into())).is_ok());
        assert!(resolve_base(Some("http://10.0.0.5:8787".into())).is_err());
        assert!(resolve_base(Some("http://example.com".into())).is_err());
        assert!(resolve_base(Some("not a url".into())).is_err());
    }

    // The agents IPC commands reach the daemon across the real boundary:
    // create a profile, list it back, evaluate it, and assign it to a role.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn agents_ipc_commands_drive_the_daemon() {
        let base = spawn_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let created: EngineProfileDto = serde_json::from_value(body_json(
            invoke(
                &webview,
                "create_engine",
                json!({ "input": { "name": "My Claude", "engine": "claude", "model": "example-model" } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(created.profile.name, "My Claude");
        let id = created.profile.id.clone();

        let listed: Vec<EngineProfileDto> = serde_json::from_value(body_json(
            invoke(&webview, "list_engines", json!({})).unwrap(),
        ))
        .unwrap();
        assert!(listed.iter().any(|p| p.profile.id == id));

        // The evaluation crosses the boundary and returns a typed status.
        let test: ProfileTest = serde_json::from_value(body_json(
            invoke(
                &webview,
                "test_engine",
                json!({ "id": id, "simulateLicenseInvalid": false }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert!(!test.message.is_empty());

        // Assigning the profile to a role persists and reads back.
        let stored: RoleAssignments = serde_json::from_value(body_json(
            invoke(
                &webview,
                "set_role_assignments",
                json!({ "assignments": { "implementer": id } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(stored.by_role.len(), 1);
    }

    const TEST_WORKFLOW_YAML: &str = r#"
version: 1
name: ipc-demo
initial_state: START
terminal_states: [DONE]
state_owner: implementer
role_files:
  implementer: implementer.md
protocol_file: protocol.md
states:
  START:
    agent: implementer
    transitions:
      GO: DONE
  DONE:
    agent: implementer
"#;

    fn workflow_files_json() -> serde_json::Value {
        json!({ "protocol.md": "protocol", "implementer.md": "impl" })
    }

    // The workflows IPC commands reach the daemon across the real boundary:
    // import a template, refuse an invalid one with a message, add a new
    // version and read it back through the command the screen is wired to.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workflows_ipc_commands_drive_the_daemon() {
        let base = spawn_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let imported: WorkflowDetail = serde_json::from_value(body_json(
            invoke(
                &webview,
                "import_workflow",
                json!({ "request": { "manifest_yaml": TEST_WORKFLOW_YAML, "files": workflow_files_json() } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(imported.revision, 1);
        let id = imported.id.clone();

        // An import that omits a referenced file is refused with a message.
        let refusal = invoke(
            &webview,
            "import_workflow",
            json!({ "request": { "manifest_yaml": TEST_WORKFLOW_YAML, "files": { "implementer.md": "impl" } } }),
        )
        .unwrap_err();
        assert!(refusal.to_string().contains("protocol.md"));

        // A new version is stored and read back through get_workflow.
        let manifest = serde_json::to_value(&imported.manifest).unwrap();
        let v2: WorkflowDetail = serde_json::from_value(body_json(
            invoke(
                &webview,
                "add_workflow_version",
                json!({ "id": id, "request": { "base_revision": 1, "manifest": manifest, "files": workflow_files_json() } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(v2.revision, 2);

        let read_back: WorkflowDetail = serde_json::from_value(body_json(
            invoke(&webview, "get_workflow", json!({ "id": id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(read_back.revision, 2);
    }
}
