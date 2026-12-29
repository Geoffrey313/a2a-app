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

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::agents::{EngineType, ProfileTest, Role, RoleAssignments};
use a2a_core::hosts::{HostInput, HostPatch};
use a2a_core::onboarding::{
    self, AuthorizedWorkspace, CreateOutcome, ImportOutcome, ImportPreview, OnboardingError,
    WorkspaceDraft, WorkspaceSettings,
};
use a2a_core::preferences::{Preferences, PreferencesPatch};
use a2a_core::projects::{
    LaunchIntent, Project, ProjectInput, ProjectPatch, Worktree, WorktreeInput, WorktreeOwner,
};
use a2a_core::sessions::Session as ExecSession;
use a2a_core::skills::SkillValidation;
use a2a_core::storage::StorageUsage;
use a2a_core::tickets::Ticket;
use a2a_core::workflow::{Command, Event};
use a2a_daemon::agents_store::ProfileInput;
use a2a_daemon::client::{self, ClientError};
use a2a_daemon::config::{DaemonConfig, EnvInputs};
use a2a_daemon::control_store::ControlCommand;
use a2a_daemon::dto::{
    ArtifactReadView, AttachRequest, AttachedSpec, AttachedSpecView, ConcludeOutcome,
    ConcludeRequest, ControlView, DiagnosticsReport, EngineProfileDto, FlowLaunchRequest,
    FlowRunView, HostView, ImportWorkflowRequest, LaunchOutcome, LifecycleActionView,
    LifecycleRequest, MultiAuditView, NewVersionRequest, OverviewView, PreflightView, RecoveryView,
    ResolvedSpec, ReviewCycleView, RunArtifactsView, RunEventsView, SessionHandshake,
    SessionLogView, SkillDetail, SkillSummary, StateView, ValidationOutcome, WorkflowBodyRequest,
    WorkflowDetail, WorkflowSummary, WorkflowVersionMeta, WorkspaceExport,
};
use a2a_daemon::skills_store::SkillInput;
use a2a_daemon::tickets_store::{TicketInput, TicketPatch};
use reqwest::Client;
use tauri::{AppHandle, Emitter, Manager, State};

const DEFAULT_BASE: &str = "http://127.0.0.1:8787";
const FLOW_EVENT: &str = "flow-event";

/// Shell-side state: the HTTP client, the daemon base URL, and the workspace
/// the operator has selected natively for onboarding.
pub struct DesktopState {
    client: Client,
    base: String,
    /// The current onboarding selection, set only by `select_workspace_target`
    /// from a path the operator chose in the native dialog. Onboarding file
    /// operations derive their paths from here, never from a WebView argument,
    /// so the WebView cannot name an arbitrary path to read or write.
    selection: Mutex<Option<WorkspaceSelection>>,
    /// The folder the operator confirmed natively, canonicalized. A selection is
    /// recorded or read only after the folder is confirmed here, so a path is
    /// never memorized or read without a confirmation step in the native layer.
    confirmed: Mutex<Option<PathBuf>>,
    /// How a folder is confirmed in the native layer. In production the operator
    /// approves the folder in a native dialog, so the decision is the native
    /// layer's, not a value the WebView supplies. Tests inject a decision in
    /// place of the dialog.
    confirmer: Mutex<Confirmer>,
}

/// The source of the native confirmation decision for a workspace folder.
enum Confirmer {
    /// Ask the operator in a native dialog (production).
    NativeDialog,
    /// A decision injected by a test in place of the dialog.
    #[cfg(test)]
    Fixed(bool),
}

impl DesktopState {
    /// Build state from the environment, requiring a loopback daemon base.
    pub fn from_env() -> Result<Self, String> {
        let base = resolve_base(std::env::var("A2AD_BASE").ok())?;
        Ok(Self {
            client: local_client(),
            base,
            selection: Mutex::new(None),
            confirmed: Mutex::new(None),
            confirmer: Mutex::new(Confirmer::NativeDialog),
        })
    }
}

/// Ask the operator to confirm a workspace folder in a native dialog. The
/// decision is produced in the native layer, so a WebView cannot grant it.
///
/// The dialog is opened non-blocking: the graphical loop (the main thread)
/// drives it while the async command awaits the decision over a oneshot
/// channel. A blocking wait here would deadlock, because opening the dialog
/// itself needs the main thread.
async fn native_confirm_folder<R: tauri::Runtime>(app: &tauri::AppHandle<R>, root: &Path) -> bool {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
    let (tx, rx) = tokio::sync::oneshot::channel::<bool>();
    app.dialog()
        .message(format!(
            "Use this folder as your A2A workspace?\n{}",
            root.display()
        ))
        .title("Confirm workspace folder")
        .buttons(MessageDialogButtons::OkCancel)
        .show(move |decision| {
            let _ = tx.send(decision);
        });
    rx.await.unwrap_or(false)
}

/// Whether a selection is to create a fresh workspace or import an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum SelectionMode {
    Create,
    Import,
}

/// A workspace the operator selected natively, with the paths derived from it
/// once at selection time. `approved_state_dir` is set only when the effective
/// data directory resolves outside the selected root (an `A2AD_DATA_DIR`
/// override or a config pointing elsewhere), authorizing that one directory.
#[derive(Debug, Clone)]
struct WorkspaceSelection {
    root: PathBuf,
    config_path: PathBuf,
    data_dir: PathBuf,
    approved_state_dir: Option<PathBuf>,
}

/// What `select_workspace_target` reports back to the WebView.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct SelectionInfo {
    root: PathBuf,
    config_path: PathBuf,
    data_dir: PathBuf,
    config_exists: bool,
}

/// A typed onboarding IPC error, so the WebView can tell an existing workspace
/// (offer import) from a refusal outside the selection or a config failure.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OnboardingIpcError {
    NoSelection,
    NotConfirmed,
    AlreadyExists,
    OutsideWorkspace,
    InvalidPath { message: String },
    Config { message: String },
    Project { message: String },
}

impl From<OnboardingError> for OnboardingIpcError {
    fn from(err: OnboardingError) -> Self {
        match err {
            OnboardingError::AlreadyExists => Self::AlreadyExists,
            OnboardingError::OutsideWorkspace => Self::OutsideWorkspace,
            OnboardingError::NotAuthorized => Self::NoSelection,
            OnboardingError::InvalidPath(message) => Self::InvalidPath { message },
            OnboardingError::Config(e) => Self::Config {
                message: e.to_string(),
            },
            OnboardingError::Project(message) => Self::Project { message },
        }
    }
}

/// The effective data directory an import should read and whether an
/// out-of-root one is authorized, resolved by the same rule the daemon applies
/// at startup. An `A2AD_DATA_DIR` override, set by the operator who runs the
/// desktop, wins and authorizes that directory even outside the root. A
/// directory the configuration itself names outside the root is left
/// unauthorized: it is refused when read rather than silently widening scope.
/// `config_path` is already authorized within the root by the caller.
fn resolve_import_data_dir(
    root: &Path,
    config_path: &Path,
    override_dir: Option<String>,
) -> Result<(PathBuf, Option<PathBuf>), OnboardingIpcError> {
    let env = EnvInputs {
        addr: None,
        data_dir: override_dir.clone(),
        config_path: None,
    };
    let default_data = config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("daemon-state");
    let resolved = DaemonConfig::resolve(env, config_path, &default_data).map_err(|e| {
        OnboardingIpcError::Config {
            message: e.to_string(),
        }
    })?;
    let data_dir = resolved.data_dir;
    let approved = match override_dir {
        Some(_) if !data_dir.starts_with(root) => Some(data_dir.clone()),
        _ => None,
    };
    Ok((data_dir, approved))
}

/// Build the authorization token from a stored selection.
fn authorize(selection: &WorkspaceSelection) -> Result<AuthorizedWorkspace, OnboardingIpcError> {
    AuthorizedWorkspace::authorize(&selection.root, selection.approved_state_dir.as_deref())
        .map_err(OnboardingIpcError::from)
}

/// What `confirm_workspace_folder` reports back once a folder is confirmed.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct ConfirmedFolder {
    root: PathBuf,
}

/// Confirm a workspace folder in the native layer before it can be selected.
///
/// The decision is the native layer's: the operator approves the folder in a
/// native dialog, so the WebView cannot grant the confirmation by itself. Only
/// on approval is the canonical folder recorded, and a later
/// `select_workspace_target` can act only on a folder confirmed here. A decline
/// or cancel clears any prior confirmation and the whole selection context, so
/// no usable selection is left behind. The folder must be an existing directory.
#[tauri::command]
async fn confirm_workspace_folder<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    state: State<'_, DesktopState>,
    path: String,
) -> Result<ConfirmedFolder, OnboardingIpcError> {
    let auth = AuthorizedWorkspace::authorize(Path::new(&path), None)?;
    let root = auth.root().to_path_buf();
    // Read the decision source and release the lock before awaiting the dialog;
    // a mutex guard must not be held across an await point.
    let fixed: Option<bool> = match &*state.confirmer.lock().unwrap() {
        Confirmer::NativeDialog => None,
        #[cfg(test)]
        Confirmer::Fixed(decision) => Some(*decision),
    };
    let approved = match fixed {
        Some(decision) => decision,
        None => native_confirm_folder(&app, &root).await,
    };
    if !approved {
        // A refusal invalidates the confirmation and the whole selection
        // context in the native layer, so no earlier selection stays usable.
        *state.confirmed.lock().unwrap() = None;
        *state.selection.lock().unwrap() = None;
        return Err(OnboardingIpcError::NotConfirmed);
    }
    *state.confirmed.lock().unwrap() = Some(root.clone());
    Ok(ConfirmedFolder { root })
}

/// Record the operator's native workspace selection, deriving every path from
/// it now. The folder must have been confirmed natively by
/// `confirm_workspace_folder` first; the stored selection, not a later WebView
/// argument, drives all onboarding file access. For import the configuration
/// path is confined to the root before its data directory is resolved, so the
/// resolver never reads a file outside the selection.
#[tauri::command]
fn select_workspace_target(
    state: State<'_, DesktopState>,
    path: String,
    mode: SelectionMode,
    config_path: Option<String>,
) -> Result<SelectionInfo, OnboardingIpcError> {
    // Canonicalize and confirm the selected directory exists before anything
    // is read, so a non-existent or non-directory selection is refused here.
    let auth = AuthorizedWorkspace::authorize(Path::new(&path), None)?;
    let root = auth.root().to_path_buf();
    // The folder must have been confirmed natively; a selection is never
    // memorized or read from a path that did not pass the confirmation step.
    match state.confirmed.lock().unwrap().as_deref() {
        Some(confirmed) if confirmed == root => {}
        _ => return Err(OnboardingIpcError::NotConfirmed),
    }
    let (config_path, data_dir, approved_state_dir) = match mode {
        SelectionMode::Create => {
            // Confine the derived configuration path to the root at this step,
            // like the import branch, so a later native access resolves a path
            // already checked against the workspace rather than a bare join.
            let config_path = auth.authorize_path(&root.join(".a2a").join("config.yaml"))?;
            (config_path, onboarding::derived_data_dir(&root), None)
        }
        SelectionMode::Import => {
            // The chosen configuration, or the standard discovery location.
            let chosen = config_path
                .map(PathBuf::from)
                .unwrap_or_else(|| root.join(".a2a").join("config.yaml"));
            // Confine the configuration path to the root before the resolver
            // reads it.
            let chosen = auth.authorize_path(&chosen)?;
            // The override comes from the operator's environment (the daemon's
            // `A2AD_DATA_DIR`), never from the WebView.
            let override_dir = std::env::var("A2AD_DATA_DIR").ok();
            let (data_dir, approved) = resolve_import_data_dir(&root, &chosen, override_dir)?;
            (chosen, data_dir, approved)
        }
    };
    let config_exists = config_path.is_file();
    *state.selection.lock().unwrap() = Some(WorkspaceSelection {
        root: root.clone(),
        config_path: config_path.clone(),
        data_dir: data_dir.clone(),
        approved_state_dir,
    });
    Ok(SelectionInfo {
        root,
        config_path,
        data_dir,
        config_exists,
    })
}

/// Read the current selection, refusing when none was made natively and when
/// its folder is no longer the confirmed one. Tying access to an active
/// confirmation means a refused or cancelled confirmation leaves no earlier
/// selection usable, even though the field was set by a prior accepted one.
fn current_selection(
    state: &State<'_, DesktopState>,
) -> Result<WorkspaceSelection, OnboardingIpcError> {
    let selection = state
        .selection
        .lock()
        .unwrap()
        .clone()
        .ok_or(OnboardingIpcError::NoSelection)?;
    match state.confirmed.lock().unwrap().as_deref() {
        Some(confirmed) if confirmed == selection.root => Ok(selection),
        _ => Err(OnboardingIpcError::NotConfirmed),
    }
}

/// Preview an existing installation under the selected workspace, read-only.
#[tauri::command]
fn preview_workspace_import(
    state: State<'_, DesktopState>,
) -> Result<ImportPreview, OnboardingIpcError> {
    let selection = current_selection(&state)?;
    let auth = authorize(&selection)?;
    onboarding::preview_import(&auth, &selection.config_path, &selection.data_dir)
        .map_err(OnboardingIpcError::from)
}

/// Import the selected workspace non-destructively.
#[tauri::command]
fn import_workspace(state: State<'_, DesktopState>) -> Result<ImportOutcome, OnboardingIpcError> {
    let selection = current_selection(&state)?;
    let auth = authorize(&selection)?;
    onboarding::import_workspace(&auth, &selection.config_path, &selection.data_dir)
        .map_err(OnboardingIpcError::from)
}

/// Create a new workspace under the selected root.
#[tauri::command]
fn create_workspace(
    state: State<'_, DesktopState>,
    draft: WorkspaceDraft,
) -> Result<CreateOutcome, OnboardingIpcError> {
    let selection = current_selection(&state)?;
    let auth = authorize(&selection)?;
    onboarding::create_workspace(&auth, &draft, &selection.data_dir)
        .map_err(OnboardingIpcError::from)
}

/// Read back the deferred workspace settings of the selected workspace.
#[tauri::command]
fn read_workspace_settings(
    state: State<'_, DesktopState>,
) -> Result<WorkspaceSettings, OnboardingIpcError> {
    let selection = current_selection(&state)?;
    let auth = authorize(&selection)?;
    onboarding::read_settings(&auth, &selection.config_path).map_err(OnboardingIpcError::from)
}

/// How many migration backups to keep as rollback points when reclaiming space.
/// The most recent backup is the pre-state of the last migration, so one is
/// enough to roll the current configuration back.
const BACKUP_RETENTION: usize = 1;

/// The outcome of a storage reclaim, reported by count and bytes. Backup paths
/// are not sent to the WebView: it needs the freed space and the counts, not the
/// filesystem locations.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct StorageReclaim {
    removed: usize,
    kept: usize,
    skipped: usize,
    freed_bytes: u64,
}

/// Measure workspace storage for the confirmed selection.
///
/// Like the other onboarding commands, this acts only on the natively confirmed
/// selection, never on a path the WebView supplies, and only while that folder
/// is still the authorized workspace. It is read-only.
#[tauri::command]
fn get_storage_overview(
    state: State<'_, DesktopState>,
) -> Result<StorageUsage, OnboardingIpcError> {
    let selection = current_selection(&state)?;
    let auth = authorize(&selection)?;
    // Resolve and confine the paths actually read, at the access boundary, like
    // the onboarding commands. A config or state path that resolves outside the
    // authorized workspace is refused here rather than measured.
    let config_path = auth.authorize_path(&selection.config_path)?;
    let data_dir = auth.authorize_path(&selection.data_dir)?;
    Ok(a2a_core::storage::usage(
        &config_path,
        &data_dir,
        BACKUP_RETENTION,
    ))
}

/// Reclaim old migration backups of the confirmed selection's configuration.
///
/// The target is the selection's own configuration path, confined at selection
/// time; the prune keeps the most recent backup as a rollback point and runs
/// under the configuration writer lock, so it cannot race a migration. The
/// WebView supplies no path and cannot widen the scope.
#[tauri::command]
fn reclaim_storage(state: State<'_, DesktopState>) -> Result<StorageReclaim, OnboardingIpcError> {
    let selection = current_selection(&state)?;
    let auth = authorize(&selection)?;
    // Confine the configuration path at the access boundary before the prune
    // opens it; a path outside the authorized workspace is refused here.
    let config_path = auth.authorize_path(&selection.config_path)?;
    let report = a2a_core::config::prune_migration_backups(&config_path, BACKUP_RETENTION)
        .map_err(|e| OnboardingIpcError::Config {
            message: e.to_string(),
        })?;
    Ok(StorageReclaim {
        removed: report.removed.len(),
        kept: report.kept.len(),
        skipped: report.skipped.len(),
        freed_bytes: report.freed_bytes,
    })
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

/// A typed IPC error for the projects commands. Carrying the daemon's exact
/// error `code` (not only a flattened message) lets the WebView decide, for
/// instance, whether a refused session is safe to reopen and retry, without
/// string-matching a free-text message that could contain a look-alike token.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CommandError {
    Api {
        status: u16,
        code: String,
        message: String,
    },
    Transport {
        message: String,
    },
    Decode {
        message: String,
    },
    Timeout,
}

impl From<ClientError> for CommandError {
    fn from(err: ClientError) -> Self {
        match err {
            ClientError::Api { status, error } => CommandError::Api {
                status,
                code: error.code,
                message: error.message,
            },
            ClientError::Http(e) => CommandError::Transport {
                message: e.to_string(),
            },
            ClientError::Decode(e) => CommandError::Decode {
                message: e.to_string(),
            },
            ClientError::Timeout => CommandError::Timeout,
        }
    }
}

#[tauri::command]
async fn get_preferences(state: State<'_, DesktopState>) -> Result<Preferences, CommandError> {
    client::get_preferences(&state.client, &state.base)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn update_preferences(
    state: State<'_, DesktopState>,
    session_id: String,
    patch: PreferencesPatch,
) -> Result<Preferences, CommandError> {
    client::update_preferences(&state.client, &state.base, &session_id, &patch)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn get_diagnostics(
    state: State<'_, DesktopState>,
) -> Result<DiagnosticsReport, CommandError> {
    client::get_diagnostics(&state.client, &state.base)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn export_workspace(state: State<'_, DesktopState>) -> Result<WorkspaceExport, CommandError> {
    client::export_workspace(&state.client, &state.base)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn list_projects(state: State<'_, DesktopState>) -> Result<Vec<Project>, CommandError> {
    client::list_projects(&state.client, &state.base)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn get_project(state: State<'_, DesktopState>, id: String) -> Result<Project, CommandError> {
    client::get_project(&state.client, &state.base, &id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn create_project(
    state: State<'_, DesktopState>,
    session_id: String,
    input: ProjectInput,
) -> Result<Project, CommandError> {
    client::create_project(&state.client, &state.base, &session_id, &input)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn import_project(
    state: State<'_, DesktopState>,
    session_id: String,
    input: ProjectInput,
) -> Result<Project, CommandError> {
    client::import_project(&state.client, &state.base, &session_id, &input)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn update_project(
    state: State<'_, DesktopState>,
    session_id: String,
    id: String,
    patch: ProjectPatch,
) -> Result<Project, CommandError> {
    client::update_project(&state.client, &state.base, &session_id, &id, &patch)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn delete_project(
    state: State<'_, DesktopState>,
    session_id: String,
    id: String,
) -> Result<(), CommandError> {
    client::delete_project(&state.client, &state.base, &session_id, &id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn validate_project(state: State<'_, DesktopState>, id: String) -> Result<(), CommandError> {
    client::validate_project(&state.client, &state.base, &id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn project_launch_intent(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<LaunchIntent, CommandError> {
    client::project_launch_intent(&state.client, &state.base, &id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_preflight(
    state: State<'_, DesktopState>,
    request: FlowLaunchRequest,
) -> Result<PreflightView, CommandError> {
    client::flow_preflight(&state.client, &state.base, &request)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_dry_run(
    state: State<'_, DesktopState>,
    request: FlowLaunchRequest,
) -> Result<PreflightView, CommandError> {
    client::flow_dry_run(&state.client, &state.base, &request)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_launch(
    state: State<'_, DesktopState>,
    session_id: String,
    request: FlowLaunchRequest,
) -> Result<LaunchOutcome, CommandError> {
    client::flow_launch(&state.client, &state.base, &session_id, &request)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn list_flows(state: State<'_, DesktopState>) -> Result<Vec<FlowRunView>, CommandError> {
    client::list_flows(&state.client, &state.base)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn attach_flow_run(
    state: State<'_, DesktopState>,
    run_id: String,
    run_directory: String,
) -> Result<ReviewCycleView, CommandError> {
    client::attach_run(
        &state.client,
        &state.base,
        &run_id,
        &AttachRequest { run_directory },
    )
    .await
    .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_cycle(
    state: State<'_, DesktopState>,
    run_id: String,
) -> Result<ReviewCycleView, CommandError> {
    client::flow_cycle(&state.client, &state.base, &run_id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_audits(
    state: State<'_, DesktopState>,
    run_id: String,
) -> Result<MultiAuditView, CommandError> {
    client::flow_audits(&state.client, &state.base, &run_id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn conclude_flow(
    state: State<'_, DesktopState>,
    run_id: String,
    target: String,
) -> Result<ConcludeOutcome, CommandError> {
    client::conclude_flow(
        &state.client,
        &state.base,
        &run_id,
        &ConcludeRequest { target },
    )
    .await
    .map_err(CommandError::from)
}

#[tauri::command]
async fn overview(state: State<'_, DesktopState>) -> Result<OverviewView, CommandError> {
    client::overview(&state.client, &state.base)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_events(
    state: State<'_, DesktopState>,
    run_id: String,
) -> Result<RunEventsView, CommandError> {
    client::flow_events(&state.client, &state.base, &run_id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_lifecycle(
    state: State<'_, DesktopState>,
    session_id: String,
    run_id: String,
    command: ControlCommand,
    expected_version: u64,
    reason: Option<String>,
) -> Result<LifecycleActionView, CommandError> {
    // The typed error (its code) tells the UI a stale version from a refused
    // transition or an incomplete reconciliation, so keep CommandError here.
    let name = match command {
        ControlCommand::Pause => "pause",
        ControlCommand::Resume => "resume",
        ControlCommand::Cancel => "cancel",
    };
    client::flow_lifecycle(
        &state.client,
        &state.base,
        &session_id,
        &run_id,
        name,
        &LifecycleRequest {
            expected_version,
            reason,
        },
    )
    .await
    .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_control(
    state: State<'_, DesktopState>,
    run_id: String,
) -> Result<ControlView, CommandError> {
    client::flow_control(&state.client, &state.base, &run_id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_artifacts(
    state: State<'_, DesktopState>,
    run_id: String,
) -> Result<RunArtifactsView, CommandError> {
    client::flow_artifacts(&state.client, &state.base, &run_id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn read_artifact(
    state: State<'_, DesktopState>,
    run_id: String,
    artifact_ref: String,
) -> Result<ArtifactReadView, CommandError> {
    client::read_artifact(&state.client, &state.base, &run_id, &artifact_ref)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn flow_recovery(
    state: State<'_, DesktopState>,
    run_id: String,
) -> Result<RecoveryView, CommandError> {
    client::flow_recovery(&state.client, &state.base, &run_id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn add_worktree(
    state: State<'_, DesktopState>,
    session_id: String,
    id: String,
    input: WorktreeInput,
) -> Result<Worktree, CommandError> {
    client::add_worktree(&state.client, &state.base, &session_id, &id, &input)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
async fn remove_worktree(
    state: State<'_, DesktopState>,
    session_id: String,
    id: String,
    name: String,
    owner: WorktreeOwner,
) -> Result<(), CommandError> {
    client::remove_worktree(&state.client, &state.base, &session_id, &id, &name, &owner)
        .await
        .map_err(CommandError::from)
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
async fn resolve_spec(
    state: State<'_, DesktopState>,
    source: String,
) -> Result<ResolvedSpec, String> {
    client::resolve_spec(&state.client, &state.base, &source)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn attach_spec(
    state: State<'_, DesktopState>,
    session_id: String,
    source: String,
) -> Result<AttachedSpec, String> {
    client::attach_spec(&state.client, &state.base, &session_id, &source)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn get_attached_spec(state: State<'_, DesktopState>) -> Result<AttachedSpecView, String> {
    client::get_attached_spec(&state.client, &state.base)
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
async fn list_skills(state: State<'_, DesktopState>) -> Result<Vec<SkillSummary>, String> {
    client::list_skills(&state.client, &state.base)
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
async fn get_skill(state: State<'_, DesktopState>, id: String) -> Result<SkillDetail, String> {
    client::get_skill(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn import_skill(
    state: State<'_, DesktopState>,
    input: SkillInput,
) -> Result<SkillSummary, String> {
    client::import_skill(&state.client, &state.base, &input)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn set_skill_roles(
    state: State<'_, DesktopState>,
    id: String,
    roles: BTreeSet<Role>,
) -> Result<SkillSummary, String> {
    client::set_skill_roles(&state.client, &state.base, &id, &roles)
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
async fn validate_skill(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<SkillValidation, String> {
    client::validate_skill(&state.client, &state.base, &id)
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
async fn list_tickets(
    state: State<'_, DesktopState>,
    run_id: Option<String>,
) -> Result<Vec<Ticket>, String> {
    client::list_tickets(&state.client, &state.base, run_id.as_deref())
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn get_ticket(state: State<'_, DesktopState>, id: String) -> Result<Ticket, String> {
    client::get_ticket(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn create_ticket(
    state: State<'_, DesktopState>,
    input: TicketInput,
) -> Result<Ticket, String> {
    client::create_ticket(&state.client, &state.base, &input)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn update_ticket(
    state: State<'_, DesktopState>,
    id: String,
    patch: TicketPatch,
) -> Result<Ticket, String> {
    client::update_ticket(&state.client, &state.base, &id, &patch)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn delete_ticket(state: State<'_, DesktopState>, id: String) -> Result<(), String> {
    client::delete_ticket(&state.client, &state.base, &id)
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

#[tauri::command]
async fn list_hosts(state: State<'_, DesktopState>) -> Result<Vec<HostView>, String> {
    client::list_hosts(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn get_host(state: State<'_, DesktopState>, id: String) -> Result<HostView, String> {
    client::get_host(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn create_host(state: State<'_, DesktopState>, input: HostInput) -> Result<HostView, String> {
    client::create_host(&state.client, &state.base, &input)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn update_host(
    state: State<'_, DesktopState>,
    patch: HostPatch,
    id: String,
) -> Result<HostView, String> {
    client::update_host(&state.client, &state.base, &id, &patch)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn test_host(state: State<'_, DesktopState>, id: String) -> Result<HostView, String> {
    client::test_host(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn host_sessions(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<Vec<ExecSession>, String> {
    client::host_sessions(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn list_sessions(state: State<'_, DesktopState>) -> Result<Vec<ExecSession>, String> {
    client::list_sessions(&state.client, &state.base)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn get_session(state: State<'_, DesktopState>, id: String) -> Result<ExecSession, String> {
    client::get_session(&state.client, &state.base, &id)
        .await
        .map_err(to_message)
}

#[tauri::command]
async fn session_logs(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<SessionLogView, String> {
    client::session_logs(&state.client, &state.base, &id)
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
        .plugin(tauri_plugin_dialog::init())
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
            get_preferences,
            update_preferences,
            get_diagnostics,
            export_workspace,
            send_command,
            events_since,
            resolve_spec,
            attach_spec,
            get_attached_spec,
            list_engine_types,
            list_engines,
            create_engine,
            update_engine,
            test_engine,
            get_role_assignments,
            set_role_assignments,
            list_skills,
            get_skill,
            import_skill,
            set_skill_roles,
            validate_skill,
            list_workflows,
            get_workflow,
            import_workflow,
            list_workflow_versions,
            add_workflow_version,
            validate_workflow,
            list_projects,
            get_project,
            create_project,
            import_project,
            update_project,
            delete_project,
            validate_project,
            project_launch_intent,
            flow_preflight,
            flow_dry_run,
            flow_launch,
            list_flows,
            attach_flow_run,
            flow_cycle,
            flow_audits,
            conclude_flow,
            overview,
            flow_events,
            flow_artifacts,
            read_artifact,
            flow_lifecycle,
            flow_control,
            flow_recovery,
            confirm_workspace_folder,
            add_worktree,
            remove_worktree,
            list_tickets,
            get_ticket,
            create_ticket,
            update_ticket,
            delete_ticket,
            list_hosts,
            get_host,
            create_host,
            update_host,
            test_host,
            host_sessions,
            list_sessions,
            get_session,
            session_logs,
            select_workspace_target,
            preview_workspace_import,
            import_workspace,
            create_workspace,
            read_workspace_settings,
            get_storage_overview,
            reclaim_storage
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

    // Start a real daemon on a given configuration and serve it on a loopback
    // port, returning its base URL. The daemon replays the journal under
    // `config.data_dir` on startup, so this also proves the workspace opens.
    async fn spawn_daemon_on(config: DaemonConfig) -> String {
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

    async fn spawn_daemon() -> String {
        let dir = std::env::temp_dir().join(format!("a2a-shell-it-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        spawn_daemon_on(DaemonConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            data_dir: dir,
            allowed_root: None,
            worktrees_root: None,
        })
        .await
    }

    // Serve a daemon seeded for a valid launch and return its base URL with the
    // facts a launch request pins. The seeding sets fresh host capacity, which
    // no HTTP route can do, so a nominal launch is only reachable this way.
    async fn spawn_seeded_daemon() -> (String, a2a_daemon::state::test_support::SeededLaunch) {
        let seeded = a2a_daemon::state::test_support::seeded();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = seeded.app.clone();
        tokio::spawn(async move {
            axum::serve(listener, a2a_daemon::api::router(state))
                .await
                .unwrap();
        });
        (format!("http://{addr}"), seeded)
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
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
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

    // The New Flow IPC commands reach the daemon: listing is empty on a fresh
    // daemon, a dry run of an unknown project refuses with a typed reason and
    // writes nothing (CA-02), and a launch of that same config is refused across
    // the boundary as a decoded outcome, not a transport error, leaving the
    // listing empty.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn flow_ipc_commands_reach_the_daemon_without_effect() {
        let base = spawn_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let flows: Vec<FlowRunView> = serde_json::from_value(body_json(
            invoke(&webview, "list_flows", json!({})).unwrap(),
        ))
        .unwrap();
        assert!(flows.is_empty());

        let request = json!({
            "project_id": "ghost",
            "spec_source": "",
            "review_mode": "single",
            "decomposition": "us",
            "host_id": "none",
            "template_id": "none",
            "template_revision": 1,
            "manifest_sha256": "",
            "roles": {},
        });
        let view: PreflightView = serde_json::from_value(body_json(
            invoke(&webview, "flow_dry_run", json!({ "request": request })).unwrap(),
        ))
        .unwrap();
        assert!(!view.ok);
        assert!(view
            .failures
            .iter()
            .any(|f| f.code == a2a_core::flow_launch::FailureCode::ProjectInvalid));

        // Start the flow through IPC. The daemon refuses with 409; the client
        // decodes the body into an outcome instead of failing the command.
        let handshake: SessionHandshake = serde_json::from_value(body_json(
            invoke(&webview, "open_session", json!({})).unwrap(),
        ))
        .unwrap();
        let outcome: LaunchOutcome = serde_json::from_value(body_json(
            invoke(
                &webview,
                "flow_launch",
                json!({ "sessionId": handshake.session_id, "request": request }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert!(!outcome.launched);
        assert!(outcome.run.is_none());
        assert!(outcome
            .preflight
            .expect("a refused launch carries its preflight")
            .failures
            .iter()
            .any(|f| f.code == a2a_core::flow_launch::FailureCode::ProjectInvalid));

        let after: Vec<FlowRunView> = serde_json::from_value(body_json(
            invoke(&webview, "list_flows", json!({})).unwrap(),
        ))
        .unwrap();
        assert!(after.is_empty());
    }

    // A fully valid launch driven through the New Flow IPC commands: a passing
    // dry run, then Start carrying the confirmation, and the run then surfaces
    // in Active Flows (CA-03), all across the real command boundary.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_valid_launch_through_ipc_appears_in_active_flows() {
        let (base, seeded) = spawn_seeded_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let request =
            serde_json::to_value(seeded.request(std::collections::BTreeMap::new(), None)).unwrap();
        let dry =
            body_json(invoke(&webview, "flow_dry_run", json!({ "request": request })).unwrap());
        assert!(dry["ok"].as_bool().unwrap(), "dry run should pass: {dry}");

        // Start carries the captured resolution as prepared_source.
        let mut launch_request = request.clone();
        launch_request["prepared_source"] = dry["resolved_source"].clone();
        let handshake: SessionHandshake = serde_json::from_value(body_json(
            invoke(&webview, "open_session", json!({})).unwrap(),
        ))
        .unwrap();
        let outcome = body_json(
            invoke(
                &webview,
                "flow_launch",
                json!({ "sessionId": handshake.session_id, "request": launch_request }),
            )
            .unwrap(),
        );
        assert!(
            outcome["launched"].as_bool().unwrap(),
            "launch should succeed: {outcome}"
        );
        let run_id = outcome["run"]["run_id"].as_str().unwrap().to_string();

        let flows = body_json(invoke(&webview, "list_flows", json!({})).unwrap());
        assert!(flows
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["run_id"].as_str() == Some(run_id.as_str())));

        // The review-cycle commands cross the IPC boundary for the launched run.
        // Before any attachment the cycle reads as unattached but supported, and
        // attach and conclude surface typed command errors instead of panicking.
        let cycle: ReviewCycleView = serde_json::from_value(body_json(
            invoke(&webview, "flow_cycle", json!({ "runId": run_id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(cycle.app_run_id, run_id);
        assert!(!cycle.attached);
        assert!(cycle.supported);

        // The multi-audit projection crosses the same boundary: this run is
        // single/us, so it reads as unattached and not multi-supported.
        let audits: MultiAuditView = serde_json::from_value(body_json(
            invoke(&webview, "flow_audits", json!({ "runId": run_id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(audits.app_run_id, run_id);
        assert!(!audits.attached);
        assert!(!audits.supported);
        assert!(audits.rounds.is_empty());

        let attach_err = invoke(
            &webview,
            "attach_flow_run",
            json!({ "runId": run_id, "runDirectory": "/nonexistent/a2a-canonical" }),
        )
        .unwrap_err();
        assert!(
            attach_err.get("kind").is_some(),
            "typed error: {attach_err}"
        );

        let conclude_err = invoke(
            &webview,
            "conclude_flow",
            json!({ "runId": run_id, "target": "doc-013" }),
        )
        .unwrap_err();
        assert!(
            conclude_err.get("kind").is_some(),
            "typed error: {conclude_err}"
        );

        // A2A-US-014: the Overview and run-read commands cross the IPC boundary.
        // The launched run is openable from the Overview; before attachment the
        // run reads are empty or unavailable, never a panic (CA-02/CA-03).
        let overview: OverviewView =
            serde_json::from_value(body_json(invoke(&webview, "overview", json!({})).unwrap()))
                .unwrap();
        assert!(overview.recent.iter().any(|r| r.run_id == run_id));
        assert_eq!(overview.edition.name, "Local");

        let events: RunEventsView = serde_json::from_value(body_json(
            invoke(&webview, "flow_events", json!({ "runId": run_id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(events.app_run_id, run_id);
        assert!(!events.attached);

        let artifacts: RunArtifactsView = serde_json::from_value(body_json(
            invoke(&webview, "flow_artifacts", json!({ "runId": run_id })).unwrap(),
        ))
        .unwrap();
        assert!(!artifacts.attached);

        let read: ArtifactReadView = serde_json::from_value(body_json(
            invoke(
                &webview,
                "read_artifact",
                json!({ "runId": run_id, "artifactRef": "state.json" }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(read.kind, "unavailable");
        seeded.cleanup();
    }

    // The lifecycle, control and recovery commands cross the IPC boundary for a
    // launched run: pause commits and is readable, a stale version is a typed
    // refusal, and the control and recovery reads return their typed views.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lifecycle_and_recovery_ipc_commands_drive_the_daemon() {
        let (base, seeded) = spawn_seeded_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let request =
            serde_json::to_value(seeded.request(std::collections::BTreeMap::new(), None)).unwrap();
        let dry =
            body_json(invoke(&webview, "flow_dry_run", json!({ "request": request })).unwrap());
        let mut launch_request = request.clone();
        launch_request["prepared_source"] = dry["resolved_source"].clone();
        let handshake: SessionHandshake = serde_json::from_value(body_json(
            invoke(&webview, "open_session", json!({})).unwrap(),
        ))
        .unwrap();
        let outcome = body_json(
            invoke(
                &webview,
                "flow_launch",
                json!({ "sessionId": handshake.session_id, "request": launch_request }),
            )
            .unwrap(),
        );
        let run_id = outcome["run"]["run_id"].as_str().unwrap().to_string();

        // Pause commits one durable action at the next version.
        let paused: LifecycleActionView = serde_json::from_value(body_json(
            invoke(
                &webview,
                "flow_lifecycle",
                json!({
                    "sessionId": handshake.session_id,
                    "runId": run_id,
                    "command": "pause",
                    "expectedVersion": 1,
                    "reason": null,
                }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(paused.state, a2a_core::workflow::FlowState::Paused);
        assert_eq!(paused.applicable_at_cursor, 2);

        // Re-issuing at the old version is a typed stale refusal.
        let stale = invoke(
            &webview,
            "flow_lifecycle",
            json!({
                "sessionId": handshake.session_id,
                "runId": run_id,
                "command": "resume",
                "expectedVersion": 1,
                "reason": null,
            }),
        )
        .unwrap_err();
        assert_eq!(
            stale["code"].as_str(),
            Some("stale"),
            "typed stale: {stale}"
        );

        // The control read returns its typed view; an unattached run has no
        // applicable action for a coordinator to honor.
        let control: ControlView = serde_json::from_value(body_json(
            invoke(&webview, "flow_control", json!({ "runId": run_id })).unwrap(),
        ))
        .unwrap();
        assert!(control.no_applicable_action);

        // The recovery read reports the restored paused state for the run.
        let recovery: RecoveryView = serde_json::from_value(body_json(
            invoke(&webview, "flow_recovery", json!({ "runId": run_id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(recovery.state, a2a_core::workflow::FlowState::Paused);
        assert_eq!(recovery.run_id, run_id);
        seeded.cleanup();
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

    // The spec IPC commands reach the daemon across the real wire: resolve
    // returns a preview, attach stores it under a session, and the read-back
    // reflects it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ipc_spec_commands_resolve_attach_and_read() {
        let base = spawn_daemon().await;

        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");

        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let dir = std::env::temp_dir().join(format!("a2a-shell-spec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let spec = dir.join("spec.md");
        std::fs::write(&spec, b"# Shell Spec\n\nbody line\n").unwrap();
        let source = spec.to_string_lossy().to_string();

        let resolved: ResolvedSpec = serde_json::from_value(body_json(
            invoke(&webview, "resolve_spec", json!({ "source": source })).unwrap(),
        ))
        .unwrap();
        assert_eq!(resolved.title, "Shell Spec");
        assert!(resolved.preview.excerpt.contains("body line"));

        let handshake: SessionHandshake = serde_json::from_value(body_json(
            invoke(&webview, "open_session", json!({})).unwrap(),
        ))
        .unwrap();

        let attached: AttachedSpec = serde_json::from_value(body_json(
            invoke(
                &webview,
                "attach_spec",
                json!({ "sessionId": handshake.session_id, "source": source }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(attached.title, "Shell Spec");

        let view: AttachedSpecView = serde_json::from_value(body_json(
            invoke(&webview, "get_attached_spec", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(view.attached.unwrap().source, source);

        std::fs::remove_dir_all(&dir).ok();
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
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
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

    // The skills IPC commands reach the daemon across the real boundary: import
    // a skill, bind it to a role, validate it, then read catalog and detail.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skills_ipc_commands_drive_the_daemon() {
        let base = spawn_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let created: serde_json::Value = body_json(
            invoke(
                &webview,
                "import_skill",
                json!({ "input": {
                    "name": "review-spec",
                    "version": "2.0",
                    "provenance": { "origin": "local", "reference": "SKILL.md" },
                    "description": "review against the spec",
                    "content": "# Review\n\nFollow the pinned specification.\n"
                }}),
            )
            .unwrap(),
        );
        assert_eq!(created["status"], "pending");
        let id = created["id"].as_str().unwrap().to_string();

        let bound: serde_json::Value = body_json(
            invoke(
                &webview,
                "set_skill_roles",
                json!({ "id": id, "roles": ["implementer"] }),
            )
            .unwrap(),
        );
        assert_eq!(bound["roles"], json!(["implementer"]));

        let verdict: serde_json::Value =
            body_json(invoke(&webview, "validate_skill", json!({ "id": id })).unwrap());
        assert_eq!(verdict["status"], "validated");

        let listed: Vec<serde_json::Value> =
            body_json(invoke(&webview, "list_skills", json!({})).unwrap())
                .as_array()
                .unwrap()
                .clone();
        assert!(listed.iter().any(|s| s["id"] == json!(id)));

        // The bounded detail read returns the body.
        let detail: serde_json::Value =
            body_json(invoke(&webview, "get_skill", json!({ "id": id })).unwrap());
        assert!(detail["content"].as_str().unwrap().contains("# Review"));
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
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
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

    // The ticket IPC commands reach the daemon across the real wire: create,
    // state change, dependency read, list, a refused cycle and delete all drive
    // the router and its store through the registered commands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ipc_ticket_commands_crud_through_the_daemon() {
        use a2a_core::tickets::{Ticket, TicketState};

        let base = spawn_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        // create reaches the store and assigns an id, defaulting to Todo.
        let created: Ticket = serde_json::from_value(body_json(
            invoke(
                &webview,
                "create_ticket",
                json!({ "input": { "title": "base" } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(created.state, TicketState::Todo);

        // a dependent ticket records and exposes its prerequisite.
        let dep: Ticket = serde_json::from_value(body_json(
            invoke(
                &webview,
                "create_ticket",
                json!({ "input": { "title": "dependent", "deps": [created.id] } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(dep.deps, vec![created.id.clone()]);

        // a state change crosses the boundary and is read back.
        let moved: Ticket = serde_json::from_value(body_json(
            invoke(
                &webview,
                "update_ticket",
                json!({ "id": created.id, "patch": { "state": "in_progress" } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(moved.state, TicketState::InProgress);

        // get_ticket crosses the registered handler and reads the mutation back.
        let fetched: Ticket = serde_json::from_value(body_json(
            invoke(&webview, "get_ticket", json!({ "id": created.id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(fetched.id, created.id);
        assert_eq!(fetched.state, TicketState::InProgress);

        let all: Vec<Ticket> = serde_json::from_value(body_json(
            invoke(&webview, "list_tickets", json!({ "runId": null })).unwrap(),
        ))
        .unwrap();
        assert_eq!(all.len(), 2);

        // a cyclic update is refused through the IPC error channel.
        let refusal = invoke(
            &webview,
            "update_ticket",
            json!({ "id": created.id, "patch": { "deps": [dep.id] } }),
        )
        .unwrap_err();
        assert!(refusal.to_string().contains("dependency_cycle"));

        // delete the leaf, then the base; the store ends empty.
        invoke(&webview, "delete_ticket", json!({ "id": dep.id })).unwrap();
        invoke(&webview, "delete_ticket", json!({ "id": created.id })).unwrap();
        let empty: Vec<Ticket> = serde_json::from_value(body_json(
            invoke(&webview, "list_tickets", json!({ "runId": null })).unwrap(),
        ))
        .unwrap();
        assert!(empty.is_empty());
    }

    /// Serve a daemon with one Herdr host and an injected transport carrying one
    /// in-scope and one foreign terminal, returning the base URL and host id.
    async fn spawn_exec_daemon() -> (String, String) {
        use a2a_core::event_log::FileEventLog;
        use a2a_core::hosts::{Executor, HostKind};
        use a2a_core::sessions::TerminalObservation;
        use a2a_core::workflow::Engine;
        use a2a_daemon::herdr::MemoryHerdr;
        use a2a_daemon::hosts_store::HostsStore;
        use a2a_daemon::sessions_store::SessionsStore;
        use std::collections::BTreeMap;
        use std::sync::Arc;

        let dir = std::env::temp_dir().join(format!("a2a-shell-exec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let opened = FileEventLog::open(&dir).unwrap();
        let engine = Engine::replay(&opened.events).unwrap();
        let hosts = HostsStore::open(&dir).unwrap();
        let host = hosts
            .create(HostInput {
                name: "Local".to_string(),
                kind: HostKind::Local,
                executor: Executor::Herdr,
                address: "This device".to_string(),
                os: Some("Linux".to_string()),
                worktrees_root: "/ws/wt".to_string(),
                concurrency_limit: 4,
                a2a_scope: Some("A2A-US-011".to_string()),
            })
            .unwrap();
        let labels = |us: &str| {
            let mut m = BTreeMap::new();
            m.insert("a2a.us".to_string(), us.to_string());
            m.insert("a2a.engine".to_string(), "claude".to_string());
            m
        };
        let mk = |addr: &str, us: &str| TerminalObservation {
            terminal_address: addr.to_string(),
            labels: labels(us),
            finished: false,
            exit_reason: None,
            agent_word: Some("working".to_string()),
            worktree: Some("/ws/wt/a2a-us-011".to_string()),
        };
        let herdr = MemoryHerdr::reachable(
            "0.1.23",
            vec![mk("t1", "A2A-US-011"), mk("t2", "A2A-US-010")],
        )
        .with_screen(
            "t1",
            "TOKEN=sk-abcdef0123456789ABCDEF\ncargo test running\n",
        );
        let state = a2a_daemon::AppState::with_execution(
            engine,
            Arc::new(opened.log),
            hosts,
            SessionsStore::open(&dir).unwrap(),
            Arc::new(herdr),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, a2a_daemon::api::router(state))
                .await
                .unwrap();
        });
        (format!("http://{addr}"), host.id)
    }

    // The execution IPC commands reach the daemon across the real boundary: a
    // host test records reachability, the session inventory keeps only in-scope
    // terminals, a log read is redacted, and a foreign terminal is refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn execution_ipc_commands_drive_the_daemon() {
        let (base, host_id) = spawn_exec_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let tested: HostView = serde_json::from_value(body_json(
            invoke(&webview, "test_host", json!({ "id": host_id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(tested.host.executor_version.as_deref(), Some("0.1.23"));

        let sessions: Vec<ExecSession> = serde_json::from_value(body_json(
            invoke(&webview, "host_sessions", json!({ "id": host_id })).unwrap(),
        ))
        .unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, format!("{host_id}:t1"));

        // The cross-host session list and one-session fetch honour the same
        // scope: only the in-scope terminal is visible.
        let all: Vec<ExecSession> = serde_json::from_value(body_json(
            invoke(&webview, "list_sessions", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, format!("{host_id}:t1"));
        let one: ExecSession = serde_json::from_value(body_json(
            invoke(
                &webview,
                "get_session",
                json!({ "id": format!("{host_id}:t1") }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(one.model.as_deref(), None);
        assert_eq!(one.engine.as_deref(), Some("claude"));

        let log: SessionLogView = serde_json::from_value(body_json(
            invoke(
                &webview,
                "session_logs",
                json!({ "id": format!("{host_id}:t1") }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert!(log.text.contains("cargo test running"));
        assert!(!log.text.contains("sk-abcdef0123456789ABCDEF"));

        // The foreign terminal has no session, so it is refused by both the
        // one-session fetch and the log read.
        let refused_get = invoke(
            &webview,
            "get_session",
            json!({ "id": format!("{host_id}:t2") }),
        )
        .unwrap_err();
        assert!(refused_get.to_string().contains("unknown_session"));
        let refused = invoke(
            &webview,
            "session_logs",
            json!({ "id": format!("{host_id}:t2") }),
        )
        .unwrap_err();
        assert!(refused.to_string().contains("unknown_session"));
    }

    fn init_repo(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap()
                .status
                .success());
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("README.md"), b"seed\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "seed"]);
    }

    // The onboarding IPC commands run entirely in the desktop process, with no
    // daemon route: a command without a native selection is refused, a
    // selection drives a real create against the filesystem, and the resulting
    // workspace is then previewed for import and read back, all through the
    // registered commands over the real IPC boundary.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn onboarding_ipc_creates_selects_and_previews_a_workspace() {
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: DEFAULT_BASE.to_string(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let root = std::env::temp_dir().join(format!("a2a-onb-ipc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        init_repo(&root.join("repo"));
        let repo = root.join("repo").to_string_lossy().to_string();

        // Without a native selection, a file operation is refused as such.
        let err = invoke(&webview, "preview_workspace_import", json!({})).unwrap_err();
        assert_eq!(err["kind"], "no_selection");

        // Selecting a folder that was not confirmed natively is refused before
        // anything about it is memorized or read.
        let refused = invoke(
            &webview,
            "select_workspace_target",
            json!({ "path": root.to_string_lossy(), "mode": "create" }),
        )
        .unwrap_err();
        assert_eq!(refused["kind"], "not_confirmed");

        // Confirming the folder natively, then selecting it for creation,
        // reports no existing config.
        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": root.to_string_lossy() }),
        )
        .unwrap();
        let info: SelectionInfo = serde_json::from_value(body_json(
            invoke(
                &webview,
                "select_workspace_target",
                json!({ "path": root.to_string_lossy(), "mode": "create" }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert!(!info.config_exists);

        // Creating writes the configuration and the first project on disk.
        let draft = json!({ "draft": {
            "name": "My Workspace",
            "execution": { "kind": "local" },
            "spec_provider": "Local Markdown",
            "tracker": "None",
            "implementer": "Claude Code",
            "auditor": "Codex",
            "first_project": {
                "name": "First Project",
                "repository": repo,
                "base_branch": "main",
                "story_prefix": "APP-US"
            }
        }});
        let outcome: CreateOutcome = serde_json::from_value(body_json(
            invoke(&webview, "create_workspace", draft).unwrap(),
        ))
        .unwrap();
        assert_eq!(outcome.project.name, "First Project");
        assert!(outcome.config_path.is_file());

        // Re-selecting the same root for import now sees the config, and the
        // read-only preview reports the project that was just persisted.
        let info: SelectionInfo = serde_json::from_value(body_json(
            invoke(
                &webview,
                "select_workspace_target",
                json!({ "path": root.to_string_lossy(), "mode": "import" }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert!(info.config_exists);
        let preview: ImportPreview = serde_json::from_value(body_json(
            invoke(&webview, "preview_workspace_import", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(preview.projects_count, 1);
        assert!(!preview.migration_needed);

        // The deferred settings are read back through the same boundary.
        let settings: WorkspaceSettings = serde_json::from_value(body_json(
            invoke(&webview, "read_workspace_settings", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(settings.implementer.as_deref(), Some("Claude Code"));

        std::fs::remove_dir_all(&root).ok();
    }

    // CA-01 open and CA-02 resume proven end to end through the real IPC
    // commands and a real daemon: create without an override, then start a
    // daemon on the created workspace and confirm the first project is listed;
    // seed a flow in an isolated installation, import it through the command,
    // then start a daemon on it and confirm the state and cursor resume while
    // the journal is left untouched.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn onboarding_ipc_create_opens_in_daemon_and_import_resumes() {
        use a2a_core::event_log::{EventStore, FileEventLog};
        use a2a_core::workflow::{Command, Engine, FlowState};

        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: DEFAULT_BASE.to_string(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        // CA-01: create a workspace with no override, then open it in a daemon.
        let root = std::env::temp_dir().join(format!("a2a-onb-open-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        init_repo(&root.join("repo"));
        let repo = root.join("repo").to_string_lossy().to_string();
        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": root.to_string_lossy() }),
        )
        .unwrap();
        invoke(
            &webview,
            "select_workspace_target",
            json!({ "path": root.to_string_lossy(), "mode": "create" }),
        )
        .unwrap();
        let created: CreateOutcome = serde_json::from_value(body_json(
            invoke(
                &webview,
                "create_workspace",
                json!({ "draft": {
                    "name": "Studio",
                    "execution": { "kind": "local" },
                    "spec_provider": "Local Markdown",
                    "tracker": "None",
                    "implementer": "Claude Code",
                    "auditor": "Codex",
                    "first_project": { "name": "First Project", "repository": repo, "base_branch": "main", "story_prefix": "APP-US" }
                }}),
            )
            .unwrap(),
        ))
        .unwrap();

        let base = spawn_daemon_on(DaemonConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            data_dir: created.data_dir.clone(),
            allowed_root: Some(root.clone()),
            worktrees_root: Some(root.join("worktrees")),
        })
        .await;
        let listed = client::list_projects(&local_client(), &base).await.unwrap();
        assert!(
            listed.iter().any(|p| p.name == "First Project"),
            "the created project is listed by the daemon opened on the workspace"
        );

        // A config outside the selection is refused before its content is read.
        let outside = std::env::temp_dir().join(format!("a2a-onb-out-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("config.yaml"), b"version: 1\n").unwrap();
        let refused = invoke(
            &webview,
            "select_workspace_target",
            json!({ "path": root.to_string_lossy(), "mode": "import", "configPath": outside.join("config.yaml").to_string_lossy() }),
        )
        .unwrap_err();
        assert_eq!(refused["kind"], "outside_workspace");

        // CA-02: an isolated installation with a started flow, imported through
        // the command, then resumed by a daemon opened on it.
        let ws = std::env::temp_dir().join(format!("a2a-onb-resume-{}", uuid::Uuid::new_v4()));
        let a2a = ws.join(".a2a");
        let data_dir = a2a.join("daemon-state");
        std::fs::create_dir_all(&data_dir).unwrap();
        let ws = ws.canonicalize().unwrap();
        let a2a = ws.join(".a2a");
        let data_dir = a2a.join("daemon-state");
        std::fs::write(
            a2a.join("config.yaml"),
            format!(
                "version: 1\nworkspace:\n  root: {ws}\n  worktrees: {ws}/worktrees\n  a2a: {a2a}\n  workflows: {a2a}/workflows\n",
                ws = ws.display(),
                a2a = a2a.display()
            ),
        )
        .unwrap();
        // Seed a two-step flow in the isolated state directory.
        let mut engine = Engine::new();
        let opened = FileEventLog::open(&data_dir).unwrap();
        let seeded_cursor = {
            let mut cursor = 0;
            for command in [Command::Start, Command::Pause] {
                let event = engine.prepare(command, 0).unwrap();
                opened.log.append(&event).unwrap();
                engine.commit(&event).unwrap();
                cursor = event.seq;
            }
            cursor
        };
        drop(opened);
        let journal = data_dir.join("events.jsonl");
        let before = std::fs::read(&journal).unwrap();

        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": ws.to_string_lossy() }),
        )
        .unwrap();
        invoke(
            &webview,
            "select_workspace_target",
            json!({ "path": ws.to_string_lossy(), "mode": "import" }),
        )
        .unwrap();
        let outcome: ImportOutcome = serde_json::from_value(body_json(
            invoke(&webview, "import_workspace", json!({})).unwrap(),
        ))
        .unwrap();
        assert!(!outcome.migrated);
        // The import does not rewrite the journal.
        assert_eq!(std::fs::read(&journal).unwrap(), before);

        // Open the daemon the way the operator would: resolve the daemon
        // configuration from the imported config itself, so the resume proves
        // the same paths the resolver yields are the ones that open.
        let resolved = DaemonConfig::resolve(
            EnvInputs {
                addr: Some("127.0.0.1:0".into()),
                data_dir: None,
                config_path: None,
            },
            &outcome.config_path,
            &outcome.data_dir,
        )
        .unwrap();
        assert_eq!(resolved.data_dir, outcome.data_dir);
        assert_eq!(resolved.allowed_root.as_deref(), Some(ws.as_path()));
        let resume_base = spawn_daemon_on(resolved).await;
        let view = client::get_state(&local_client(), &resume_base)
            .await
            .unwrap();
        assert_eq!(view.cursor, seeded_cursor, "the preserved cursor resumes");
        assert_eq!(
            view.state,
            FlowState::Paused,
            "the paused flow resumes in its paused state"
        );
        let events = client::events_since(&local_client(), &resume_base, 0)
            .await
            .unwrap();
        assert_eq!(events.last().map(|e| e.seq), Some(seeded_cursor));

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
        std::fs::remove_dir_all(&ws).ok();
    }

    // The native confirmation gates the selection across its whole lifecycle:
    // an approval opens the operations; confirming a different folder makes the
    // earlier selection unusable; a decline clears the selection context; and a
    // later approval reopens it. The decision stands in for the native dialog.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_declined_native_confirmation_records_no_usable_selection() {
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: DEFAULT_BASE.to_string(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(false)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        // An existing workspace at A, so a preview is possible once confirmed.
        let dir_a = std::env::temp_dir().join(format!("a2a-onb-a-{}", uuid::Uuid::new_v4()));
        let a2a = dir_a.join(".a2a");
        std::fs::create_dir_all(&a2a).unwrap();
        let dir_a = dir_a.canonicalize().unwrap();
        let a2a = dir_a.join(".a2a");
        std::fs::write(
            a2a.join("config.yaml"),
            format!(
                "version: 1\nworkspace:\n  root: {a}\n  worktrees: {a}/worktrees\n  a2a: {a}/.a2a\n  workflows: {a}/.a2a/workflows\n",
                a = dir_a.display()
            ),
        )
        .unwrap();
        let dir_b = std::env::temp_dir().join(format!("a2a-onb-b-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir_b).unwrap();
        let dir_b = dir_b.canonicalize().unwrap();

        // Declined to begin with: the confirmation is refused, nothing usable.
        let declined = invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": dir_a.to_string_lossy() }),
        )
        .unwrap_err();
        assert_eq!(declined["kind"], "not_confirmed");

        // The operator approves A: the selection opens and a preview succeeds.
        *app.state::<DesktopState>().confirmer.lock().unwrap() = Confirmer::Fixed(true);
        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": dir_a.to_string_lossy() }),
        )
        .unwrap();
        invoke(
            &webview,
            "select_workspace_target",
            json!({ "path": dir_a.to_string_lossy(), "mode": "import" }),
        )
        .unwrap();
        assert!(invoke(&webview, "preview_workspace_import", json!({})).is_ok());

        // Confirming a different folder B makes the earlier A selection unusable,
        // because access is tied to the currently confirmed folder.
        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": dir_b.to_string_lossy() }),
        )
        .unwrap();
        let stale = invoke(&webview, "preview_workspace_import", json!({})).unwrap_err();
        assert_eq!(stale["kind"], "not_confirmed");

        // A cancelled confirmation clears the selection context entirely.
        *app.state::<DesktopState>().confirmer.lock().unwrap() = Confirmer::Fixed(false);
        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": dir_a.to_string_lossy() }),
        )
        .unwrap_err();
        let cleared = invoke(&webview, "preview_workspace_import", json!({})).unwrap_err();
        assert_eq!(cleared["kind"], "no_selection");

        std::fs::remove_dir_all(&dir_a).ok();
        std::fs::remove_dir_all(&dir_b).ok();
    }

    // The effective data directory of an import honors an external
    // `A2AD_DATA_DIR` the operator set, and authorizes that one directory even
    // outside the root; with no override it stays inside the root, unapproved.
    #[test]
    fn import_data_dir_honors_and_authorizes_an_external_override() {
        let root = std::env::temp_dir().join(format!("a2a-onb-ovr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let config_path = root.join(".a2a").join("config.yaml");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(
            &config_path,
            format!(
                "version: 1\nworkspace:\n  root: {root}\n  worktrees: {root}/worktrees\n  a2a: {root}/.a2a\n  workflows: {root}/.a2a/workflows\n",
                root = root.display()
            ),
        )
        .unwrap();

        let external = std::env::temp_dir().join(format!("a2a-onb-ext-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&external).unwrap();
        let external = external.canonicalize().unwrap();
        let (data_dir, approved) = resolve_import_data_dir(
            &root,
            &config_path,
            Some(external.to_string_lossy().into_owned()),
        )
        .unwrap();
        assert_eq!(data_dir, external, "the operator override is honored");
        assert_eq!(
            approved.as_deref(),
            Some(external.as_path()),
            "the external override directory is the one authorized"
        );

        let (within, approved_none) = resolve_import_data_dir(&root, &config_path, None).unwrap();
        assert!(
            within.starts_with(&root),
            "with no override the data directory stays within the root"
        );
        assert!(
            approved_none.is_none(),
            "no external directory is authorized without an override"
        );

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&external).ok();
    }

    // CA-02 with migration: a legacy installation with a started flow, imported
    // through the command, migrates its configuration with a backup while
    // leaving the journal untouched, and a daemon opened on the resolved,
    // migrated configuration resumes the preserved state and cursor.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn onboarding_ipc_import_migrates_then_resumes() {
        use a2a_core::event_log::{EventStore, FileEventLog};
        use a2a_core::workflow::{Command, Engine, FlowState};

        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: DEFAULT_BASE.to_string(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        let ws = std::env::temp_dir().join(format!("a2a-onb-migr-{}", uuid::Uuid::new_v4()));
        let a2a = ws.join(".a2a");
        let data_dir = a2a.join("daemon-state");
        std::fs::create_dir_all(&data_dir).unwrap();
        let ws = ws.canonicalize().unwrap();
        let a2a = ws.join(".a2a");
        let data_dir = a2a.join("daemon-state");
        // A legacy document with no version: import must migrate it.
        std::fs::write(
            a2a.join("config.yaml"),
            format!(
                "workspace:\n  root: {ws}\n  worktrees: {ws}/worktrees\n  a2a: {a2a}\n  workflows: {a2a}/workflows\n",
                ws = ws.display(),
                a2a = a2a.display()
            ),
        )
        .unwrap();
        let mut engine = Engine::new();
        let opened = FileEventLog::open(&data_dir).unwrap();
        let seeded_cursor = {
            let mut cursor = 0;
            for command in [Command::Start, Command::Pause] {
                let event = engine.prepare(command, 0).unwrap();
                opened.log.append(&event).unwrap();
                engine.commit(&event).unwrap();
                cursor = event.seq;
            }
            cursor
        };
        drop(opened);
        let journal = data_dir.join("events.jsonl");
        let before = std::fs::read(&journal).unwrap();

        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": ws.to_string_lossy() }),
        )
        .unwrap();
        invoke(
            &webview,
            "select_workspace_target",
            json!({ "path": ws.to_string_lossy(), "mode": "import" }),
        )
        .unwrap();
        let outcome: ImportOutcome = serde_json::from_value(body_json(
            invoke(&webview, "import_workspace", json!({})).unwrap(),
        ))
        .unwrap();
        assert!(outcome.migrated, "a legacy config is migrated on import");
        let backup = outcome.backup_path.expect("migration keeps a backup");
        assert!(std::path::Path::new(&backup).is_file());
        // The migration rewrites the configuration, not the journal.
        assert_eq!(std::fs::read(&journal).unwrap(), before);

        let resolved = DaemonConfig::resolve(
            EnvInputs {
                addr: Some("127.0.0.1:0".into()),
                data_dir: None,
                config_path: None,
            },
            &outcome.config_path,
            &outcome.data_dir,
        )
        .unwrap();
        let resume_base = spawn_daemon_on(resolved).await;
        let view = client::get_state(&local_client(), &resume_base)
            .await
            .unwrap();
        assert_eq!(
            view.cursor, seeded_cursor,
            "the cursor resumes after migration"
        );
        assert_eq!(
            view.state,
            FlowState::Paused,
            "the paused state is preserved"
        );

        std::fs::remove_dir_all(&ws).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settings_ipc_reads_and_updates_preferences_and_reads_diagnostics() {
        let base = spawn_daemon().await;
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: base.clone(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        // The default preferences follow the system appearance.
        let prefs: Preferences = serde_json::from_value(body_json(
            invoke(&webview, "get_preferences", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(prefs.appearance, a2a_core::preferences::Appearance::System);

        // A write needs a session; with one, the appearance persists.
        let handshake: SessionHandshake = serde_json::from_value(body_json(
            invoke(&webview, "open_session", json!({})).unwrap(),
        ))
        .unwrap();
        let updated: Preferences = serde_json::from_value(body_json(
            invoke(
                &webview,
                "update_preferences",
                json!({ "sessionId": handshake.session_id, "patch": { "appearance": "dark" } }),
            )
            .unwrap(),
        ))
        .unwrap();
        assert_eq!(updated.appearance, a2a_core::preferences::Appearance::Dark);

        // The diagnostic reports a reachable daemon with its build identity.
        let report: DiagnosticsReport = serde_json::from_value(body_json(
            invoke(&webview, "get_diagnostics", json!({})).unwrap(),
        ))
        .unwrap();
        assert!(report.reachable);
        assert_eq!(report.app, a2a_core::APP_NAME);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn storage_ipc_acts_only_on_the_confirmed_selection() {
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: DEFAULT_BASE.to_string(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        // Without a confirmed selection, both storage commands are refused and
        // nothing on disk is touched.
        assert_eq!(
            invoke(&webview, "get_storage_overview", json!({})).unwrap_err()["kind"],
            "no_selection"
        );
        assert_eq!(
            invoke(&webview, "reclaim_storage", json!({})).unwrap_err()["kind"],
            "no_selection"
        );

        // Confirm and select a fresh workspace, then create it on disk.
        let root = std::env::temp_dir().join(format!("a2a-stg-ipc-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        init_repo(&root.join("repo"));
        let repo = root.join("repo").to_string_lossy().to_string();
        invoke(
            &webview,
            "confirm_workspace_folder",
            json!({ "path": root.to_string_lossy() }),
        )
        .unwrap();
        invoke(
            &webview,
            "select_workspace_target",
            json!({ "path": root.to_string_lossy(), "mode": "create" }),
        )
        .unwrap();
        let draft = json!({ "draft": {
            "name": "Workspace",
            "execution": { "kind": "local" },
            "spec_provider": "Local Markdown",
            "tracker": "None",
            "implementer": "Claude Code",
            "auditor": "Codex",
            "first_project": {
                "name": "Project",
                "repository": repo,
                "base_branch": "main",
                "story_prefix": "APP-US"
            }
        }});
        let outcome: CreateOutcome = serde_json::from_value(body_json(
            invoke(&webview, "create_workspace", draft).unwrap(),
        ))
        .unwrap();
        let config_path = outcome.config_path;

        // A sibling that only shares the backup prefix is not a family member:
        // it must never be counted or removed.
        let neighbour = config_path.with_file_name("config.yaml.before-migration-manual");
        std::fs::write(&neighbour, b"manual-copy").unwrap();

        // Plant a single genuine migration backup (a real identifier). As the
        // sole rollback point it is retained, so the overview announces nothing
        // reclaimable, matching what a reclaim would free.
        let backup_name = |bytes: &[u8]| {
            let p = config_path.with_file_name(format!(
                "config.yaml.before-migration-{}",
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let older = backup_name(b"old-backup");
        let one: StorageUsage = serde_json::from_value(body_json(
            invoke(&webview, "get_storage_overview", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(
            one.reclaimable_count, 0,
            "a lone backup is the rollback point"
        );
        assert_eq!(one.reclaimable_bytes, 0);

        // A second, newer backup makes the older one reclaimable.
        std::thread::sleep(Duration::from_millis(10));
        let newer = backup_name(b"new");

        // The overview now sees exactly the one reclaimable backup.
        let usage: StorageUsage = serde_json::from_value(body_json(
            invoke(&webview, "get_storage_overview", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(usage.reclaimable_count, 1);
        assert_eq!(usage.reclaimable_bytes, b"old-backup".len() as u64);

        // Reclaim keeps the newest rollback point and removes the older backup,
        // and leaves the neighbour untouched.
        let reclaim: StorageReclaim = serde_json::from_value(body_json(
            invoke(&webview, "reclaim_storage", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(reclaim.removed, 1);
        assert_eq!(reclaim.kept, 1);
        assert_eq!(reclaim.freed_bytes, b"old-backup".len() as u64);
        assert!(neighbour.exists(), "a neighbour-named file was removed");
        assert!(!older.exists());

        // After the prune only the rollback point remains, so a reload announces
        // nothing further reclaimable.
        let after: StorageUsage = serde_json::from_value(body_json(
            invoke(&webview, "get_storage_overview", json!({})).unwrap(),
        ))
        .unwrap();
        assert_eq!(after.reclaimable_count, 0);
        assert!(newer.exists(), "the rollback point is kept");

        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn storage_ipc_refuses_a_selection_resolving_outside_the_workspace() {
        let app = configure(mock_builder())
            .manage(DesktopState {
                client: local_client(),
                base: DEFAULT_BASE.to_string(),
                selection: Mutex::new(None),
                confirmed: Mutex::new(None),
                confirmer: Mutex::new(Confirmer::Fixed(true)),
            })
            .build(mock_context(noop_assets()))
            .expect("failed to build mock app");
        let webview = WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .expect("failed to build webview");

        // A confirmed workspace root, with a selection whose configuration path
        // resolves outside it. This is the state a later tampering would leave;
        // the storage commands must refuse it at the access boundary rather than
        // measure or prune a path beyond the workspace.
        let root = std::env::temp_dir().join(format!("a2a-stg-out-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let outside =
            std::env::temp_dir().join(format!("a2a-stg-out-elsewhere-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&outside).unwrap();
        let outside = outside.canonicalize().unwrap();
        std::fs::write(outside.join("config.yaml"), b"version: 1\n").unwrap();

        let state = app.state::<DesktopState>();
        *state.confirmed.lock().unwrap() = Some(root.clone());
        *state.selection.lock().unwrap() = Some(WorkspaceSelection {
            root: root.clone(),
            config_path: outside.join("config.yaml"),
            data_dir: outside.clone(),
            approved_state_dir: None,
        });

        assert_eq!(
            invoke(&webview, "get_storage_overview", json!({})).unwrap_err()["kind"],
            "outside_workspace"
        );
        assert_eq!(
            invoke(&webview, "reclaim_storage", json!({})).unwrap_err()["kind"],
            "outside_workspace"
        );
        // Nothing outside the workspace was touched.
        assert!(outside.join("config.yaml").exists());

        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    }
}
