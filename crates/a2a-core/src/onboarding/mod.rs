//! Workspace onboarding: create a new local workspace or import an existing
//! one, composing the configuration registry and the project registry.
//!
//! The module is the deep part behind the desktop onboarding wizard. It never
//! talks to the daemon: the caller resolves the effective data directory (the
//! same rule the daemon uses at startup) and passes it in, and the caller
//! establishes the authorization by selecting a workspace root, represented
//! here by [`AuthorizedWorkspace`]. Every file path an operation touches is
//! confined to that authorization; a path that resolves outside it, including
//! through a symbolic link, is refused before the file is read or written.
//!
//! Create publishes a fresh `config.yaml` exclusively (it never overwrites an
//! existing workspace) and persists the first project in `projects.json` under
//! the effective data directory, so the running application finds it after the
//! workspace is opened. Engine, auditor, specification provider, tracker and
//! execution choices are recorded as deferred workspace settings in
//! `config.yaml`; they are read back by [`read_settings`]. Import migrates an
//! older document non-destructively, keeping a backup and every unknown
//! section, and reports the effective data directory that carries the resumed
//! state.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_yaml::{Mapping, Value};

use crate::config::{self, ConfigError, WorkspaceConfig, CURRENT_SCHEMA_VERSION};
use crate::projects::{HostPolicy, Project, ProjectInput, ProjectRegistry, ProjectStore};

const DAEMON_STATE_DIR: &str = "daemon-state";
const CONFIG_RELATIVE: &str = ".a2a/config.yaml";
/// The project store file name under the data directory, matching
/// `a2a-core::projects`. Used only to confine the read, not to open the store.
const PROJECTS_FILE: &str = "projects.json";

/// Where the agents of a new or imported workspace will run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ExecutionMode {
    /// The local daemon and locally configured CLI agents. No account needed.
    Local,
    /// A configured remote host. The choice is recorded; connecting to it is
    /// out of this story's scope.
    Remote { host: String },
}

/// The first project captured by the wizard, bound at creation time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirstProjectDraft {
    pub name: String,
    pub repository: PathBuf,
    /// Empty adopts the repository's current branch.
    #[serde(default)]
    pub base_branch: String,
    /// Optional story identifier prefix, recorded as a deferred setting.
    #[serde(default)]
    pub story_prefix: Option<String>,
}

/// Everything the wizard collects to create a workspace. The workspace root is
/// carried by the authorization, not here, so it cannot be re-sent per request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceDraft {
    pub name: String,
    pub execution: ExecutionMode,
    pub spec_provider: String,
    pub tracker: String,
    pub implementer: String,
    pub auditor: String,
    pub first_project: FirstProjectDraft,
}

/// Deferred workspace settings read back from a `config.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSettings {
    pub name: Option<String>,
    pub implementer: Option<String>,
    pub auditor: Option<String>,
    pub spec_provider: Option<String>,
    pub tracker: Option<String>,
    pub execution: Option<ExecutionMode>,
}

/// A read-only summary of an existing installation before import.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportPreview {
    pub version: u32,
    pub migration_needed: bool,
    pub preserved_sections: Vec<String>,
    pub projects_count: usize,
    pub has_started_flow: bool,
    /// The last sequence number observed in the journal, even if the history is
    /// not resumable. This is an observation, not a guarantee.
    pub last_cursor: Option<u64>,
    /// Whether the journal is a contiguous, consistent history the daemon could
    /// replay on open. When false, `last_cursor` is only an observed value and
    /// the daemon would refuse to resume it.
    pub resume_verified: bool,
    pub data_dir: PathBuf,
}

/// The result of a non-destructive import.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportOutcome {
    pub from_version: u32,
    pub to_version: u32,
    pub migrated: bool,
    pub backup_path: Option<PathBuf>,
    pub preserved_keys: Vec<String>,
    /// The configuration that was imported, to pass to the daemon on open.
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
}

/// The result of creating a workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateOutcome {
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub project: Project,
}

/// An onboarding failure.
#[derive(Debug, thiserror::Error)]
pub enum OnboardingError {
    #[error("a workspace already exists at the target path")]
    AlreadyExists,
    #[error("path resolves outside the authorized workspace")]
    OutsideWorkspace,
    #[error("the operation has no authorized workspace selection")]
    NotAuthorized,
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("project: {0}")]
    Project(String),
}

/// An authorized workspace selection. Constructed only from a selected root
/// (and an optional externally approved state directory), it is the token the
/// onboarding operations require; a caller cannot name a path outside it.
#[derive(Debug, Clone)]
pub struct AuthorizedWorkspace {
    root: PathBuf,
    approved_state_dir: Option<PathBuf>,
}

impl AuthorizedWorkspace {
    /// Authorize a selected workspace root, canonicalizing it so later checks
    /// resolve symbolic links. The root must already exist. An external state
    /// directory, used when a configuration's effective data directory lies
    /// outside the root, is authorized explicitly here.
    pub fn authorize(
        selected_root: &Path,
        approved_state_dir: Option<&Path>,
    ) -> Result<Self, OnboardingError> {
        let root = canonicalize_existing_dir(selected_root)?;
        let approved_state_dir = match approved_state_dir {
            Some(dir) => Some(canonicalize_existing_dir(dir)?),
            None => None,
        };
        Ok(Self {
            root,
            approved_state_dir,
        })
    }

    /// The canonical authorized workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolve `candidate` and confirm it lies within the authorized root or
    /// the approved state directory, following symbolic links. A path outside,
    /// even one that is otherwise canonical and consistent, is refused. Public
    /// so the desktop layer can confine a config path before it resolves the
    /// data directory from it.
    pub fn authorize_path(&self, candidate: &Path) -> Result<PathBuf, OnboardingError> {
        let resolved = resolve_absolute(candidate)?;
        if resolved.starts_with(&self.root) {
            return Ok(resolved);
        }
        if let Some(state) = &self.approved_state_dir {
            if resolved.starts_with(state) {
                return Ok(resolved);
            }
        }
        Err(OnboardingError::OutsideWorkspace)
    }
}

/// Current wall-clock time in milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Canonicalize a path that must already exist and be a directory.
fn canonicalize_existing_dir(path: &Path) -> Result<PathBuf, OnboardingError> {
    if !path.is_absolute() {
        return Err(OnboardingError::InvalidPath(format!(
            "path must be absolute: {}",
            path.display()
        )));
    }
    let canon = path
        .canonicalize()
        .map_err(|e| OnboardingError::InvalidPath(format!("{}: {e}", path.display())))?;
    if !canon.is_dir() {
        return Err(OnboardingError::InvalidPath(format!(
            "not a directory: {}",
            canon.display()
        )));
    }
    Ok(canon)
}

/// The most symbolic links a single path resolution follows before it is
/// treated as a cycle. Matches the usual kernel `SYMLOOP_MAX`.
const MAX_SYMLINK_HOPS: u32 = 40;

/// Resolve an absolute path to its canonical form, canonicalizing the deepest
/// existing ancestor (so symbolic links are followed) and re-appending the
/// components that do not exist yet.
fn resolve_absolute(candidate: &Path) -> Result<PathBuf, OnboardingError> {
    resolve_absolute_bounded(candidate, 0)
}

fn resolve_absolute_bounded(candidate: &Path, hops: u32) -> Result<PathBuf, OnboardingError> {
    if !candidate.is_absolute() {
        return Err(OnboardingError::InvalidPath(format!(
            "path must be absolute: {}",
            candidate.display()
        )));
    }
    // A symbolic link at the path itself, including a dangling one whose target
    // `canonicalize` would not follow, is resolved to its target and confined,
    // so a link planted at a state file cannot redirect a write outside. The
    // follow is bounded: a cyclic link ends as a path error, not a hang.
    if let Ok(meta) = std::fs::symlink_metadata(candidate) {
        if meta.file_type().is_symlink() {
            if hops >= MAX_SYMLINK_HOPS {
                return Err(OnboardingError::InvalidPath(format!(
                    "too many levels of symbolic links: {}",
                    candidate.display()
                )));
            }
            let target = std::fs::read_link(candidate).map_err(|e| {
                OnboardingError::InvalidPath(format!("{}: {e}", candidate.display()))
            })?;
            let target = if target.is_absolute() {
                target
            } else {
                candidate
                    .parent()
                    .ok_or_else(|| {
                        OnboardingError::InvalidPath(format!("{}", candidate.display()))
                    })?
                    .join(target)
            };
            return resolve_absolute_bounded(&target, hops + 1);
        }
    }
    let mut ancestor = candidate;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let canon_existing = loop {
        match ancestor.canonicalize() {
            Ok(c) => break c,
            Err(_) => {
                let name = ancestor.file_name().ok_or_else(|| {
                    OnboardingError::InvalidPath(format!("{}", candidate.display()))
                })?;
                tail.push(name.to_os_string());
                ancestor = ancestor.parent().ok_or_else(|| {
                    OnboardingError::InvalidPath(format!("{}", candidate.display()))
                })?;
            }
        }
    };
    let mut resolved = canon_existing;
    for name in tail.iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// The effective data directory derived from a workspace root with no override:
/// `<root>/.a2a/daemon-state`. The daemon derives the same path from the
/// configuration's `workspace.a2a` block; the caller passes an override when
/// `A2AD_DATA_DIR` is set.
pub fn derived_data_dir(root: &Path) -> PathBuf {
    root.join(".a2a").join(DAEMON_STATE_DIR)
}

/// Read a value's string form from a mapping section, if present.
fn string_at(doc: &Mapping, section: &str, key: &str) -> Option<String> {
    doc.get(section)?
        .as_mapping()?
        .get(key)?
        .as_str()
        .map(str::to_string)
}

/// Read the deferred workspace settings from an existing configuration,
/// confined to the authorized workspace before the file is read.
pub fn read_settings(
    auth: &AuthorizedWorkspace,
    config_path: &Path,
) -> Result<WorkspaceSettings, OnboardingError> {
    let config_path = auth.authorize_path(config_path)?;
    let cfg = config::load(&config_path)?;
    let doc = cfg.document();
    let execution = doc
        .get("onboarding")
        .and_then(Value::as_mapping)
        .and_then(|m| m.get("execution"))
        .and_then(Value::as_str)
        .map(|kind| match kind {
            "remote" => {
                let host = doc
                    .get("onboarding")
                    .and_then(Value::as_mapping)
                    .and_then(|m| m.get("host"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                ExecutionMode::Remote { host }
            }
            _ => ExecutionMode::Local,
        });
    Ok(WorkspaceSettings {
        name: string_at(doc, "workspace", "name"),
        implementer: string_at(doc, "defaults", "implementer"),
        auditor: string_at(doc, "defaults", "auditor"),
        spec_provider: string_at(doc, "onboarding", "spec_provider"),
        tracker: string_at(doc, "tracker", "default"),
        execution,
    })
}

/// What a read-only inspection of the journal found.
struct JournalState {
    has_started_flow: bool,
    last_cursor: Option<u64>,
    resume_verified: bool,
}

/// Inspect the journal at `journal_path` without modifying it.
///
/// Reads the raw bytes (never opening the locked, self-repairing event log, so
/// nothing is written) and mirrors the daemon's recovery rules exactly, so the
/// verdict matches what opening the workspace would do:
///
/// - Only newline-terminated lines are complete records. Bytes after the last
///   newline are a partial trailing line the daemon truncates on open, so they
///   never block a resume.
/// - A zero-length line (a blank line) is skipped, as the daemon skips it.
/// - A complete, non-empty line that does not parse (whitespace-only included)
///   is a record the daemon rejects: the history is not openable, so the resume
///   is not verified.
///
/// `last_cursor` reports the last sequence number that appears, verified or
/// not; `resume_verified` is true only when every complete record parses, the
/// engine replays them, and the history contains a started flow.
fn analyze_journal(journal_path: &Path) -> JournalState {
    let Ok(bytes) = std::fs::read(journal_path) else {
        return JournalState {
            has_started_flow: false,
            last_cursor: None,
            resume_verified: false,
        };
    };
    let complete_end = bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let mut events = Vec::new();
    let mut last = None;
    let mut parse_ok = true;
    for line in bytes[..complete_end].split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<crate::workflow::Event>(line) {
            Ok(ev) => {
                last = Some(ev.seq);
                events.push(ev);
            }
            Err(_) => {
                parse_ok = false;
                break;
            }
        }
    }
    let has_started_flow = last.is_some();
    let resume_verified =
        parse_ok && has_started_flow && crate::workflow::Engine::replay(&events).is_ok();
    JournalState {
        has_started_flow,
        last_cursor: last,
        resume_verified,
    }
}

/// Preview an existing installation without modifying it. The configuration
/// path is authorized before it is read.
pub fn preview_import(
    auth: &AuthorizedWorkspace,
    config_path: &Path,
    data_dir: &Path,
) -> Result<ImportPreview, OnboardingError> {
    let config_path = auth.authorize_path(config_path)?;
    let data_dir = auth.authorize_path(data_dir)?;
    // Confine the state files themselves before reading them, so a symlink at
    // the projects store or the journal cannot redirect the read outside scope.
    auth.authorize_path(&data_dir.join(PROJECTS_FILE))?;
    let journal_path = auth.authorize_path(&data_dir.join(crate::event_log::JOURNAL_FILE))?;
    let cfg = config::load(&config_path)?;
    config::validate(&cfg)?;
    let version = cfg.version()?;
    let preserved_sections: Vec<String> = cfg
        .document()
        .keys()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    let projects_count = ProjectStore::new(&data_dir)
        .load()
        .map_err(|e| OnboardingError::Project(e.to_string()))?
        .len();
    let journal = analyze_journal(&journal_path);
    Ok(ImportPreview {
        version,
        migration_needed: version < CURRENT_SCHEMA_VERSION,
        preserved_sections,
        projects_count,
        has_started_flow: journal.has_started_flow,
        last_cursor: journal.last_cursor,
        resume_verified: journal.resume_verified,
        data_dir,
    })
}

/// Import an existing installation non-destructively. An older document is
/// migrated with a backup; every other section is preserved.
pub fn import_workspace(
    auth: &AuthorizedWorkspace,
    config_path: &Path,
    data_dir: &Path,
) -> Result<ImportOutcome, OnboardingError> {
    let config_path = auth.authorize_path(config_path)?;
    let data_dir = auth.authorize_path(data_dir)?;
    let loaded = config::load_or_migrate(&config_path)?;
    let (from_version, to_version, backup_path, preserved_keys, migrated) = match loaded.migration {
        Some(report) => (
            report.from_version,
            report.to_version,
            Some(report.backup_path),
            report.preserved_keys,
            true,
        ),
        None => {
            let keys = loaded
                .config
                .document()
                .keys()
                .filter_map(|k| k.as_str().map(str::to_string))
                .collect();
            let v = loaded.config.version()?;
            (v, v, None, keys, false)
        }
    };
    Ok(ImportOutcome {
        from_version,
        to_version,
        migrated,
        backup_path,
        preserved_keys,
        config_path,
        data_dir,
    })
}

/// Build the configuration document for a new workspace.
fn build_document(root: &Path, draft: &WorkspaceDraft) -> Mapping {
    let as_str = |p: PathBuf| Value::String(p.to_string_lossy().into_owned());
    let mut workspace = Mapping::new();
    workspace.insert("root".into(), as_str(root.to_path_buf()));
    workspace.insert("worktrees".into(), as_str(root.join("worktrees")));
    workspace.insert("a2a".into(), as_str(root.join(".a2a")));
    workspace.insert(
        "workflows".into(),
        as_str(root.join(".a2a").join("workflows")),
    );
    workspace.insert("name".into(), Value::String(draft.name.clone()));

    let mut defaults = Mapping::new();
    defaults.insert(
        "implementer".into(),
        Value::String(draft.implementer.clone()),
    );
    defaults.insert("auditor".into(), Value::String(draft.auditor.clone()));

    let mut tracker = Mapping::new();
    tracker.insert("default".into(), Value::String(draft.tracker.clone()));

    let mut onboarding = Mapping::new();
    onboarding.insert(
        "spec_provider".into(),
        Value::String(draft.spec_provider.clone()),
    );
    match &draft.execution {
        ExecutionMode::Local => {
            onboarding.insert("execution".into(), Value::String("local".into()));
        }
        ExecutionMode::Remote { host } => {
            onboarding.insert("execution".into(), Value::String("remote".into()));
            onboarding.insert("host".into(), Value::String(host.clone()));
        }
    }
    if let Some(prefix) = &draft.first_project.story_prefix {
        onboarding.insert(
            "first_project_story_prefix".into(),
            Value::String(prefix.clone()),
        );
    }

    let mut doc = Mapping::new();
    doc.insert(
        "version".into(),
        Value::Number(CURRENT_SCHEMA_VERSION.into()),
    );
    doc.insert("workspace".into(), Value::Mapping(workspace));
    doc.insert("defaults".into(), Value::Mapping(defaults));
    doc.insert("tracker".into(), Value::Mapping(tracker));
    doc.insert("onboarding".into(), Value::Mapping(onboarding));
    doc
}

/// Create a workspace end to end: publish a fresh `config.yaml` exclusively,
/// then persist the first project under the effective data directory.
///
/// In local mode no account or SaaS field is written. If the first project
/// fails after the configuration is written, the configuration is kept (the
/// error names the project step) so the workspace stays importable and the
/// local mode does not fail as a whole.
pub fn create_workspace(
    auth: &AuthorizedWorkspace,
    draft: &WorkspaceDraft,
    data_dir: &Path,
) -> Result<CreateOutcome, OnboardingError> {
    let root = auth.root().to_path_buf();
    let config_path = auth.authorize_path(&root.join(CONFIG_RELATIVE))?;
    let data_dir = auth.authorize_path(data_dir)?;

    if config_path.exists() {
        return Err(OnboardingError::AlreadyExists);
    }
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(ConfigError::Io)?;
    }

    let doc = build_document(&root, draft);
    let cfg = WorkspaceConfig::from_mapping(doc);
    config::validate(&cfg)?;
    config::create_new(&config_path, &cfg)?;

    let project = persist_first_project(auth, &root, &data_dir, &draft.first_project)?;
    Ok(CreateOutcome {
        config_path,
        data_dir,
        project,
    })
}

/// Persist the first project through the project registry, reusing its
/// validation of the repository, base branch, scope and host permission.
///
/// The project store file is confined before the store opens, so a symlink
/// planted at `projects.json` cannot redirect the write outside the workspace.
fn persist_first_project(
    auth: &AuthorizedWorkspace,
    root: &Path,
    data_dir: &Path,
    draft: &FirstProjectDraft,
) -> Result<Project, OnboardingError> {
    std::fs::create_dir_all(data_dir).map_err(ConfigError::Io)?;
    auth.authorize_path(&data_dir.join(PROJECTS_FILE))?;
    let host = HostPolicy {
        allowed_root: Some(root.to_path_buf()),
        worktrees_root: Some(root.join("worktrees")),
    };
    let mut registry = ProjectRegistry::load(ProjectStore::new(data_dir), host)
        .map_err(|e| OnboardingError::Project(e.to_string()))?;
    let input = ProjectInput {
        name: draft.name.clone(),
        repository: draft.repository.clone(),
        base_branch: draft.base_branch.clone(),
        scope: Default::default(),
        bindings: Vec::new(),
    };
    registry
        .create(input, now_ms())
        .map_err(|e| OnboardingError::Project(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_log::{EventStore, FileEventLog};
    use crate::workflow::{Command, Engine};
    use std::process::Command as Process;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-onb-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // Canonicalize so authorization checks compare like for like, even when
        // the system temporary directory is itself a symbolic link.
        dir.canonicalize().unwrap()
    }

    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let run = |args: &[&str]| {
            let ok = Process::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?} failed");
        };
        run(&["init", "-q", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::write(dir.join("README.md"), b"seed\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "seed"]);
    }

    fn sample_draft(repo: &Path) -> WorkspaceDraft {
        WorkspaceDraft {
            name: "My Workspace".into(),
            execution: ExecutionMode::Local,
            spec_provider: "Local Markdown".into(),
            tracker: "None".into(),
            implementer: "Claude Code".into(),
            auditor: "Codex".into(),
            first_project: FirstProjectDraft {
                name: "First Project".into(),
                repository: repo.to_path_buf(),
                base_branch: "main".into(),
                story_prefix: Some("APP-US".into()),
            },
        }
    }

    fn seed_flow(data_dir: &Path, steps: &[Command]) -> u64 {
        std::fs::create_dir_all(data_dir).unwrap();
        let opened = FileEventLog::open(data_dir).unwrap();
        let mut engine = Engine::new();
        for &command in steps {
            let event = engine.prepare(command, 0).unwrap();
            opened.log.append(&event).unwrap();
            engine.commit(&event).unwrap();
        }
        engine.cursor()
    }

    #[test]
    fn create_writes_valid_config_and_first_project_in_local_mode() {
        let root = scratch();
        init_repo(&root.join("repo"));
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        let data_dir = derived_data_dir(&root);
        let draft = sample_draft(&root.join("repo"));

        let outcome = create_workspace(&auth, &draft, &data_dir).unwrap();

        // The configuration is valid and carries only the workspace, defaults,
        // tracker and onboarding sections (no account or SaaS field).
        let cfg = config::load(&outcome.config_path).unwrap();
        config::validate(&cfg).unwrap();
        let keys: Vec<&str> = cfg.document().keys().filter_map(|k| k.as_str()).collect();
        assert!(keys.contains(&"workspace") && keys.contains(&"defaults"));
        for forbidden in ["account", "license", "saas", "token"] {
            assert!(!keys.contains(&forbidden), "unexpected section {forbidden}");
        }

        // The first project is in projects.json under the effective data dir.
        let projects = ProjectStore::new(&data_dir).load().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "First Project");
        assert_eq!(outcome.project.name, "First Project");

        // The deferred choices are read back from the configuration.
        let settings = read_settings(&auth, &outcome.config_path).unwrap();
        assert_eq!(settings.implementer.as_deref(), Some("Claude Code"));
        assert_eq!(settings.auditor.as_deref(), Some("Codex"));
        assert_eq!(settings.spec_provider.as_deref(), Some("Local Markdown"));
        assert_eq!(settings.execution, Some(ExecutionMode::Local));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn create_refuses_an_existing_workspace() {
        let root = scratch();
        init_repo(&root.join("repo"));
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        let data_dir = derived_data_dir(&root);
        let draft = sample_draft(&root.join("repo"));
        create_workspace(&auth, &draft, &data_dir).unwrap();
        assert!(matches!(
            create_workspace(&auth, &draft, &data_dir),
            Err(OnboardingError::AlreadyExists)
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn create_refuses_a_project_store_symlink_escaping_the_root() {
        let root = scratch();
        let outside = scratch();
        init_repo(&root.join("repo"));
        let data_dir = derived_data_dir(&root);
        std::fs::create_dir_all(&data_dir).unwrap();
        // A link planted at the project store points outside the workspace; its
        // target does not exist yet, so only a symlink-aware check catches it.
        std::os::unix::fs::symlink(outside.join("projects.json"), data_dir.join(PROJECTS_FILE))
            .unwrap();
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        let draft = sample_draft(&root.join("repo"));

        let outcome = create_workspace(&auth, &draft, &data_dir);
        assert!(
            matches!(outcome, Err(OnboardingError::OutsideWorkspace)),
            "the escaping project store must be refused, got {outcome:?}"
        );
        assert!(
            !outside.join("projects.json").exists(),
            "nothing was written through the escaping link"
        );
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn remote_choice_is_recorded_and_read_back() {
        let root = scratch();
        init_repo(&root.join("repo"));
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        let data_dir = derived_data_dir(&root);
        let mut draft = sample_draft(&root.join("repo"));
        draft.execution = ExecutionMode::Remote {
            host: "studio-linux".into(),
        };
        let outcome = create_workspace(&auth, &draft, &data_dir).unwrap();
        let settings = read_settings(&auth, &outcome.config_path).unwrap();
        assert_eq!(
            settings.execution,
            Some(ExecutionMode::Remote {
                host: "studio-linux".into()
            })
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn import_migrates_non_destructively_and_backs_up() {
        let root = scratch();
        let config_path = root.join("config.yaml");
        // A legacy document (no version) with an unknown section to preserve.
        std::fs::write(
            &config_path,
            b"workspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\nmystuff:\n  kept: true\n",
        )
        .unwrap();
        let data_dir = root.join("state");
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();

        let outcome = import_workspace(&auth, &config_path, &data_dir).unwrap();
        assert!(outcome.migrated);
        assert_eq!(outcome.from_version, 0);
        assert_eq!(outcome.to_version, CURRENT_SCHEMA_VERSION);
        assert!(outcome.backup_path.is_some());
        assert!(outcome.preserved_keys.iter().any(|k| k == "mystuff"));
        // The upgraded config is valid and the unknown section survived.
        let cfg = config::load(&config_path).unwrap();
        config::validate(&cfg).unwrap();
        assert!(cfg.document().contains_key("mystuff"));
        // The backup holds the original bytes.
        let backup = outcome.backup_path.unwrap();
        assert!(String::from_utf8(std::fs::read(&backup).unwrap())
            .unwrap()
            .contains("kept: true"));
        std::fs::remove_dir_all(&root).ok();
    }

    fn current_config(root: &Path) -> PathBuf {
        let config_path = root.join("config.yaml");
        std::fs::write(
            &config_path,
            b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\n",
        )
        .unwrap();
        config_path
    }

    #[test]
    fn preview_distinguishes_an_observed_cursor_from_a_verified_resume() {
        let root = scratch();
        let config_path = current_config(&root);
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();

        // A valid record followed by a complete record the daemon cannot parse:
        // the cursor is still observed, but the daemon would refuse to open the
        // journal, so the resume is not verified.
        let data_dir = root.join("state");
        let cursor = seed_flow(&data_dir, &[Command::Start]);
        let journal = data_dir.join(crate::event_log::JOURNAL_FILE);
        let mut bytes = std::fs::read(&journal).unwrap();
        bytes.extend_from_slice(b"not-json\n");
        std::fs::write(&journal, &bytes).unwrap();

        let preview = preview_import(&auth, &config_path, &data_dir).unwrap();
        assert!(preview.has_started_flow);
        assert_eq!(preview.last_cursor, Some(cursor));
        assert!(
            !preview.resume_verified,
            "a complete unparseable record is not a verified resume"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn preview_treats_a_repairable_trailing_partial_as_resumable() {
        let root = scratch();
        let config_path = current_config(&root);
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();

        // A clean history with a torn trailing record and no newline: the daemon
        // truncates that partial line on open and resumes the complete prefix,
        // so the preview must report the same resumable verdict.
        let data_dir = root.join("state");
        let cursor = seed_flow(&data_dir, &[Command::Start, Command::Pause]);
        let journal = data_dir.join(crate::event_log::JOURNAL_FILE);
        let mut bytes = std::fs::read(&journal).unwrap();
        bytes.extend_from_slice(b"{\"schema_version\":1,\"seq\":3");
        std::fs::write(&journal, &bytes).unwrap();

        let preview = preview_import(&auth, &config_path, &data_dir).unwrap();
        assert_eq!(preview.last_cursor, Some(cursor));
        assert!(
            preview.resume_verified,
            "a repairable trailing partial still resumes, as the daemon does"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn preview_refuses_a_whitespace_only_record_like_the_daemon() {
        let root = scratch();
        let config_path = current_config(&root);
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();

        // A complete, non-empty whitespace line is a record the daemon's parser
        // rejects; the preview must not silently skip it and claim a resume.
        let data_dir = root.join("state");
        seed_flow(&data_dir, &[Command::Start]);
        let journal = data_dir.join(crate::event_log::JOURNAL_FILE);
        let mut bytes = std::fs::read(&journal).unwrap();
        bytes.extend_from_slice(b"   \n");
        std::fs::write(&journal, &bytes).unwrap();

        let preview = preview_import(&auth, &config_path, &data_dir).unwrap();
        assert!(
            !preview.resume_verified,
            "a whitespace-only record is rejected by the daemon, so it is not resumable"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn import_of_a_current_config_does_not_migrate() {
        let root = scratch();
        let config_path = root.join("config.yaml");
        std::fs::write(
            &config_path,
            b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\n",
        )
        .unwrap();
        let data_dir = root.join("state");
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        let outcome = import_workspace(&auth, &config_path, &data_dir).unwrap();
        assert!(!outcome.migrated);
        assert!(outcome.backup_path.is_none());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn preview_is_read_only_and_reports_the_given_data_dir() {
        let root = scratch();
        let config_path = root.join("config.yaml");
        std::fs::write(
            &config_path,
            b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\n",
        )
        .unwrap();
        let before = std::fs::read(&config_path).unwrap();
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();

        // Two distinct state directories carry different resumed cursors; the
        // preview reports the one it is given, honouring the caller's choice.
        let dir_a = root.join("state-a");
        let dir_b = root.join("state-b");
        let cursor_a = seed_flow(&dir_a, &[Command::Start]);
        let cursor_b = seed_flow(&dir_b, &[Command::Start, Command::Pause, Command::Resume]);

        let preview_a = preview_import(&auth, &config_path, &dir_a).unwrap();
        let preview_b = preview_import(&auth, &config_path, &dir_b).unwrap();
        assert_eq!(preview_a.last_cursor, Some(cursor_a));
        assert_eq!(preview_b.last_cursor, Some(cursor_b));
        assert!(preview_a.has_started_flow && preview_b.has_started_flow);
        assert_ne!(preview_a.last_cursor, preview_b.last_cursor);
        // A clean, contiguous history the daemon would replay is a verified
        // resume, not just an observed cursor.
        assert!(preview_a.resume_verified && preview_b.resume_verified);

        // No write happened: the config is byte-identical and no backup exists.
        assert_eq!(std::fs::read(&config_path).unwrap(), before);
        let strays: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".before-migration-"))
            .collect();
        assert!(strays.is_empty(), "preview wrote a backup: {strays:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_path_outside_the_authorized_root_is_refused() {
        let root = scratch();
        let outside = scratch();
        let outside_config = outside.join("config.yaml");
        std::fs::write(
            &outside_config,
            b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\n",
        )
        .unwrap();
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        assert!(matches!(
            preview_import(&auth, &outside_config, &root.join("state")),
            Err(OnboardingError::OutsideWorkspace)
        ));
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn a_symlink_escaping_the_root_is_refused() {
        let root = scratch();
        let outside = scratch();
        std::fs::write(
            outside.join("config.yaml"),
            b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\n",
        )
        .unwrap();
        // A link inside the root points outside it; resolving follows the link.
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        let escaping = root.join("link").join("config.yaml");
        assert!(matches!(
            preview_import(&auth, &escaping, &root.join("state")),
            Err(OnboardingError::OutsideWorkspace)
        ));
        std::fs::remove_dir_all(&root).ok();
        std::fs::remove_dir_all(&outside).ok();
    }

    #[test]
    fn a_symlink_cycle_is_refused_as_a_path_error() {
        let root = scratch();
        // Two links at the path itself point at each other: following the chain
        // must end as a path error, not recurse without bound.
        let a = root.join("a");
        let b = root.join("b");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        let auth = AuthorizedWorkspace::authorize(&root, None).unwrap();
        assert!(matches!(
            auth.authorize_path(&a),
            Err(OnboardingError::InvalidPath(_))
        ));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn authorize_requires_an_existing_absolute_directory() {
        assert!(matches!(
            AuthorizedWorkspace::authorize(Path::new("relative/path"), None),
            Err(OnboardingError::InvalidPath(_))
        ));
        assert!(matches!(
            AuthorizedWorkspace::authorize(Path::new("/no/such/dir/at/all"), None),
            Err(OnboardingError::InvalidPath(_))
        ));
    }
}
