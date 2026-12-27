//! Read-only reader for a canonical `implementation-review` harness run.
//!
//! A launched application flow (US-012) is attached to the directory of a real
//! harness run. This module reads that run's own artifacts, in their existing
//! formats, and never writes to them: the launcher manifest, the workflow
//! state, the append-only event journal, the frozen requirements snapshot and
//! the immutable audit reports. From them it derives the validated facts the
//! pure `review_cycle` projection consumes, plus the canonical writeback result.
//!
//! The verdict is never a value posted to the daemon: it is the correlated,
//! processed A2A event emitted by the run's assigned auditor, backed by the
//! immutable report whose bytes are re-hashed here.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use a2a_core::projects;
use a2a_core::review_cycle::{
    AuditFacts, ChainKey, CycleInputs, ImplFacts, PlanFacts, WritebackPolicy, WritebackResult,
};
use a2a_core::skills::content_hash;
use serde::Deserialize;

const GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Why reading a canonical run failed.
#[derive(Debug)]
pub enum CanonicalError {
    /// A required artifact is missing or unreadable.
    Io(io::Error),
    /// An artifact is present but malformed.
    Malformed(String),
}

impl From<io::Error> for CanonicalError {
    fn from(e: io::Error) -> Self {
        CanonicalError::Io(e)
    }
}

/// The Outline binding recorded in the harness launcher.
#[derive(Debug, Clone, Deserialize)]
pub struct LauncherOutline {
    pub document_id: String,
    #[serde(default)]
    pub revision: Option<u32>,
}

/// The assigned agents recorded in the harness launcher.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LauncherAgents {
    #[serde(default)]
    pub implementer: Option<String>,
    #[serde(default)]
    pub auditor: Option<String>,
}

/// The subset of `launcher.json` the reader needs.
#[derive(Debug, Clone, Deserialize)]
pub struct RunLauncher {
    pub user_story: String,
    pub project: String,
    pub repository: String,
    pub base_branch: String,
    pub outline: LauncherOutline,
    #[serde(default)]
    pub agents: LauncherAgents,
    pub review_mode: String,
    pub decomposition: String,
    #[serde(default)]
    pub outline_auto_writeback: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct StateRequirements {
    sha256: String,
    #[serde(default)]
    snapshot: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct StateGit {
    #[serde(default)]
    base_sha: Option<String>,
    #[serde(default)]
    submitted_sha: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct StatePlan {
    revision: u32,
    sha256: String,
    #[serde(default)]
    approved_sha256: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct StateCode {
    #[serde(default)]
    iteration: u32,
}

/// The subset of `state.json` the reader needs.
#[derive(Debug, Clone, Deserialize)]
pub struct RunState {
    pub status: String,
    requirements: StateRequirements,
    #[serde(default)]
    git: StateGit,
    plan: StatePlan,
    #[serde(default)]
    code: StateCode,
    #[serde(default)]
    processed_event_ids: Vec<String>,
}

impl RunState {
    /// The base commit the run recorded, for the attach identifier check.
    pub fn git_base_sha(&self) -> Option<&str> {
        self.git.base_sha.as_deref()
    }
}

/// One event-journal envelope, read with only the fields the reader correlates.
/// Extra fields are ignored so the journal format can carry more.
#[derive(Debug, Clone, Deserialize)]
struct Envelope {
    #[serde(default)]
    event_id: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    requirements_sha256: Option<String>,
    #[serde(default)]
    plan_revision: Option<u32>,
    #[serde(default)]
    plan_sha256: Option<String>,
    #[serde(default)]
    iteration: Option<u32>,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    artifact: Option<String>,
    // Writeback presentations: US-005 structured fields.
    #[serde(default)]
    document_id: Option<String>,
    #[serde(default)]
    revision_after: Option<u32>,
    #[serde(default)]
    revision: Option<u32>,
    #[serde(default)]
    verified: Option<bool>,
}

/// A canonical harness run opened read-only.
pub struct CanonicalRun {
    root: PathBuf,
    launcher: RunLauncher,
    state: RunState,
    events: Vec<Envelope>,
}

impl CanonicalRun {
    /// Open the run at `root`, reading its launcher, state and journal.
    pub fn load(root: &Path) -> Result<Self, CanonicalError> {
        let launcher: RunLauncher = read_json(&root.join("launcher.json"))?;
        let state: RunState = read_json(&root.join("state.json"))?;
        let events = read_events(&root.join("events.jsonl"))?;
        Ok(Self {
            root: root.to_path_buf(),
            launcher,
            state,
            events,
        })
    }

    /// The launcher manifest subset.
    pub fn launcher(&self) -> &RunLauncher {
        &self.launcher
    }

    /// The workflow state subset.
    pub fn state(&self) -> &RunState {
        &self.state
    }

    /// The workflow status string, for display and the pending/terminal rules.
    pub fn status(&self) -> &str {
        &self.state.status
    }

    /// Whether the run's topology is single/us.
    pub fn is_single_us(&self) -> bool {
        self.launcher.review_mode == "single" && self.launcher.decomposition == "us"
    }

    /// The pinned writeback policy.
    pub fn writeback_policy(&self) -> WritebackPolicy {
        if self.launcher.outline_auto_writeback {
            WritebackPolicy::Enabled
        } else {
            WritebackPolicy::Disabled
        }
    }

    /// The authorized writeback target: the run's pinned Outline document.
    pub fn authorized_target(&self) -> &str {
        &self.launcher.outline.document_id
    }

    /// Recompute the content hash of the run's frozen requirements snapshot, for
    /// the attach content binding against the launch-pinned `spec_sha256`.
    pub fn frozen_requirements_hash(&self) -> Result<String, CanonicalError> {
        let name = self
            .state
            .requirements
            .snapshot
            .clone()
            .unwrap_or_else(|| "requirements.md".to_string());
        let body = std::fs::read_to_string(self.root.join(name))?;
        Ok(content_hash(&body))
    }

    /// The chain key of the plan currently under review.
    fn current_chain(&self) -> ChainKey {
        ChainKey {
            requirements_sha256: self.state.requirements.sha256.clone(),
            plan_revision: self.state.plan.revision,
            plan_sha256: self.state.plan.sha256.clone(),
        }
    }

    /// Whether the assigned auditor emitted a processed, correlated event of the
    /// given kind for the current plan.
    fn correlated_event<'a>(&'a self, kind: &str) -> Option<&'a Envelope> {
        let auditor = self.launcher.agents.auditor.as_deref()?;
        let chain = self.current_chain();
        self.events.iter().find(|e| {
            e.kind == kind
                && e.from.as_deref() == Some(auditor)
                && e.plan_sha256.as_deref() == Some(chain.plan_sha256.as_str())
                && e.requirements_sha256.as_deref() == Some(chain.requirements_sha256.as_str())
                && e.event_id
                    .as_ref()
                    .is_some_and(|id| self.state.processed_event_ids.contains(id))
        })
    }

    /// Build the validated facts the projection consumes, resolving commits to
    /// canonical SHAs in `repository`.
    pub fn cycle_inputs(&self, repository: &Path) -> Result<CycleInputs, CanonicalError> {
        let chain = self.current_chain();

        let plan_approved = self
            .state
            .plan
            .approved_sha256
            .as_deref()
            .is_some_and(|a| a == self.state.plan.sha256)
            && self.correlated_event("PLAN_APPROVED").is_some();
        let plan = Some(PlanFacts {
            chain: chain.clone(),
            approved: plan_approved,
        });

        let implementation = match self.state.git.submitted_sha.as_deref() {
            Some(sha) if !sha.trim().is_empty() => {
                let commit = resolve(repository, sha)?;
                Some(ImplFacts {
                    chain: chain.clone(),
                    iteration: self.state.code.iteration,
                    commit,
                })
            }
            _ => None,
        };

        let audit = match self.correlated_event("CODE_APPROVED") {
            Some(e) => {
                let commit_sha = e
                    .commit_sha
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        CanonicalError::Malformed("CODE_APPROVED without commit_sha".into())
                    })?;
                let commit = resolve(repository, commit_sha)?;
                let report_ref = e.artifact.clone().ok_or_else(|| {
                    CanonicalError::Malformed("CODE_APPROVED without artifact".into())
                })?;
                let report_sha256 = self.report_hash(&report_ref)?;
                Some(AuditFacts {
                    chain: ChainKey {
                        requirements_sha256: e
                            .requirements_sha256
                            .clone()
                            .unwrap_or_else(|| chain.requirements_sha256.clone()),
                        plan_revision: e.plan_revision.unwrap_or(chain.plan_revision),
                        plan_sha256: e
                            .plan_sha256
                            .clone()
                            .unwrap_or_else(|| chain.plan_sha256.clone()),
                    },
                    iteration: e.iteration.unwrap_or_default(),
                    commit,
                    approved: true,
                    auditor: e.from.clone().unwrap_or_default(),
                    report_ref,
                    report_sha256,
                })
            }
            None => None,
        };

        Ok(CycleInputs {
            plan,
            implementation,
            audit,
        })
    }

    /// The canonical writeback result, normalized across its presentations.
    pub fn writeback_result(&self) -> WritebackResult {
        if self
            .events
            .iter()
            .any(|e| e.kind == "OUTLINE_WRITEBACK_FAILED")
        {
            return WritebackResult::Failed;
        }
        if let Some(e) = self.events.iter().find(|e| e.kind == "OUTLINE_UPDATED") {
            let target = e
                .document_id
                .clone()
                .unwrap_or_else(|| self.launcher.outline.document_id.clone());
            let revision = e.revision_after.or(e.revision);
            // A structured proof declares `verified`; a looser presentation is
            // confirmed only when it carries the resulting revision.
            let verified = e.verified.unwrap_or_else(|| revision.is_some());
            return WritebackResult::Updated {
                target,
                revision,
                verified,
            };
        }
        if self
            .events
            .iter()
            .any(|e| e.kind == "OUTLINE_WRITEBACK_SKIPPED")
        {
            return WritebackResult::Skipped;
        }
        WritebackResult::None
    }

    /// Re-hash the referenced immutable report's bytes. The reference is
    /// confined to the run directory: an absolute path or a parent component is
    /// refused so a crafted journal cannot read outside the run.
    fn report_hash(&self, report_ref: &str) -> Result<String, CanonicalError> {
        let rel = Path::new(report_ref);
        let escapes = rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir));
        if escapes {
            return Err(CanonicalError::Malformed(format!(
                "report path escapes the run directory: {report_ref}"
            )));
        }
        let path = self.root.join(rel);
        let body = std::fs::read_to_string(&path).map_err(|e| {
            CanonicalError::Malformed(format!("audit report {report_ref} unreadable: {e}"))
        })?;
        Ok(content_hash(&body))
    }
}

fn resolve(repository: &Path, rev: &str) -> Result<String, CanonicalError> {
    match projects::resolve_commit(repository, rev, GIT_TIMEOUT) {
        Ok(Some(sha)) => Ok(sha),
        Ok(None) => Err(CanonicalError::Malformed(format!(
            "commit does not resolve in the run repository: {rev}"
        ))),
        Err(e) => Err(CanonicalError::Malformed(format!(
            "git could not resolve {rev}: {e}"
        ))),
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, CanonicalError> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes)
        .map_err(|e| CanonicalError::Malformed(format!("{}: {e}", path.display())))
}

fn read_events(path: &Path) -> Result<Vec<Envelope>, CanonicalError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(CanonicalError::Io(e)),
    };
    let mut events = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let e: Envelope = serde_json::from_str(line)
            .map_err(|e| CanonicalError::Malformed(format!("event journal: {e}")))?;
        events.push(e);
    }
    Ok(events)
}
