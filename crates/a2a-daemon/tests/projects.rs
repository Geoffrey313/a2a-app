//! Cross-boundary integration tests for the project API: a real daemon on a
//! loopback port driven through the real HTTP client, plus restart persistence.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use a2a_core::projects::{
    OwnerKind, ProjectInput, ProjectPatch, ProjectScope, ProviderBinding, ProviderKind,
    WorktreeInput, WorktreeOwner,
};
use a2a_daemon::config::DaemonConfig;
use a2a_daemon::{client, startup, AppState};
use reqwest::Client;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

/// A temporary workspace: an allowed root, a daemon data directory beneath it,
/// and a worktrees root beneath it.
struct Workspace {
    root: PathBuf,
    data_dir: PathBuf,
    worktrees_root: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!("a2a-projit-{}", Uuid::new_v4()));
        let root = base.join("ws");
        let data_dir = root.join(".a2a/daemon-state");
        let worktrees_root = root.join("worktrees");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&worktrees_root).unwrap();
        Self {
            root: root.canonicalize().unwrap(),
            data_dir,
            worktrees_root,
        }
    }

    fn config(&self) -> DaemonConfig {
        DaemonConfig {
            addr: "127.0.0.1:0".parse().unwrap(),
            data_dir: self.data_dir.clone(),
            allowed_root: Some(self.root.clone()),
            worktrees_root: Some(self.worktrees_root.clone()),
        }
    }

    /// Initialize a Git repository with one commit on `main` under the root.
    fn repo(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        init_repo(&path);
        path
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // Remove the whole temporary base, not just the canonical root.
        if let Some(parent) = self.root.parent() {
            std::fs::remove_dir_all(parent).ok();
        }
    }
}

fn init_repo(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "it@example.com"]);
    run(&["config", "user.name", "it"]);
    run(&["commit", "--allow-empty", "-m", "root"]);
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

fn input(name: &str, repo: &Path) -> ProjectInput {
    ProjectInput {
        name: name.to_string(),
        repository: repo.to_path_buf(),
        base_branch: "main".to_string(),
        scope: ProjectScope::default(),
        bindings: Vec::new(),
    }
}

#[tokio::test]
async fn ca01_create_valid_project_and_reject_non_git() {
    let ws = Workspace::new();
    let repo = ws.repo("repo");
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();
    let session = client::open_session(&client, &base)
        .await
        .unwrap()
        .session_id;

    let project = client::create_project(&client, &base, &session, &input("Demo", &repo))
        .await
        .unwrap();
    assert_eq!(project.name, "Demo");
    assert_eq!(
        client::list_projects(&client, &base).await.unwrap().len(),
        1
    );

    // A directory that exists but is not a Git repository is refused with a code.
    let plain = ws.root.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let err = client::create_project(&client, &base, &session, &input("Bad", &plain))
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 422);
            assert_eq!(error.code, "not_a_git_repository");
        }
        other => panic!("expected a typed 422, got {other}"),
    }
}

#[tokio::test]
async fn mutations_require_a_session() {
    let ws = Workspace::new();
    let repo = ws.repo("repo");
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();

    // No session header on a create is refused before any work.
    let resp = client
        .post(format!("{base}/api/v1/projects"))
        .json(&input("Demo", &repo))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 400);
    let body: a2a_daemon::dto::ApiError = resp.json().await.unwrap();
    assert_eq!(body.code, "missing_session");
}

#[tokio::test]
async fn host_scope_rejects_a_repository_outside_the_root() {
    let ws = Workspace::new();
    // A repository created outside the allowed root.
    let outside = std::env::temp_dir().join(format!("a2a-outside-{}", Uuid::new_v4()));
    init_repo(&outside);
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();
    let session = client::open_session(&client, &base)
        .await
        .unwrap()
        .session_id;

    let err = client::create_project(&client, &base, &session, &input("Outside", &outside))
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 403);
            assert_eq!(error.code, "host_scope_denied");
        }
        other => panic!("expected a typed 403, got {other}"),
    }
    std::fs::remove_dir_all(&outside).ok();
}

#[tokio::test]
async fn ca03_binding_outside_scope_is_rejected() {
    let ws = Workspace::new();
    let repo = ws.repo("repo");
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();
    let session = client::open_session(&client, &base)
        .await
        .unwrap()
        .session_id;

    let mut inp = input("Scoped", &repo);
    inp.scope = ProjectScope {
        allowed_providers: vec!["git-local".into()],
    };
    inp.bindings = vec![ProviderBinding {
        provider_id: "tracker-remote".into(),
        kind: ProviderKind::Tracker,
    }];
    let err = client::create_project(&client, &base, &session, &inp)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 422);
            assert_eq!(error.code, "provider_out_of_scope");
        }
        other => panic!("expected a typed 422, got {other}"),
    }
}

#[tokio::test]
async fn ca02_worktree_create_and_cleanup() {
    let ws = Workspace::new();
    let repo = ws.repo("repo");
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();
    let session = client::open_session(&client, &base)
        .await
        .unwrap()
        .session_id;

    let project = client::create_project(&client, &base, &session, &input("Demo", &repo))
        .await
        .unwrap();
    let owner = WorktreeOwner {
        kind: OwnerKind::Flow,
        id: "flow-1".into(),
    };
    let worktree = client::add_worktree(
        &client,
        &base,
        &session,
        &project.id,
        &WorktreeInput {
            name: "w1".into(),
            owner: owner.clone(),
            base: None,
            path: None,
        },
    )
    .await
    .unwrap();
    assert!(worktree.path.exists(), "worktree checkout is created");

    client::remove_worktree(&client, &base, &session, &project.id, "w1", &owner)
        .await
        .unwrap();
    assert!(!worktree.path.exists(), "worktree checkout is cleaned up");
    let after = client::get_project(&client, &base, &project.id)
        .await
        .unwrap();
    assert!(after.worktrees.is_empty());
}

#[tokio::test]
async fn validate_and_launch_intent() {
    let ws = Workspace::new();
    let repo = ws.repo("repo");
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();
    let session = client::open_session(&client, &base)
        .await
        .unwrap()
        .session_id;

    let project = client::create_project(&client, &base, &session, &input("Demo", &repo))
        .await
        .unwrap();
    client::validate_project(&client, &base, &project.id)
        .await
        .unwrap();
    let intent = client::project_launch_intent(&client, &base, &project.id)
        .await
        .unwrap();
    assert_eq!(intent.project_id, project.id);
    assert_eq!(intent.repository, repo);
    assert_eq!(intent.base_branch, "main");
}

#[tokio::test]
async fn import_then_update_round_trips_through_the_daemon() {
    let ws = Workspace::new();
    let repo = ws.repo("repo");
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();
    let session = client::open_session(&client, &base)
        .await
        .unwrap()
        .session_id;

    // Import adopts the repository's current branch when none is given.
    let mut imported_input = input("Imported", &repo);
    imported_input.base_branch = String::new();
    let imported = client::import_project(&client, &base, &session, &imported_input)
        .await
        .unwrap();
    assert_eq!(imported.base_branch, "main");

    // Update the name, scope and a binding within scope, then re-read it.
    let patch = ProjectPatch {
        name: Some("Renamed".into()),
        scope: Some(ProjectScope {
            allowed_providers: vec!["git-local".into()],
        }),
        bindings: Some(vec![ProviderBinding {
            provider_id: "git-local".into(),
            kind: ProviderKind::Git,
        }]),
        ..Default::default()
    };
    let updated = client::update_project(&client, &base, &session, &imported.id, &patch)
        .await
        .unwrap();
    assert_eq!(updated.name, "Renamed");
    let reread = client::get_project(&client, &base, &imported.id)
        .await
        .unwrap();
    assert_eq!(reread.name, "Renamed");
    assert_eq!(reread.bindings.len(), 1);

    // A binding outside the declared scope is refused with a typed code.
    let bad = ProjectPatch {
        bindings: Some(vec![ProviderBinding {
            provider_id: "tracker-remote".into(),
            kind: ProviderKind::Tracker,
        }]),
        ..Default::default()
    };
    let err = client::update_project(&client, &base, &session, &imported.id, &bad)
        .await
        .unwrap_err();
    match err {
        client::ClientError::Api { status, error } => {
            assert_eq!(status, 422);
            assert_eq!(error.code, "provider_out_of_scope");
        }
        other => panic!("expected a typed 422, got {other}"),
    }
}

#[tokio::test]
async fn concurrent_project_requests_all_complete() {
    let ws = Workspace::new();
    for i in 0..4 {
        ws.repo(&format!("repo{i}"));
    }
    let (base, _server) = serve(startup(&ws.config()).unwrap()).await;
    let client = Client::new();
    let session = client::open_session(&client, &base)
        .await
        .unwrap()
        .session_id;

    // Four creates in flight at once: with Git work on the blocking pool, the
    // async workers keep serving and every request completes.
    let mut tasks = Vec::new();
    for i in 0..4 {
        let client = client.clone();
        let base = base.clone();
        let session = session.clone();
        let repo = ws.root.join(format!("repo{i}"));
        tasks.push(tokio::spawn(async move {
            client::create_project(&client, &base, &session, &input(&format!("P{i}"), &repo))
                .await
                .map(|p| p.id)
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(
        client::list_projects(&client, &base).await.unwrap().len(),
        4
    );
}

#[tokio::test]
async fn projects_persist_across_a_restart() {
    let ws = Workspace::new();
    let repo = ws.repo("repo");
    let id = {
        let state = startup(&ws.config()).unwrap();
        let project = state.create_project(input("Persisted", &repo)).unwrap();
        project.id
        // Dropping `state` releases the journal lock for the next startup.
    };
    let reopened = startup(&ws.config()).unwrap();
    let projects = reopened.list_projects();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].id, id);
    assert_eq!(projects[0].name, "Persisted");
}
