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

use crate::dto::{
    ArtifactField, ArtifactReadView, ArtifactRefView, RunArtifactsView, RunEventView, RunEventsView,
};

/// The most events the projection serves for one run.
const MAX_RUN_EVENTS: usize = 500;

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
    /// The Outline document the run froze its requirements from: the pinned
    /// source the writeback must concern.
    #[serde(default)]
    document_id: Option<String>,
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
    /// The commit the run recorded as approved, used to tie the structured
    /// writeback result to the exact audited commit.
    #[serde(default)]
    approved_commit: Option<String>,
}

/// The canonical structured writeback result the harness records in `state.json`
/// after the restricted writeback (protocol §12). It is the authoritative result
/// the reader derives from: it names the operation, whether the pinned source was
/// updated or preserved, the published managed document, the verification and the
/// source revision. The reader never infers any of this from report prose.
#[derive(Debug, Clone, Default, Deserialize)]
struct StateWriteback {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    verified: Option<bool>,
    /// The managed status document the harness published and read back.
    #[serde(default)]
    progress_document_id: Option<String>,
    /// How the pinned requirements/source document was handled.
    #[serde(default)]
    requirements_action: Option<String>,
    #[serde(default)]
    requirements_revision: Option<u32>,
}

/// The receipt the harness writes for a published managed document
/// (`outline-progress.json`). It ties the published document to the pinned
/// parent, this run and this user story, so the reader can establish that a
/// managed child is an authorized child of the run's source rather than an id
/// merely cited. `revision` is the published document's own revision, which the
/// harness may leave unrecorded (null).
#[derive(Debug, Clone, Deserialize)]
struct ProgressReceipt {
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    user_story: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    document_id: Option<String>,
    #[serde(default)]
    revision: Option<u32>,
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
    /// The structured writeback result, present once the harness has written it.
    #[serde(default)]
    outline_writeback: Option<StateWriteback>,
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
    to: Option<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    user_story: Option<String>,
    #[serde(default)]
    in_reply_to: Option<String>,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    requirements_sha256: Option<String>,
    #[serde(default)]
    plan_revision: Option<u32>,
    #[serde(default)]
    plan_sha256: Option<String>,
    #[serde(default)]
    iteration: Option<u32>,
    #[serde(default)]
    base_sha: Option<String>,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    artifact: Option<String>,
    // The digest the implementer's code-review request commits its report to, so
    // the submission's report bytes can be checked against what was submitted.
    #[serde(default)]
    artifact_sha256: Option<String>,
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
        // The provenance inputs are read through the same confined, regular-file,
        // size-bounded path as every other artifact: a symlinked or oversized
        // launcher/state/journal cannot escape the run or block the worker.
        let launcher_text = read_confined(&root, Path::new("launcher.json"), None)?
            .ok_or_else(|| CanonicalError::Malformed("launcher.json missing".into()))?;
        let launcher: RunLauncher = parse_json(&launcher_text, "launcher.json")?;
        let state_text = read_confined(&root, Path::new("state.json"), None)?
            .ok_or_else(|| CanonicalError::Malformed("state.json missing".into()))?;
        let state: RunState = parse_json(&state_text, "state.json")?;
        let events = parse_events(&read_confined(&root, Path::new("events.jsonl"), None)?)?;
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

    /// Project this run's event journal into safe, display-ready entries
    /// (L3). Only envelopes that belong to this run are projected,
    /// and each field is published only when its type, format or provenance
    /// makes it safe (see [`RunEventView`]); no free text is passed through. The
    /// list keeps journal order (oldest first) and is bounded to the newest
    /// `MAX_RUN_EVENTS`.
    pub fn run_events(&self, app_run_id: &str) -> RunEventsView {
        let mut events: Vec<RunEventView> = self
            .events
            .iter()
            .filter(|e| self.belongs(e))
            .map(|e| project_event(e, self.published_event_artifact(e)))
            .collect();
        let truncated = events.len() > MAX_RUN_EVENTS;
        if truncated {
            let drop = events.len() - MAX_RUN_EVENTS;
            events.drain(0..drop);
        }
        RunEventsView {
            app_run_id: app_run_id.to_string(),
            attached: true,
            events,
            truncated,
        }
    }

    /// The curated index of this run's artifacts (L3). The set is a
    /// fixed list of known files plus the audit reports this run's own events
    /// reference (never a directory scan). Each entry carries the preview class
    /// an open would return: `fields` for a known-schema structured artifact,
    /// `unavailable` for everything else. Presence is checked without reading the
    /// body.
    pub fn artifacts(&self, app_run_id: &str) -> RunArtifactsView {
        // (reference, label, category, kind)
        let fixed: [(&str, &str, &str, &str); 7] = [
            ("launcher.json", "Launcher manifest", "structured", "fields"),
            ("state.json", "Workflow state", "structured", "fields"),
            ("events.jsonl", "Event journal", "journal", "unavailable"),
            (
                "requirements.md",
                "Frozen requirements",
                "report",
                "unavailable",
            ),
            ("plan.md", "Plan", "report", "unavailable"),
            (
                "implementation.md",
                "Implementation report",
                "report",
                "unavailable",
            ),
            (
                "completion.md",
                "Completion report",
                "report",
                "unavailable",
            ),
        ];
        let mut items: Vec<ArtifactRefView> = fixed
            .iter()
            .map(|(r, label, category, kind)| ArtifactRefView {
                artifact_ref: (*r).to_string(),
                label: (*label).to_string(),
                category: (*category).to_string(),
                kind: (*kind).to_string(),
                exists: self.confined_exists(Path::new(r)),
            })
            .collect();

        // The audit reports this run cites in its own journal. Collected from
        // verdict events whose cited report correlates to a review request of
        // this run (see cited_audit_ref), deduplicated, in first-seen order.
        for e in self.events.iter().filter(|e| self.belongs(e)) {
            let Some(reference) = self.cited_audit_ref(e) else {
                continue;
            };
            if items.iter().any(|i| i.artifact_ref == reference) {
                continue;
            }
            let label = reference
                .rsplit('/')
                .next()
                .unwrap_or(reference)
                .to_string();
            items.push(ArtifactRefView {
                artifact_ref: reference.to_string(),
                label,
                category: "report".to_string(),
                kind: "unavailable".to_string(),
                exists: self.confined_exists(Path::new(reference)),
            });
        }

        RunArtifactsView {
            app_run_id: app_run_id.to_string(),
            attached: true,
            items,
        }
    }

    /// Open one artifact under the per-class content rule. A reference
    /// outside the curated index, a known-schema artifact that is present, or any
    /// other reference each map to exactly one of two classes: a structured
    /// `fields` projection whose values are controlled by type, format or
    /// provenance, or `unavailable`, which transmits no body and states why. A
    /// free-form prose body is never transmitted.
    pub fn read_artifact(&self, app_run_id: &str, artifact_ref: &str) -> ArtifactReadView {
        let index = self.artifacts(app_run_id);
        let Some(item) = index.items.iter().find(|i| i.artifact_ref == artifact_ref) else {
            return unavailable_read(
                app_run_id,
                artifact_ref,
                artifact_ref,
                "the reference is not in the run's artifact index",
            );
        };
        if !item.exists {
            return unavailable_read(
                app_run_id,
                artifact_ref,
                &item.label,
                "the artifact is not present",
            );
        }
        // Structured artifacts are projected from the already-parsed, typed
        // launcher and state, never from their raw bytes, so a value placed in a
        // field outside the whitelist is never emitted.
        let fields = match (item.category.as_str(), artifact_ref) {
            ("structured", "launcher.json") => vec![
                field(
                    "User story",
                    &safe_identifier_value(&self.launcher.user_story),
                ),
                field("Project", &safe_identifier_value(&self.launcher.project)),
                field(
                    "Review mode",
                    &closed_set(&self.launcher.review_mode, KNOWN_REVIEW_MODES),
                ),
                field(
                    "Decomposition",
                    &closed_set(&self.launcher.decomposition, KNOWN_DECOMPOSITIONS),
                ),
            ],
            ("structured", "state.json") => vec![
                field("Status", &closed_set(&self.state.status, KNOWN_STATUSES)),
                field("Plan revision", &self.state.plan.revision.to_string()),
                field("Code iteration", &self.state.code.iteration.to_string()),
            ],
            _ => {
                return unavailable_read(
                    app_run_id,
                    artifact_ref,
                    &item.label,
                    "free-form content has no safe preview representation; the reference is kept, the body is not transmitted",
                );
            }
        };
        ArtifactReadView {
            app_run_id: app_run_id.to_string(),
            artifact_ref: artifact_ref.to_string(),
            label: item.label.clone(),
            kind: "fields".to_string(),
            fields,
            reason: None,
        }
    }

    /// Whether a run-relative path resolves to a present regular file within the
    /// run directory, without reading its body.
    fn confined_exists(&self, rel: &Path) -> bool {
        if rel.is_absolute()
            || rel.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return false;
        }
        match std::fs::canonicalize(self.root.join(rel)) {
            Ok(resolved) => {
                resolved.starts_with(&self.root)
                    && std::fs::metadata(&resolved)
                        .map(|m| m.is_file())
                        .unwrap_or(false)
            }
            Err(_) => false,
        }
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

    /// The audit report reference a verdict event may publish: the canonical
    /// single/us name (auditor.md) derived from the review request the verdict
    /// replies to, correlated to this run. The verdict must be an auditor plan or
    /// code verdict; `request_for` resolves the implementer request of this run it
    /// replies to; that request must be the matching review-request kind carrying
    /// the revision (plan) or iteration (code); and the verdict's cited `artifact`
    /// must equal the name built from that family, that number and the request's
    /// event id. A free-text name, a lifecycle or cross-run event, or a name that
    /// does not match the derived one yields None, so no unqualified reference is
    /// published. No Git access: the correlation is from journal metadata only.
    fn cited_audit_ref<'a>(&self, verdict: &'a Envelope) -> Option<&'a str> {
        let artifact = verdict.artifact.as_deref()?;
        // The citing verdict must come from this run's pinned auditor, so a
        // reference is attested by the role the workflow authorizes to review.
        if verdict.from.as_deref() != Some(self.auditor()?) {
            return None;
        }
        let req = self.request_for(verdict)?;
        let req_id = req.event_id.as_deref()?;
        // The request id is incorporated into the published name; bound its form
        // exactly as the event-id and in_reply_to fields are bounded, so an
        // out-of-format journal string cannot reach a client through the name.
        if !safe_identifier(req_id) {
            return None;
        }
        let expected = match verdict.kind.as_str() {
            "PLAN_APPROVED" | "PLAN_CHANGES_REQUESTED" if req.kind == "PLAN_REVIEW_REQUEST" => {
                format!("audits/plan-r{}-{}.md", req.plan_revision?, req_id)
            }
            "CODE_APPROVED" | "CODE_CHANGES_REQUESTED" if req.kind == "CODE_REVIEW_REQUEST" => {
                format!("audits/code-i{}-{}.md", req.iteration?, req_id)
            }
            _ => return None,
        };
        (artifact == expected).then_some(artifact)
    }

    /// The reference an event may publish as its `artifact`: a fixed known file,
    /// or the correlated audit report a verdict cites (see [`cited_audit_ref`]).
    /// Any other value is omitted rather than shown.
    fn published_event_artifact(&self, e: &Envelope) -> Option<String> {
        let artifact = e.artifact.as_deref()?;
        if FIXED_ARTIFACT_REFS.contains(&artifact) {
            return Some(artifact.to_string());
        }
        self.cited_audit_ref(e).map(str::to_string)
    }

    /// Whether an envelope's user story and base commit, where present, name
    /// this run's. A missing field is permitted (an abridged journal ack); a
    /// present field that names another story or base breaks correlation. Used
    /// for the journal verdict, whose decisive copy is the immutable report.
    fn decision_scope_ok(&self, e: &Envelope) -> bool {
        e.user_story
            .as_deref()
            .is_none_or(|us| us == self.launcher.user_story)
            && match (e.base_sha.as_deref(), self.state.git.base_sha.as_deref()) {
                (Some(ev), Some(st)) => ev == st,
                _ => true,
            }
    }

    /// Whether an envelope carries the full decision context this run requires:
    /// the user story and the base commit, both present and this run's. Applied
    /// to the authoritative request and the immutable report (protocol §5), so an
    /// approval proves which story and base were reviewed (C013-01).
    fn decision_context_required(&self, e: &Envelope) -> bool {
        e.user_story.as_deref() == Some(self.launcher.user_story.as_str())
            && match (e.base_sha.as_deref(), self.state.git.base_sha.as_deref()) {
                (Some(ev), Some(st)) => ev == st,
                _ => false,
            }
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

        // The frozen requirements snapshot is the chain's requirements proof.
        let req_body = self.confined_read(Path::new(self.snapshot_name()), None)?;
        if content_hash(&req_body) != self.state.requirements.sha256 {
            return Err(CanonicalError::Malformed(
                "requirements snapshot does not hash to the requirements digest in state".into(),
            ));
        }

        // The plan submission is the Plan phase's proof. Before the first plan
        // submission there is no plan.md: the phase is pending, not an error.
        let (plan, review) = match self.confined_read_opt(Path::new("plan.md"), None)? {
            Some(plan_body) => {
                let plan_sha = content_hash(&plan_body);
                if plan_sha != self.state.plan.sha256 {
                    return Err(CanonicalError::Malformed(
                        "plan.md does not hash to the plan digest in state".into(),
                    ));
                }
                let review = self.resolve_review(repository)?;
                let plan_approved = self.state.plan.approved_sha256.as_deref()
                    == Some(self.state.plan.sha256.as_str())
                    && review.as_ref().is_some_and(|r| r.approved);
                (
                    Some(PlanFacts {
                        chain: chain.clone(),
                        approved: plan_approved,
                        report_ref: "plan.md".to_string(),
                        report_sha256: plan_sha,
                    }),
                    review,
                )
            }
            None => (None, None),
        };

        let current = self.current_commit(repository)?;
        let implementation = match &current {
            Some(commit) => Some(self.resolve_implementation(repository, commit)?),
            None => None,
        };
        let audit = match &current {
            Some(commit) => self.resolve_audit(repository, commit)?,
            None => None,
        };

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

    /// The submission proof for the current implementation: the implementer's own
    /// code-review request for this exact iteration, chain and commit, plus the
    /// frozen implementation report it referenced. The commit is the Git-resolved
    /// submission; the request and report make the phase traceable to a real
    /// submission rather than to a status.
    fn resolve_implementation(
        &self,
        repository: &Path,
        current_commit: &str,
    ) -> Result<ImplFacts, CanonicalError> {
        let chain = self.current_chain();
        let iter = self.state.code.iteration;
        let implementer = self.implementer();

        let mut request_event_id = String::new();
        let mut report_ref = String::new();
        let mut report_sha256 = String::new();
        let mut submission_verified = false;
        if let Some(req) = self.events.iter().find(|e| {
            e.kind == "CODE_REVIEW_REQUEST"
                && implementer.is_some()
                && e.from.as_deref() == implementer
                && self.belongs(e)
                && e.user_story
                    .as_deref()
                    .is_none_or(|us| us == self.launcher.user_story)
                && e.iteration == Some(iter)
                && e.requirements_sha256.as_deref() == Some(chain.requirements_sha256.as_str())
                && e.plan_sha256.as_deref() == Some(chain.plan_sha256.as_str())
                && e.plan_revision.is_none_or(|r| r == chain.plan_revision)
                && e.commit_sha
                    .as_deref()
                    .and_then(|c| resolve_opt(repository, c))
                    .as_deref()
                    == Some(current_commit)
        }) {
            request_event_id = req.event_id.clone().unwrap_or_default();
            if let Some(artifact) = req.artifact.as_deref() {
                if let Some(body) = self.confined_read_opt(Path::new(artifact), None)? {
                    let hash = content_hash(&body);
                    report_ref = artifact.to_string();
                    // The submission is verified only when the request committed
                    // to a report digest and the report's bytes match it. A
                    // request without a digest leaves the report unattested, so it
                    // is not presented as verified (C013-05).
                    submission_verified = req.artifact_sha256.as_deref() == Some(hash.as_str());
                    report_sha256 = hash;
                }
            }
        }

        Ok(ImplFacts {
            chain,
            iteration: iter,
            commit: current_commit.to_string(),
            request_event_id,
            report_ref,
            report_sha256,
            submission_verified,
        })
    }

    /// The plan-review verdict backing the Review phase: a processed auditor
    /// `PLAN_APPROVED` (or `PLAN_CHANGES_REQUESTED`) fully correlated to an
    /// implementer plan-review request for the current plan, backed by a report
    /// whose embedded envelope agrees on every decision field.
    fn resolve_review(&self, repository: &Path) -> Result<Option<ReviewFacts>, CanonicalError> {
        let chain = self.current_chain();
        if let Some(c) = self.correlate(repository, "PLAN_APPROVED", "PLAN_REVIEW_REQUEST", None)? {
            return Ok(Some(ReviewFacts {
                chain,
                approved: true,
                auditor: c.verdict_from,
                report_ref: c.report_ref,
                report_sha256: c.report_sha256,
            }));
        }
        if let Some(c) = self.correlate(
            repository,
            "PLAN_CHANGES_REQUESTED",
            "PLAN_REVIEW_REQUEST",
            None,
        )? {
            return Ok(Some(ReviewFacts {
                chain,
                approved: false,
                auditor: c.verdict_from,
                report_ref: c.report_ref,
                report_sha256: c.report_sha256,
            }));
        }
        Ok(None)
    }

    /// The code-review verdict for the current submission, with its event id so
    /// the writeback result can be correlated to it. Prefers an approval; falls
    /// back to a correlated changes-request so the Audit phase is traceable.
    fn resolve_audit(
        &self,
        repository: &Path,
        current_commit: &str,
    ) -> Result<Option<AuditFacts>, CanonicalError> {
        let chain = self.current_chain();
        for (kind, approved) in [("CODE_APPROVED", true), ("CODE_CHANGES_REQUESTED", false)] {
            if let Some(c) = self.correlate(
                repository,
                kind,
                "CODE_REVIEW_REQUEST",
                Some(current_commit),
            )? {
                return Ok(Some(AuditFacts {
                    chain,
                    iteration: self.state.code.iteration,
                    commit: current_commit.to_string(),
                    approved,
                    auditor: c.verdict_from,
                    request_event_id: c.request_event_id,
                    report_ref: c.report_ref,
                    report_sha256: c.report_sha256,
                }));
            }
        }
        Ok(None)
    }

    /// Resolve an admissible (request, verdict) pair for a phase and compare the
    /// request type, the peers, the event ids, the plan revision, the digests,
    /// and (for code) the iteration and commit across every applicable envelope:
    /// the journal request, the journal verdict, and the immutable report's
    /// embedded envelope. An abridged journal ack is completed by the report's
    /// envelope only when it concords; any divergence on a decision field rejects
    /// the pair. No value posted to the daemon is ever consulted.
    fn correlate(
        &self,
        repository: &Path,
        verdict_kind: &str,
        request_kind: &str,
        want_commit: Option<&str>,
    ) -> Result<Option<Correlated>, CanonicalError> {
        let chain = self.current_chain();
        let iter = self.state.code.iteration;
        for verdict in self.verdicts(verdict_kind) {
            let Some(request) = self.request_for(verdict) else {
                continue;
            };
            // The reply must be the matching request type. The authoritative
            // request carries the full decision context (protocol §5): it is
            // addressed to the assigned auditor, and names this run's user story,
            // base commit and plan revision. These are required, not merely
            // non-contradictory, so an approval always proves which story, base
            // and plan revision were reviewed (C013-01).
            if request.kind != request_kind {
                continue;
            }
            if request.to.as_deref() != self.auditor() {
                continue;
            }
            // The verdict is addressed to the implementer: a present recipient
            // that names anyone else is not this run's verdict (C013-01).
            if verdict
                .to
                .as_deref()
                .is_some_and(|to| Some(to) != self.implementer())
            {
                continue;
            }
            if !self.decision_context_required(request) {
                continue;
            }
            // The request pins the chain (and, for code, the submission).
            if request.requirements_sha256.as_deref() != Some(chain.requirements_sha256.as_str())
                || request.plan_sha256.as_deref() != Some(chain.plan_sha256.as_str())
            {
                continue;
            }
            if request.plan_revision != Some(chain.plan_revision) {
                continue;
            }
            if let Some(want) = want_commit {
                if request.iteration != Some(iter) {
                    continue;
                }
                if request
                    .commit_sha
                    .as_deref()
                    .and_then(|c| resolve_opt(repository, c))
                    .as_deref()
                    != Some(want)
                {
                    continue;
                }
            }
            // The immutable report must exist, be confined to audits/, and embed
            // an envelope that agrees with the verdict, the request and the chain.
            let Some(report_ref) = verdict.artifact.as_deref().map(str::to_string) else {
                continue;
            };
            let report_body = self.confined_read_report(&report_ref)?;
            let Some(embedded) = report_envelope(&report_body) else {
                continue;
            };
            if embedded.kind != verdict_kind
                || embedded.event_id != verdict.event_id
                || embedded.from != verdict.from
                || embedded.in_reply_to.as_deref() != request.event_id.as_deref()
                || !self.belongs(&embedded)
            {
                continue;
            }
            // The report reproduces the full decision: it is addressed to the
            // implementer and carries this run's story and base, required, so the
            // immutable copy that completes an abridged journal ack is itself
            // complete (C013-01).
            if embedded.to.as_deref() != self.implementer()
                || !self.decision_context_required(&embedded)
            {
                continue;
            }
            if embedded.requirements_sha256.as_deref() != Some(chain.requirements_sha256.as_str())
                || embedded.plan_sha256.as_deref() != Some(chain.plan_sha256.as_str())
            {
                continue;
            }
            // The immutable report must carry the plan revision and its own path,
            // not leave them out: it is what completes an abridged journal ack, so
            // its decision fields are required, not optional (C013-01).
            if embedded.plan_revision != Some(chain.plan_revision) {
                continue;
            }
            if embedded.artifact.as_deref() != Some(report_ref.as_str()) {
                continue;
            }
            if let Some(want) = want_commit {
                // The report must carry the decisive fields so an abridged ack is
                // completed by the immutable report, and only when it concords.
                if embedded.iteration != Some(iter) {
                    continue;
                }
                if embedded
                    .commit_sha
                    .as_deref()
                    .and_then(|c| resolve_opt(repository, c))
                    .as_deref()
                    != Some(want)
                {
                    continue;
                }
            }
            // The journal verdict's own fields, where present, must not diverge.
            if !xcheck(
                verdict.requirements_sha256.as_deref(),
                &chain.requirements_sha256,
            ) || !xcheck(verdict.plan_sha256.as_deref(), &chain.plan_sha256)
                || verdict
                    .plan_revision
                    .is_some_and(|r| r != chain.plan_revision)
                || !self.decision_scope_ok(verdict)
            {
                continue;
            }
            if let Some(want) = want_commit {
                if verdict.iteration.is_some_and(|it| it != iter) {
                    continue;
                }
                if verdict
                    .commit_sha
                    .as_deref()
                    .is_some_and(|c| resolve_opt(repository, c).as_deref() != Some(want))
                {
                    continue;
                }
            }
            return Ok(Some(Correlated {
                verdict_event_id: verdict.event_id.clone().unwrap_or_default(),
                verdict_from: verdict.from.clone().unwrap_or_default(),
                request_event_id: request.event_id.clone().unwrap_or_default(),
                report_ref,
                report_sha256: content_hash(&report_body),
            }));
        }
        Ok(None)
    }

    /// The canonical writeback result for the current audit, derived from the
    /// run's own state machine and the structured `outline_writeback` result in
    /// `state.json` (protocol §12), never inferred from report prose.
    ///
    /// A writeback event is this run's only when it comes from the implementer,
    /// belongs to the run, and replies to the exact accepted audit
    /// (`in_reply_to == audit_event_id`). A bare commit match is never enough: a
    /// commit may be audited more than once, so a publication tied to an earlier
    /// review of the same commit is excluded. The structured result then decides
    /// the outcome, linking the operation, the document actually published and
    /// verified, the source revision and the approved commit:
    ///
    /// - The authorized target is the run's pinned source document. A run whose
    ///   frozen source is not that document is a target violation (D2).
    /// - A verified update needs `action == UPDATED`, `verified == true`, the
    ///   structured result tied to the approved commit, and a concrete published
    ///   document: the source itself (`requirements_action == UPDATED`) or a
    ///   managed child (`progress_document_id`). A preserved source alone
    ///   (`SOURCE_UNCHANGED`) with no published document is not a verified update.
    /// - A run blocked after approval is a failure; anything else is pending. The
    ///   last correlated event wins, so a retry after a block supersedes it.
    pub fn writeback_result(
        &self,
        approved_commit: Option<&str>,
        audit_event_id: Option<&str>,
    ) -> Result<WritebackResult, CanonicalError> {
        match self
            .correlated_writeback(audit_event_id)
            .map(|e| e.kind.clone())
        {
            Some(kind) if kind == "OUTLINE_WRITEBACK_SKIPPED" => Ok(WritebackResult::Skipped),
            Some(kind) if kind == "OUTLINE_UPDATED" => {
                Ok(self.classify_structured_writeback(approved_commit))
            }
            _ => {
                // No correlated writeback success or skip. Once an audit has been
                // accepted, a run still in the BLOCKED state blocked at or after
                // approval, which is a writeback failure, not a pending result.
                if self.state.status == "BLOCKED" && audit_event_id.is_some() {
                    Ok(WritebackResult::Failed)
                } else {
                    Ok(WritebackResult::None)
                }
            }
        }
    }

    /// Classify a correlated `OUTLINE_UPDATED` from the structured writeback
    /// result in `state.json`, distinguishing a preserved source from a published
    /// document and the authorized document from an id merely cited.
    fn classify_structured_writeback(&self, approved_commit: Option<&str>) -> WritebackResult {
        let target = self.authorized_target();

        // The authorized target must be the document this run froze its source
        // from; otherwise the run concerns another document (D2).
        if let Some(source) = self.state.requirements.document_id.as_deref() {
            if source != target {
                return WritebackResult::WrongTarget {
                    target: source.to_string(),
                };
            }
        }

        let target = target.to_string();
        let Some(wb) = self.state.outline_writeback.as_ref() else {
            // The event is present but the harness has not recorded the
            // structured result yet: the update is not verifiable.
            return WritebackResult::Updated {
                target,
                published_document: None,
                revision: None,
                verified: false,
            };
        };

        let commit_tied = match (self.state.code.approved_commit.as_deref(), approved_commit) {
            (Some(recorded), Some(approved)) => recorded == approved,
            _ => false,
        };
        let base =
            wb.action.as_deref() == Some("UPDATED") && wb.verified == Some(true) && commit_tied;

        // Qualify the document actually published. The pinned source is published
        // in place (requirements_action == UPDATED), or a managed child is, which
        // must be established as an authorized child of the pinned source by its
        // receipt. A child cited without a concordant receipt is not published.
        if wb.requirements_action.as_deref() == Some("UPDATED") {
            return WritebackResult::Updated {
                target: target.clone(),
                published_document: Some(target),
                revision: wb.requirements_revision,
                verified: base,
            };
        }

        let Some(child) = wb
            .progress_document_id
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        else {
            // SOURCE_UNCHANGED with no published document: nothing was published,
            // so the update is not verifiable.
            return WritebackResult::Updated {
                target,
                published_document: None,
                revision: None,
                verified: false,
            };
        };

        // Establish first that the receipt describes THIS publication: it was
        // published, and it carries the declared child document, this exact run
        // and this user story. Only such a correlated receipt can rule on the
        // parent. run_id and user_story are required here (not merely
        // non-contradictory): a receipt that cannot prove it belongs to this run
        // and US proves nothing about this publication's destination.
        let correlated = self.progress_receipt().filter(|r| {
            r.status.as_deref() == Some("PUBLISHED")
                && r.document_id.as_deref() == Some(child)
                && r.run_id.as_deref().is_some()
                && r.run_id.as_deref() == self.launcher.run_id.as_deref()
                && r.user_story.as_deref() == Some(self.launcher.user_story.as_str())
        });

        // On a correlated receipt the parent decides, but only when it is actually
        // recorded. A present parent equal to the pinned target is the authorized
        // child; a present, different parent is a publication into another
        // document's tree (D2, 403). A receipt whose parent is absent, null or
        // empty does not state a destination, so it stays pending (409) like any
        // other incomplete proof, never a target violation.
        let parent = correlated.as_ref().and_then(|r| {
            r.parent_id
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
        });
        match (correlated.as_ref(), parent) {
            (Some(r), Some(p)) if p == target.as_str() => WritebackResult::Updated {
                target,
                published_document: Some(child.to_string()),
                revision: r.revision,
                verified: base,
            },
            (Some(_), Some(p)) => WritebackResult::WrongTarget {
                target: p.to_string(),
            },
            // Uncorrelated receipt, or correlated but with no recorded parent: the
            // child is unestablished, so the update is pending.
            _ => WritebackResult::Updated {
                target,
                published_document: Some(child.to_string()),
                revision: None,
                verified: false,
            },
        }
    }

    /// Read and parse the published-document receipt (`outline-progress.json`),
    /// confined to the run directory. A missing or malformed receipt is `None`.
    fn progress_receipt(&self) -> Option<ProgressReceipt> {
        let text = self
            .confined_read_opt(Path::new("outline-progress.json"), None)
            .ok()??;
        serde_json::from_str(&text).ok()
    }

    /// The last writeback event (`OUTLINE_UPDATED` or `OUTLINE_WRITEBACK_SKIPPED`)
    /// from the implementer, belonging to this run, that replies to the exact
    /// accepted audit. None when there is no current audit to correlate against.
    fn correlated_writeback(&self, audit_event_id: Option<&str>) -> Option<&Envelope> {
        let implementer = self.implementer()?;
        let audit = audit_event_id?;
        self.events.iter().rev().find(|e| {
            matches!(
                e.kind.as_str(),
                "OUTLINE_UPDATED" | "OUTLINE_WRITEBACK_SKIPPED"
            ) && e.from.as_deref() == Some(implementer)
                && self.belongs(e)
                && e.in_reply_to.as_deref() == Some(audit)
        })
    }

    /// The event id of the correlated writeback, so the conclusion trace binds to
    /// the exact validated writeback source event (DD3), not merely to a commit.
    pub fn correlated_writeback_event(&self, audit_event_id: Option<&str>) -> Option<String> {
        self.correlated_writeback(audit_event_id)
            .and_then(|e| e.event_id.clone())
    }

    /// The current approved code verdict's event id, commit and the request it
    /// replied to, for correlating the writeback. The request id lets the daemon
    /// confirm this approval is the one the projection concludes on, so a
    /// displayed writeback never binds to a different request. None when there is
    /// no current approval.
    pub fn approved_audit(
        &self,
        repository: &Path,
    ) -> Result<Option<ApprovedAudit>, CanonicalError> {
        let Some(current) = self.current_commit(repository)? else {
            return Ok(None);
        };
        match self.correlate(
            repository,
            "CODE_APPROVED",
            "CODE_REVIEW_REQUEST",
            Some(&current),
        )? {
            Some(c) => Ok(Some(ApprovedAudit {
                verdict_event_id: c.verdict_event_id,
                commit: current,
                request_event_id: c.request_event_id,
            })),
            None => Ok(None),
        }
    }

    /// Read a report reference, confined to the run's `audits/` directory.
    fn confined_read_report(&self, report_ref: &str) -> Result<String, CanonicalError> {
        self.confined_read(Path::new(report_ref), Some("audits"))
    }

    /// Read a run file as a bounded string, confined under the run directory (and
    /// under `require_prefix` when given).
    fn confined_read(
        &self,
        rel: &Path,
        require_prefix: Option<&str>,
    ) -> Result<String, CanonicalError> {
        read_confined(&self.root, rel, require_prefix)?.ok_or_else(|| {
            CanonicalError::Malformed(format!("artifact missing: {}", rel.display()))
        })
    }

    /// Like [`Self::confined_read`], but a missing file is `None` rather than an
    /// error, for artifacts that may not exist yet (the plan before submission,
    /// an implementation report).
    fn confined_read_opt(
        &self,
        rel: &Path,
        require_prefix: Option<&str>,
    ) -> Result<Option<String>, CanonicalError> {
        read_confined(&self.root, rel, require_prefix)
    }
}

/// The current approved code verdict: its event id, the commit it approved and
/// the code-review request it replied to.
pub struct ApprovedAudit {
    pub verdict_event_id: String,
    pub commit: String,
    pub request_event_id: String,
}

/// A fully correlated verdict: the verdict's event id and author, and the
/// immutable report that backs it with its re-hashed digest.
struct Correlated {
    verdict_event_id: String,
    verdict_from: String,
    request_event_id: String,
    report_ref: String,
    report_sha256: String,
}

/// Whether an optional field, when present, equals the expected value. A missing
/// field is permitted (an abridged ack); a present, different one is a conflict.
fn xcheck(opt: Option<&str>, expected: &str) -> bool {
    opt.is_none_or(|v| v == expected)
}

/// The closed set of workflow event types the projection publishes verbatim.
/// A journal type outside the set is shown as [`UNRECOGNIZED`] rather than
/// passed through, so a crafted free-text type cannot carry a value to display.
const KNOWN_EVENT_TYPES: &[&str] = &[
    "ENVIRONMENT_READY",
    "PLAN_REVIEW_REQUEST",
    "PLAN_CHANGES_REQUESTED",
    "PLAN_APPROVED",
    "CODE_REVIEW_REQUEST",
    "CODE_CHANGES_REQUESTED",
    "CODE_APPROVED",
    "REVIEW_REQUEST",
    "REVIEW_RESULT",
    "ARBITRATION_RESULT",
    "TICKET_REVIEW_REQUEST",
    "TICKET_REVIEW_RESULT",
    "BLOCKED",
    "ESCALATION_REQUESTED",
    "ESCALATION_GRANTED",
    "RESUME",
    "OUTLINE_UPDATING",
    "OUTLINE_UPDATED",
    "OUTLINE_WRITEBACK_SKIPPED",
    "COMPLETED",
];

/// The closed sets of review topology values the structured projection publishes.
const KNOWN_REVIEW_MODES: &[&str] = &["single", "multi"];
const KNOWN_DECOMPOSITIONS: &[&str] = &["us", "tickets"];

/// The closed set of workflow statuses the structured projection publishes.
const KNOWN_STATUSES: &[&str] = &[
    "INITIALIZING",
    "PLANNING",
    "PLAN_REVIEW",
    "IMPLEMENTING",
    "REVIEWING",
    "FIXING",
    "OUTLINE_UPDATING",
    "COMPLETED",
    "BLOCKED",
];

/// Shown in place of a value that is not a recognized member of its closed set.
const UNRECOGNIZED: &str = "unrecognized";

/// A value emitted only when it is a member of its closed set; otherwise the
/// safe placeholder, so a free-text journal or state value is never surfaced.
fn closed_set(value: &str, set: &[&str]) -> String {
    if set.contains(&value) {
        value.to_string()
    } else {
        UNRECOGNIZED.to_string()
    }
}

/// Whether a value is a safe opaque identifier: a bounded run of characters a
/// run id, agent name or event id uses. A value with any other byte is dropped
/// rather than shown, since it is not a value this field is allowed to carry.
fn safe_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Whether a value has the shape of an ISO-8601 instant: a bounded string of the
/// digits and separators a timestamp uses, nothing else.
fn looks_like_timestamp(s: &str) -> bool {
    (16..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b':' | b'T' | b'Z' | b'.' | b'+'))
}

/// An identifier value kept only when it passes [`safe_identifier`].
fn safe_identifier_value(s: &str) -> String {
    if safe_identifier(s) {
        s.to_string()
    } else {
        UNRECOGNIZED.to_string()
    }
}

/// Project one journal envelope into a safe display entry. Each field is
/// published only when its value meets the field's rule: the event type and
/// status against a closed set, identifiers and the timestamp against a format,
/// the commit against the Git-object shape, the artifact against path
/// confinement. A value that fails its rule is dropped or shown as a placeholder,
/// never passed through, so a field cannot carry free text to the display.
fn project_event(e: &Envelope, artifact: Option<String>) -> RunEventView {
    RunEventView {
        event_type: closed_set(&e.kind, KNOWN_EVENT_TYPES),
        event_id: e
            .event_id
            .as_deref()
            .filter(|v| safe_identifier(v))
            .map(str::to_string),
        in_reply_to: e
            .in_reply_to
            .as_deref()
            .filter(|v| safe_identifier(v))
            .map(str::to_string),
        from: e
            .from
            .as_deref()
            .filter(|v| safe_identifier(v))
            .map(str::to_string),
        to: e
            .to
            .as_deref()
            .filter(|v| safe_identifier(v))
            .map(str::to_string),
        iteration: e.iteration,
        plan_revision: e.plan_revision,
        commit: e
            .commit_sha
            .as_deref()
            .filter(|c| looks_like_commit(c))
            .map(str::to_string),
        timestamp: e
            .timestamp
            .as_deref()
            .filter(|t| looks_like_timestamp(t))
            .map(str::to_string),
        artifact,
    }
}

/// Whether a string is a plausible Git object name: 7 to 64 hexadecimal digits.
/// A value that is not is omitted rather than shown as a commit.
fn looks_like_commit(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The fixed run-relative references the artifact index always lists. A
/// reference published anywhere, in the index or in an event's `artifact` field,
/// must be one of these or an audit report a verdict of this run cites, so no
/// free-text journal path reaches a client as a reference or a label.
const FIXED_ARTIFACT_REFS: [&str; 7] = [
    "launcher.json",
    "state.json",
    "events.jsonl",
    "requirements.md",
    "plan.md",
    "implementation.md",
    "completion.md",
];

fn field(label: &str, value: &str) -> ArtifactField {
    ArtifactField {
        label: label.to_string(),
        value: value.to_string(),
    }
}

/// Build an `unavailable` read: no body, a reason, the reference kept.
fn unavailable_read(
    app_run_id: &str,
    artifact_ref: &str,
    label: &str,
    reason: &str,
) -> ArtifactReadView {
    ArtifactReadView {
        app_run_id: app_run_id.to_string(),
        artifact_ref: artifact_ref.to_string(),
        label: label.to_string(),
        kind: "unavailable".to_string(),
        fields: Vec::new(),
        reason: Some(reason.to_string()),
    }
}

/// Resolve a revision to a canonical SHA, or `None` when it does not resolve, so
/// a single bad reference excludes a candidate rather than failing the read.
fn resolve_opt(repository: &Path, rev: &str) -> Option<String> {
    projects::resolve_commit(repository, rev, GIT_TIMEOUT)
        .ok()
        .flatten()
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

/// Read a file under `root` (and under `require_prefix` when given) as a bounded
/// string: the declared path may not be absolute or climb out, the resolved path
/// must stay under the root and the required prefix, and the target must be a
/// regular file within the size bound. A missing target is `Ok(None)`. This one
/// gate guards every artifact, including the launcher, state and journal.
fn read_confined(
    root: &Path,
    rel: &Path,
    require_prefix: Option<&str>,
) -> Result<Option<String>, CanonicalError> {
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
    let joined = root.join(rel);
    let resolved = match std::fs::canonicalize(&joined) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(CanonicalError::Malformed(format!(
                "artifact {} unreadable: {e}",
                rel.display()
            )))
        }
    };
    if !resolved.starts_with(root) {
        return Err(CanonicalError::Malformed(format!(
            "artifact resolves outside the run directory: {}",
            rel.display()
        )));
    }
    if let Some(prefix) = require_prefix {
        if !resolved.starts_with(root.join(prefix)) {
            return Err(CanonicalError::Malformed(format!(
                "artifact resolves outside {prefix}/: {}",
                rel.display()
            )));
        }
    }
    // Open and read through the shared bounded reader: it inspects the opened
    // descriptor (a FIFO, device or directory is rejected, not blocked on) and
    // bounds the read on that same descriptor, so neither the type check nor the
    // size bound can be defeated by a change between a stale stat and the read.
    let bytes = match a2a_core::bounded_read::read_file_bounded(&resolved, MAX_ARTIFACT_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            return Err(CanonicalError::Malformed(format!(
                "artifact is not a bounded regular file: {}: {e}",
                rel.display()
            )))
        }
        Err(e) => return Err(CanonicalError::Io(e)),
    };
    let text = String::from_utf8(bytes).map_err(|e| {
        CanonicalError::Malformed(format!(
            "artifact is not valid UTF-8: {}: {e}",
            rel.display()
        ))
    })?;
    Ok(Some(text))
}

fn parse_json<T: for<'de> Deserialize<'de>>(text: &str, what: &str) -> Result<T, CanonicalError> {
    serde_json::from_str(text).map_err(|e| CanonicalError::Malformed(format!("{what}: {e}")))
}

fn parse_events(text: &Option<String>) -> Result<Vec<Envelope>, CanonicalError> {
    let Some(text) = text else {
        return Ok(Vec::new());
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
