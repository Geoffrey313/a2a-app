//! Read-only reader for a canonical `implementation-review` harness run.
//!
//! A launched application flow (US-012) is attached to the directory of a real
//! harness run. This module reads that run's own artifacts, in their existing
//! formats, and never writes to them: the launcher manifest, the workflow
//! state, the append-only event journal, the frozen requirements snapshot and
//! the immutable audit reports. From them it derives the validated facts the
//! pure `review_cycle` projection consumes, plus the canonical writeback result.
//!
//! A verdict is never a value posted to the daemon. It is the assigned
//! auditor's processed A2A event, correlated to the implementer's own request
//! (by `in_reply_to`) and to the current submission (same run, requirements,
//! plan, iteration and commit), and backed by the immutable report whose bytes
//! are re-hashed and whose embedded envelope is matched against the verdict.
//! Every file the reader opens is confined to the run directory, restricted to
//! a regular file and bounded in size, so a crafted journal cannot make the
//! daemon read outside the run or block on a non-regular file.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use a2a_core::projects;
use a2a_core::review_cycle::{
    AuditFacts, ChainKey, CycleInputs, ImplFacts, PlanFacts, ReviewFacts, WritebackPolicy,
    WritebackResult,
};
use a2a_core::skills::content_hash;
use serde::Deserialize;

const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// The most any single run artifact may be before the reader refuses it.
const MAX_ARTIFACT_BYTES: u64 = 2 * 1024 * 1024;

/// Why reading a canonical run failed.
#[derive(Debug)]
pub enum CanonicalError {
    /// A required artifact is missing or unreadable.
    Io(io::Error),
    /// An artifact is present but malformed or inconsistent.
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
    #[serde(default)]
    pub run_id: Option<String>,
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
    run_id: Option<String>,
    #[serde(default)]
    in_reply_to: Option<String>,
    #[serde(default)]
    requirements_sha256: Option<String>,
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
    /// Open the run at `root`, reading its launcher, state and journal. `root`
    /// is canonicalized so later confinement checks compare resolved paths.
    pub fn load(root: &Path) -> Result<Self, CanonicalError> {
        let root = std::fs::canonicalize(root)?;
        let launcher: RunLauncher = read_json(&root.join("launcher.json"))?;
        let state: RunState = read_json(&root.join("state.json"))?;
        let events = read_events(&root.join("events.jsonl"))?;
        Ok(Self {
            root,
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

    /// The run's own canonical id, for the attachment identity check.
    pub fn run_id(&self) -> Option<&str> {
        self.launcher.run_id.as_deref()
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
        let body = self.confined_read(Path::new(self.snapshot_name()), None)?;
        Ok(content_hash(&body))
    }

    fn snapshot_name(&self) -> &str {
        self.state
            .requirements
            .snapshot
            .as_deref()
            .unwrap_or("requirements.md")
    }

    /// The chain key of the plan currently under review.
    fn current_chain(&self) -> ChainKey {
        ChainKey {
            requirements_sha256: self.state.requirements.sha256.clone(),
            plan_revision: self.state.plan.revision,
            plan_sha256: self.state.plan.sha256.clone(),
        }
    }

    fn implementer(&self) -> Option<&str> {
        self.launcher.agents.implementer.as_deref()
    }

    fn auditor(&self) -> Option<&str> {
        self.launcher.agents.auditor.as_deref()
    }

    /// Whether an envelope belongs to this run: it carries this run's id, or no
    /// id at all when the launcher pins none.
    fn belongs(&self, e: &Envelope) -> bool {
        match (self.launcher.run_id.as_deref(), e.run_id.as_deref()) {
            (Some(run), Some(ev)) => run == ev,
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// The implementer request an auditor verdict replies to: same run, from the
    /// implementer, named by the verdict's `in_reply_to`.
    fn request_for<'a>(&'a self, verdict: &Envelope) -> Option<&'a Envelope> {
        let reply = verdict.in_reply_to.as_deref()?;
        let implementer = self.implementer()?;
        self.events.iter().find(|e| {
            e.event_id.as_deref() == Some(reply)
                && e.from.as_deref() == Some(implementer)
                && self.belongs(e)
        })
    }

    /// Processed auditor verdicts of a kind that belong to this run.
    fn verdicts<'a>(&'a self, kind: &'a str) -> impl Iterator<Item = &'a Envelope> + 'a {
        let auditor = self.auditor();
        self.events.iter().filter(move |e| {
            e.kind == kind
                && auditor.is_some()
                && e.from.as_deref() == auditor
                && self.belongs(e)
                && e.event_id
                    .as_ref()
                    .is_some_and(|id| self.state.processed_event_ids.contains(id))
        })
    }

    /// Build the validated facts the projection consumes, resolving commits to
    /// canonical SHAs in `repository`.
    pub fn cycle_inputs(&self, repository: &Path) -> Result<CycleInputs, CanonicalError> {
        let chain = self.current_chain();

        // The plan submission is Plan-phase proof: verify its bytes hash to the
        // digest the state declares before trusting it.
        let plan_body = self.confined_read(Path::new("plan.md"), None)?;
        let plan_sha = content_hash(&plan_body);
        if plan_sha != self.state.plan.sha256 {
            return Err(CanonicalError::Malformed(
                "plan.md does not hash to the plan digest in state".into(),
            ));
        }
        // The frozen requirements snapshot is the chain's requirements proof.
        let req_body = self.confined_read(Path::new(self.snapshot_name()), None)?;
        if content_hash(&req_body) != self.state.requirements.sha256 {
            return Err(CanonicalError::Malformed(
                "requirements snapshot does not hash to the requirements digest in state".into(),
            ));
        }

        let review = self.resolve_review()?;
        let plan_approved = self.state.plan.approved_sha256.as_deref()
            == Some(self.state.plan.sha256.as_str())
            && review.as_ref().is_some_and(|r| r.approved);
        let plan = Some(PlanFacts {
            chain: chain.clone(),
            approved: plan_approved,
            report_ref: "plan.md".to_string(),
            report_sha256: plan_sha,
        });

        let implementation = self.current_commit(repository)?.map(|commit| ImplFacts {
            chain: chain.clone(),
            iteration: self.state.code.iteration,
            commit,
        });

        let audit = self.resolve_audit(repository)?.map(|a| a.facts);

        Ok(CycleInputs {
            plan,
            review,
            implementation,
            audit,
        })
    }

    /// The current submission's canonical commit, resolved in the repository.
    fn current_commit(&self, repository: &Path) -> Result<Option<String>, CanonicalError> {
        match self.state.git.submitted_sha.as_deref() {
            Some(sha) if !sha.trim().is_empty() => Ok(Some(resolve(repository, sha)?)),
            _ => Ok(None),
        }
    }

    /// The plan-review verdict backing the Review phase: a processed auditor
    /// `PLAN_APPROVED` (or `PLAN_CHANGES_REQUESTED`) correlated to an implementer
    /// plan-review request for the current plan, backed by a confined report.
    fn resolve_review(&self) -> Result<Option<ReviewFacts>, CanonicalError> {
        let chain = self.current_chain();
        for verdict in self.verdicts("PLAN_APPROVED") {
            let Some(request) = self.request_for(verdict) else {
                continue;
            };
            if request.plan_sha256.as_deref() != Some(chain.plan_sha256.as_str()) {
                continue;
            }
            let report_ref = match verdict.artifact.as_deref() {
                Some(a) => a.to_string(),
                None => continue,
            };
            let report_sha256 = self.report_hash(&report_ref)?;
            return Ok(Some(ReviewFacts {
                chain,
                approved: true,
                auditor: verdict.from.clone().unwrap_or_default(),
                report_ref,
                report_sha256,
            }));
        }
        // No approval: surface a correlated changes-request so Review does not
        // read as "not started" while a correction is pending.
        for verdict in self.verdicts("PLAN_CHANGES_REQUESTED") {
            let Some(request) = self.request_for(verdict) else {
                continue;
            };
            if request.plan_sha256.as_deref() != Some(chain.plan_sha256.as_str()) {
                continue;
            }
            let report_ref = verdict.artifact.clone().unwrap_or_default();
            let report_sha256 = if report_ref.is_empty() {
                String::new()
            } else {
                self.report_hash(&report_ref)?
            };
            return Ok(Some(ReviewFacts {
                chain,
                approved: false,
                auditor: verdict.from.clone().unwrap_or_default(),
                report_ref,
                report_sha256,
            }));
        }
        Ok(None)
    }

    /// The code-review verdict for the current submission, with its event id so
    /// the writeback result can be correlated to it. Prefers an approval; falls
    /// back to a correlated changes-request so the Audit phase is traceable.
    fn resolve_audit(&self, repository: &Path) -> Result<Option<ResolvedAudit>, CanonicalError> {
        let Some(current) = self.current_commit(repository)? else {
            return Ok(None);
        };
        let chain = self.current_chain();
        if let Some(found) =
            self.match_code_verdict("CODE_APPROVED", repository, &current, &chain, true)?
        {
            return Ok(Some(found));
        }
        self.match_code_verdict(
            "CODE_CHANGES_REQUESTED",
            repository,
            &current,
            &chain,
            false,
        )
    }

    /// Find a processed auditor code verdict of `kind` whose implementer request
    /// pins the current iteration, chain and commit, backed by a confined report
    /// whose embedded envelope matches the verdict.
    fn match_code_verdict(
        &self,
        kind: &str,
        repository: &Path,
        current_commit: &str,
        chain: &ChainKey,
        approved: bool,
    ) -> Result<Option<ResolvedAudit>, CanonicalError> {
        for verdict in self.verdicts(kind) {
            let Some(request) = self.request_for(verdict) else {
                continue;
            };
            // The request must pin the exact current submission.
            if request.iteration != Some(self.state.code.iteration) {
                continue;
            }
            if request.requirements_sha256.as_deref() != Some(chain.requirements_sha256.as_str())
                || request.plan_sha256.as_deref() != Some(chain.plan_sha256.as_str())
            {
                continue;
            }
            let Some(req_commit) = request.commit_sha.as_deref() else {
                continue;
            };
            if resolve(repository, req_commit)? != current_commit {
                continue;
            }
            // The immutable report must exist, be confined, and its embedded
            // envelope must name this verdict and reply.
            let report_ref = match verdict.artifact.as_deref() {
                Some(a) => a.to_string(),
                None => continue,
            };
            let report_body = self.confined_read_report(&report_ref)?;
            if !self.report_backs_verdict(&report_body, verdict, request, kind) {
                // The report does not back this verdict: leave it unverified.
                continue;
            }
            let report_sha256 = content_hash(&report_body);
            let event_id = verdict.event_id.clone().unwrap_or_default();
            return Ok(Some(ResolvedAudit {
                event_id,
                facts: AuditFacts {
                    chain: chain.clone(),
                    iteration: self.state.code.iteration,
                    commit: current_commit.to_string(),
                    approved,
                    auditor: verdict.from.clone().unwrap_or_default(),
                    report_ref,
                    report_sha256,
                },
            }));
        }
        Ok(None)
    }

    /// Whether the report's embedded envelope names this verdict, its reply and
    /// the same correlation fields, so the bytes are tied to the verdict and not
    /// merely hashed as a label.
    fn report_backs_verdict(
        &self,
        report_body: &str,
        verdict: &Envelope,
        request: &Envelope,
        kind: &str,
    ) -> bool {
        let Some(embedded) = report_envelope(report_body) else {
            return false;
        };
        embedded.kind == kind
            && embedded.event_id == verdict.event_id
            && embedded.from == verdict.from
            && embedded.in_reply_to.as_deref() == request.event_id.as_deref()
            && self.belongs(&embedded)
    }

    /// The canonical writeback result for the current audit, correlated to the
    /// approved commit and the audit event. An `OUTLINE_UPDATED` is trusted only
    /// when it comes from the implementer, belongs to the run, names the
    /// authorized target explicitly, and replies to the current audit or carries
    /// the approved commit. Absent the audit event, nothing is correlated.
    pub fn writeback_result(
        &self,
        repository: &Path,
        approved_commit: Option<&str>,
        audit_event_id: Option<&str>,
    ) -> Result<WritebackResult, CanonicalError> {
        let implementer = self.implementer();
        let target = self.authorized_target();

        let correlated = |e: &Envelope| -> bool {
            implementer.is_some()
                && e.from.as_deref() == implementer
                && self.belongs(e)
                && self.writeback_matches_audit(e, approved_commit, audit_event_id, repository)
        };

        if self
            .events
            .iter()
            .any(|e| e.kind == "OUTLINE_WRITEBACK_FAILED" && correlated(e))
        {
            return Ok(WritebackResult::Failed);
        }
        if let Some(e) = self.events.iter().find(|e| {
            e.kind == "OUTLINE_UPDATED" && correlated(e) && e.document_id.as_deref() == Some(target)
        }) {
            let revision = e.revision_after.or(e.revision);
            let verified = e.verified.unwrap_or(false) && revision.is_some();
            return Ok(WritebackResult::Updated {
                target: target.to_string(),
                revision,
                verified,
            });
        }
        if self
            .events
            .iter()
            .any(|e| e.kind == "OUTLINE_WRITEBACK_SKIPPED" && correlated(e))
        {
            return Ok(WritebackResult::Skipped);
        }
        Ok(WritebackResult::None)
    }

    /// Whether a writeback event correlates to the current audit: it replies to
    /// the audit event, or carries the approved commit.
    fn writeback_matches_audit(
        &self,
        e: &Envelope,
        approved_commit: Option<&str>,
        audit_event_id: Option<&str>,
        repository: &Path,
    ) -> bool {
        if let (Some(reply), Some(audit)) = (e.in_reply_to.as_deref(), audit_event_id) {
            if reply == audit {
                return true;
            }
        }
        if let (Some(c), Some(approved)) = (e.commit_sha.as_deref(), approved_commit) {
            if let Ok(resolved) = resolve(repository, c) {
                return resolved == approved;
            }
        }
        false
    }

    /// The current approved code verdict's event id and commit, for correlating
    /// the writeback. None when there is no current approval.
    pub fn approved_audit(
        &self,
        repository: &Path,
    ) -> Result<Option<(String, String)>, CanonicalError> {
        let current = match self.current_commit(repository)? {
            Some(c) => c,
            None => return Ok(None),
        };
        let chain = self.current_chain();
        match self.match_code_verdict("CODE_APPROVED", repository, &current, &chain, true)? {
            Some(a) => Ok(Some((a.event_id, a.facts.commit))),
            None => Ok(None),
        }
    }

    /// Re-hash a confined report referenced from the journal.
    fn report_hash(&self, report_ref: &str) -> Result<String, CanonicalError> {
        Ok(content_hash(&self.confined_read_report(report_ref)?))
    }

    /// Read a report reference, confined to the run's `audits/` directory.
    fn confined_read_report(&self, report_ref: &str) -> Result<String, CanonicalError> {
        self.confined_read(Path::new(report_ref), Some("audits"))
    }

    /// Read a run file as a bounded string, confined to the run directory (and
    /// to `require_prefix` when given). A path that is absolute, climbs out, or
    /// resolves outside the run is refused; so is a non-regular or oversized
    /// file, so a crafted reference cannot escape the run or block the worker.
    fn confined_read(
        &self,
        rel: &Path,
        require_prefix: Option<&str>,
    ) -> Result<String, CanonicalError> {
        if rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(CanonicalError::Malformed(format!(
                "artifact path escapes the run directory: {}",
                rel.display()
            )));
        }
        if let Some(prefix) = require_prefix {
            let first = rel.components().next();
            if first.map(|c| c.as_os_str()) != Some(std::ffi::OsStr::new(prefix)) {
                return Err(CanonicalError::Malformed(format!(
                    "artifact must live under {prefix}/: {}",
                    rel.display()
                )));
            }
        }
        let joined = self.root.join(rel);
        let resolved = std::fs::canonicalize(&joined).map_err(|e| {
            CanonicalError::Malformed(format!("artifact {} unreadable: {e}", rel.display()))
        })?;
        if !resolved.starts_with(&self.root) {
            return Err(CanonicalError::Malformed(format!(
                "artifact resolves outside the run directory: {}",
                rel.display()
            )));
        }
        let meta = std::fs::metadata(&resolved)?;
        if !meta.is_file() {
            return Err(CanonicalError::Malformed(format!(
                "artifact is not a regular file: {}",
                rel.display()
            )));
        }
        if meta.len() > MAX_ARTIFACT_BYTES {
            return Err(CanonicalError::Malformed(format!(
                "artifact exceeds the size bound: {}",
                rel.display()
            )));
        }
        Ok(std::fs::read_to_string(&resolved)?)
    }
}

/// A resolved code verdict and the event id that carried it.
struct ResolvedAudit {
    event_id: String,
    facts: AuditFacts,
}

/// Parse the last JSON object line of a report as an envelope, if any.
fn report_envelope(text: &str) -> Option<Envelope> {
    for line in text.lines().rev() {
        let line = line.trim();
        if line.starts_with('{') && line.ends_with('}') {
            if let Ok(e) = serde_json::from_str::<Envelope>(line) {
                return Some(e);
            }
        }
    }
    None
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
