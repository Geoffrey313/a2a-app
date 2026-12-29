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

use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use a2a_core::multi_audit::{
    ArbitrationFacts, LeafAuditReport, LeafVerdict, MultiAudit, MultiAuditRound, RoundKind,
};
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

/// The assigned agents recorded in the harness launcher. In a multi-audit
/// topology `auditor` is the arbiter (the sole outer-verdict sender, equal to
/// `arbitrator`), `auditors` maps each leaf role id to its agent name, and the
/// arbiter is both of them.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LauncherAgents {
    #[serde(default)]
    pub implementer: Option<String>,
    #[serde(default)]
    pub auditor: Option<String>,
    #[serde(default)]
    pub auditors: BTreeMap<String, String>,
    #[serde(default)]
    pub arbitrator: Option<String>,
}

/// A pinned review role's identity and scope, from the launcher `agent_roles`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RoleSpec {
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub focus: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

/// The default decomposition when the launcher omits the field. Legacy manifests
/// that predate ticket decomposition omit it and mean `us` (protocol section 11).
fn default_decomposition() -> String {
    "us".to_string()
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
    /// Omitted by legacy manifests, which mean `us` (protocol section 11).
    #[serde(default = "default_decomposition")]
    pub decomposition: String,
    #[serde(default)]
    pub agent_roles: BTreeMap<String, RoleSpec>,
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
    /// The run's own working branch, recorded in its canonical state.
    #[serde(default)]
    branch: Option<String>,
    /// The run's own worktree path, recorded in its canonical state.
    #[serde(default)]
    worktree: Option<String>,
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
    /// The event id of the request the run is currently waiting on, when it is
    /// waiting on one. Additive (A2A-US-015): recovery correlates the pending
    /// demand to its event; its absence is a legitimate "nothing pending"
    /// signal. This does not alter the US-013 verdict projection.
    #[serde(default)]
    pending_event_id: Option<String>,
    /// The structured writeback result, present once the harness has written it.
    #[serde(default)]
    outline_writeback: Option<StateWriteback>,
}

impl RunState {
    /// The base commit the run recorded, for the attach identifier check.
    pub fn git_base_sha(&self) -> Option<&str> {
        self.git.base_sha.as_deref()
    }

    /// The run's own working branch, recorded in its canonical state.
    pub fn git_branch(&self) -> Option<&str> {
        self.git.branch.as_deref()
    }

    /// The run's own worktree path, recorded in its canonical state.
    pub fn git_worktree(&self) -> Option<&str> {
        self.git.worktree.as_deref()
    }

    /// The event id of the request the run is currently waiting on, if any.
    pub fn pending_event_id(&self) -> Option<&str> {
        self.pending_event_id.as_deref()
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
    // Multi-audit child correlation (protocol section 10): the outer request a
    // leaf child envelope belongs to, and the leaf role it was dispatched to.
    #[serde(default)]
    parent_request_id: Option<String>,
    #[serde(default)]
    review_role: Option<String>,
    // Lifecycle-control acknowledgment fields (A2A-US-015). Additive and
    // ignored by every other reader: a `control_ack` event the coordinator
    // writes correlates its decision to one committed control action by the
    // action id and the committed version that made it applicable.
    #[serde(default)]
    action_id: Option<String>,
    #[serde(default)]
    applicable_at_cursor: Option<u64>,
    #[serde(default)]
    decision: Option<String>,
}

/// One leaf entry of a review-local journal (`review.json.children[role]`): the
/// arbiter's child request to the leaf, the leaf's response and the SHA-256 of
/// the leaf's immutable report. The journal's `delivery` bookkeeping is ignored:
/// a present, correlated response is the handoff evidence the reader relies on.
#[derive(Debug, Clone, Deserialize)]
struct ReviewChild {
    #[serde(default)]
    request: Option<Envelope>,
    #[serde(default)]
    response: Option<Envelope>,
    #[serde(default)]
    report_sha256: Option<String>,
}

/// A review-local journal (`review.json`), the arbiter's private record for one
/// outer request: the outer request and verdict envelopes, the status, and each
/// expected leaf role's child request, response and report digest (section 10).
#[derive(Debug, Clone, Deserialize)]
struct ReviewJournal {
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    parent_request: Option<Envelope>,
    #[serde(default)]
    final_response: Option<Envelope>,
    #[serde(default)]
    children: BTreeMap<String, ReviewChild>,
}

/// A lifecycle-control acknowledgment read from a coordinator's canonical
/// journal. Its fields are the minimal correlation the daemon needs to confirm
/// one action under the verified run identity: the run it belongs to, the
/// action id, the committed version that made the action applicable, the
/// decision, and the author.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlAckRead {
    pub run_id: Option<String>,
    pub action_id: String,
    pub applicable_at_cursor: Option<u64>,
    pub decision: String,
    pub from: Option<String>,
}

/// How a run's recorded pending demand correlates to its journal.
/// See [`CanonicalRun::pending_demand`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingDemandKind {
    None,
    Correlated,
    Uncorrelated,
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

    /// How the run's recorded pending demand correlates to its journal
    /// (A2A-US-015 D3). A pending demand is a *request* the run is genuinely
    /// waiting on: a request-kind envelope (`*_REQUEST`), carrying both roles,
    /// belonging to this run, and not yet answered by a later reply. Anything
    /// else a `pending_event_id` might point at, in particular a historical
    /// verdict such as `CODE_APPROVED`, is not a pending demand and does not let
    /// recovery read the run as settled.
    ///
    /// - `None`: the run records no pending demand. Whether that absence is
    ///   legitimate is a per-phase decision the recovery verdict makes, not this
    ///   method.
    /// - `Correlated`: the recorded id is a genuine, still-open request of this
    ///   run.
    /// - `Uncorrelated`: a recorded id that is missing, of the wrong kind or
    ///   roles, for another run, or already answered.
    pub fn pending_demand(&self) -> PendingDemandKind {
        let Some(id) = self.state.pending_event_id.as_deref() else {
            return PendingDemandKind::None;
        };
        let Some(demand) = self
            .events
            .iter()
            .find(|e| e.event_id.as_deref() == Some(id))
        else {
            return PendingDemandKind::Uncorrelated;
        };
        // The request the current phase expects: its exact type, and the roles it
        // must run between. A phase that expects no request has no expected type,
        // so any recorded demand there is Uncorrelated (its legitimate evidence
        // is absence, which the verdict checks separately).
        let Some(expected_kind) = self.expected_request_kind() else {
            return PendingDemandKind::Uncorrelated;
        };
        // The demand must name this run: a demand that carries no run id, or a
        // different one, is not the pending demand of this run even from the
        // right roles (D3, envelope §5), so it leaves the verdict pending.
        let belongs = demand
            .run_id
            .as_deref()
            .is_some_and(|r| Some(r) == self.run_id());
        let kind_ok = demand.kind == expected_kind;
        // Roles must run from the implementer to the auditor; reversed or absent
        // roles are not the pending demand this phase awaits.
        let roles_ok = self.coordinator().is_some()
            && self.auditor().is_some()
            && demand.from.as_deref() == self.coordinator()
            && demand.to.as_deref() == self.auditor();
        // A request already answered by a later reply is no longer pending.
        let answered = self
            .events
            .iter()
            .any(|e| e.in_reply_to.as_deref() == Some(id));
        if belongs && kind_ok && roles_ok && !answered {
            PendingDemandKind::Correlated
        } else {
            PendingDemandKind::Uncorrelated
        }
    }

    /// Whether the run's status is one that legitimately awaits a pending
    /// request (a verdict). At these phases a `Complete` recovery requires a
    /// correlated pending demand; at any other phase the legitimate evidence is
    /// the absence of one (A2A-US-015 D3 `required_evidence`).
    pub fn awaits_pending_request(&self) -> bool {
        self.expected_request_kind().is_some()
    }

    /// The exact request type the current phase awaits, or `None` when the phase
    /// legitimately awaits no request. Plan review awaits a plan-review request;
    /// code review awaits a code-review request.
    fn expected_request_kind(&self) -> Option<&'static str> {
        match self.state.status.as_str() {
            "PLAN_REVIEW" => Some("PLAN_REVIEW_REQUEST"),
            "REVIEWING" => Some("CODE_REVIEW_REQUEST"),
            _ => None,
        }
    }

    /// The agent that drives this run, pinned from the launcher. A lifecycle
    /// acknowledgment is honored only when its author is this coordinator, so a
    /// receipt with no author or a different author never confirms an action
    /// (A2A-US-015, §3bis). When the launcher names no driver, no author can be
    /// verified and no receipt confirms.
    pub fn coordinator(&self) -> Option<&str> {
        self.launcher.agents.implementer.as_deref()
    }

    /// Every lifecycle-control acknowledgment in the journal, read-only and
    /// additive: this does not touch the verdict-correlation reads US-013
    /// relies on. A `control_ack` without an action id is skipped.
    pub fn control_acks(&self) -> Vec<ControlAckRead> {
        self.events
            .iter()
            .filter(|e| e.kind == "control_ack")
            .filter_map(|e| {
                e.action_id.as_ref().map(|action_id| ControlAckRead {
                    run_id: e.run_id.clone(),
                    action_id: action_id.clone(),
                    applicable_at_cursor: e.applicable_at_cursor,
                    decision: e.decision.clone().unwrap_or_default(),
                    from: e.from.clone(),
                })
            })
            .collect()
    }

    /// Whether the run's topology is single/us.
    pub fn is_single_us(&self) -> bool {
        self.launcher.review_mode == "single" && self.launcher.decomposition == "us"
    }

    /// Whether the run's topology is multi/us.
    pub fn is_multi_us(&self) -> bool {
        self.launcher.review_mode == "multi" && self.launcher.decomposition == "us"
    }

    /// Whether the run is us-decomposed (single or multi), the topologies the
    /// review features support attaching. Tickets decomposition stays out of scope.
    pub fn is_us(&self) -> bool {
        self.launcher.decomposition == "us"
            && (self.launcher.review_mode == "single" || self.launcher.review_mode == "multi")
    }

    /// The pinned review mode, for the attach topology-equality check.
    pub fn review_mode(&self) -> &str {
        &self.launcher.review_mode
    }

    /// The pinned decomposition, resolved to its `us` default when the launcher
    /// omitted it, for the attach topology-equality check.
    pub fn decomposition(&self) -> &str {
        &self.launcher.decomposition
    }

    /// The pinned arbiter in a multi topology: the sole outer-verdict sender. It
    /// equals `agents.auditor` by the protocol; prefer the explicit `arbitrator`.
    fn arbitrator(&self) -> Option<&str> {
        self.launcher
            .agents
            .arbitrator
            .as_deref()
            .or(self.launcher.agents.auditor.as_deref())
    }

    /// The pinned leaf roles, sorted, each with its agent name.
    fn expected_roles(&self) -> Vec<String> {
        self.launcher.agents.auditors.keys().cloned().collect()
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

    /// Project the multi-audit review (protocol section 10) for this run: the
    /// current plan round and the current code round, each derived from the outer
    /// request in the global journal, the review-local `review.json` journal and
    /// the immutable leaf and arbitration reports. Leaf requests and responses are
    /// read from `review.json.children`, never from the global journal, and each
    /// leaf report is re-hashed against its recorded digest. Returns an empty
    /// projection for a run that pins no leaf roles.
    pub fn multi_audit(&self, repository: &Path) -> Result<MultiAudit, CanonicalError> {
        if self.expected_roles().is_empty() || self.arbitrator().is_none() {
            return Ok(MultiAudit::from_rounds(Vec::new()));
        }
        let mut rounds = Vec::new();
        if let Some(round) = self.plan_round()? {
            rounds.push(round);
        }
        if let Some(round) = self.code_round(repository)? {
            rounds.push(round);
        }
        Ok(MultiAudit::from_rounds(rounds))
    }

    /// The current plan round, keyed by the implementer's outer plan-review
    /// request for the current chain. `None` before any plan review was requested.
    fn plan_round(&self) -> Result<Option<MultiAuditRound>, CanonicalError> {
        let chain = self.current_chain();
        let Some(outer) = self.outer_request("PLAN_REVIEW_REQUEST", None) else {
            return Ok(None);
        };
        let outer_id = outer.event_id.clone().unwrap_or_default();
        let dir = format!(
            "audits/plan/revision-{:02}/{}",
            chain.plan_revision, outer_id
        );
        self.build_round(
            RoundKind::Plan,
            chain.plan_revision,
            outer,
            &dir,
            None,
            None,
        )
    }

    /// The current code round, keyed by the implementer's outer code-review
    /// request for the current submission. `None` before any submission.
    fn code_round(&self, repository: &Path) -> Result<Option<MultiAuditRound>, CanonicalError> {
        let Some(commit) = self.current_commit(repository)? else {
            return Ok(None);
        };
        let iter = self.state.code.iteration;
        let Some(outer) = self.outer_request("CODE_REVIEW_REQUEST", Some((repository, &commit)))
        else {
            return Ok(None);
        };
        let outer_id = outer.event_id.clone().unwrap_or_default();
        let dir = format!("audits/code/iteration-{iter:02}/{outer_id}");
        self.build_round(
            RoundKind::Code,
            iter,
            outer,
            &dir,
            Some(commit.clone()),
            Some((repository, commit)),
        )
    }

    /// The implementer's outer review request to the arbiter for the current
    /// chain. For a code round, `commit` also pins the submission's iteration and
    /// resolved commit.
    fn outer_request(&self, kind: &str, commit: Option<(&Path, &str)>) -> Option<&Envelope> {
        let chain = self.current_chain();
        let implementer = self.implementer();
        let arbitrator = self.arbitrator();
        self.events.iter().find(|e| {
            e.kind == kind
                && implementer.is_some()
                && e.from.as_deref() == implementer
                && e.to.as_deref() == arbitrator
                && self.belongs(e)
                && e.requirements_sha256.as_deref() == Some(chain.requirements_sha256.as_str())
                && e.plan_sha256.as_deref() == Some(chain.plan_sha256.as_str())
                && e.plan_revision == Some(chain.plan_revision)
                && match commit {
                    None => true,
                    Some((repo, want)) => {
                        e.iteration == Some(self.state.code.iteration)
                            && e.commit_sha
                                .as_deref()
                                .and_then(|c| resolve_opt(repo, c))
                                .as_deref()
                                == Some(want)
                    }
                }
        })
    }

    /// Build a round from its review-local journal. When the journal is missing or
    /// does not correspond to the outer request, the round is reported as still
    /// collecting with no leaves, so an in-progress review is still visible.
    fn build_round(
        &self,
        kind: RoundKind,
        index: u32,
        outer: &Envelope,
        dir: &str,
        commit: Option<String>,
        verify_commit: Option<(&Path, String)>,
    ) -> Result<Option<MultiAuditRound>, CanonicalError> {
        let chain = self.current_chain();
        let expected = self.expected_roles();
        let outer_kind = match kind {
            RoundKind::Plan => "PLAN_REVIEW_REQUEST",
            RoundKind::Code => "CODE_REVIEW_REQUEST",
        };
        let outer_id = outer.event_id.as_deref().unwrap_or_default();

        // Default to a still-collecting round, then fill it in when a trustworthy
        // review journal for this exact outer request is present.
        let mut status = "COLLECTING".to_string();
        let mut leaves = Vec::new();
        let mut arbitration = None;

        if let Some(text) =
            self.confined_read_opt(Path::new(&format!("{dir}/review.json")), Some("audits"))?
        {
            if let Ok(journal) = serde_json::from_str::<ReviewJournal>(&text) {
                // The journal must be this review's: its recorded outer request
                // must be the exact event logged globally for this round (every
                // authoritative field, not merely the id/peers/kind), and the
                // journal's run id, when recorded, must be this run's.
                let run_id_ok = journal
                    .run_id
                    .as_deref()
                    .is_none_or(|id| Some(id) == self.launcher.run_id.as_deref());
                let parent_ok = run_id_ok
                    && journal
                        .parent_request
                        .as_ref()
                        .is_some_and(|p| authoritative_match(p, outer));
                if parent_ok {
                    status = journal
                        .status
                        .clone()
                        .unwrap_or_else(|| "COLLECTING".to_string());
                    let commit_ref = verify_commit.as_ref().map(|(r, c)| (*r, c.as_str()));
                    for role in &expected {
                        if let Some(child) = journal.children.get(role) {
                            if let Some(leaf) =
                                self.leaf_report(role, outer, outer_kind, dir, child, commit_ref)?
                            {
                                leaves.push(leaf);
                            }
                        }
                    }
                    arbitration = self.arbitration_facts(&journal, outer, outer_kind, dir)?;
                }
            }
        }

        Ok(Some(MultiAuditRound {
            kind,
            index,
            outer_request_id: outer_id.to_string(),
            chain,
            commit,
            expected_roles: expected,
            journal_status: status,
            leaves,
            arbitration,
        }))
    }

    /// Validate and read one leaf from the review journal: the child request and
    /// response correlate through `review.json`, carry the pinned role, peers and
    /// version fields, the response's verdict type belongs to the round's phase,
    /// and the immutable report re-hashes to the recorded digest and embeds a
    /// response envelope equal to the recorded one on every authoritative field.
    /// A leaf that fails any correlation check, or whose report is missing, is
    /// dropped. An identified report that only exceeds the read bound is returned
    /// unverified, with its reference and the recorded digest, so it is shown but
    /// never counts as reconciled evidence.
    fn leaf_report(
        &self,
        role: &str,
        outer: &Envelope,
        outer_kind: &str,
        dir: &str,
        child: &ReviewChild,
        commit: Option<(&Path, &str)>,
    ) -> Result<Option<LeafAuditReport>, CanonicalError> {
        let outer_id = outer.event_id.as_deref().unwrap_or_default();
        let (Some(req), Some(resp)) = (child.request.as_ref(), child.response.as_ref()) else {
            return Ok(None);
        };
        let Some(name) = self.launcher.agents.auditors.get(role).map(String::as_str) else {
            return Ok(None);
        };
        let arbitrator = self.arbitrator();

        // The child request: dispatched by the arbiter to this leaf, for this
        // outer request and role, over the exact immutable scope of the external
        // request (requirements, plan, revision, iteration, base and commit).
        let request_ok = req.parent_request_id.as_deref() == Some(outer_id)
            && req.review_role.as_deref() == Some(role)
            && req.from.as_deref() == arbitrator
            && req.to.as_deref() == Some(name)
            && req.kind == outer_kind
            && scope_matches(req, outer)
            && self.commit_fields_ok(req, commit);
        if !request_ok {
            return Ok(None);
        }

        // The child response: from this leaf to the arbiter, replying to its own
        // child request, carrying a leaf verdict of the round's phase, this outer
        // id and role, and the same immutable scope as the external request.
        let Some(verdict) = leaf_verdict(&resp.kind) else {
            return Ok(None);
        };
        let response_ok = verdict_matches_phase(&resp.kind, outer_kind)
            && resp.in_reply_to.as_deref() == req.event_id.as_deref()
            && resp.from.as_deref() == Some(name)
            && resp.to.as_deref() == arbitrator
            && resp.parent_request_id.as_deref() == Some(outer_id)
            && resp.review_role.as_deref() == Some(role)
            && resp.event_id.is_some()
            && resp.event_id != req.event_id
            && scope_matches(resp, outer)
            && self.commit_fields_ok(resp, commit);
        if !response_ok {
            return Ok(None);
        }

        // The immutable report: in this review's directory, named for the role
        // and its engine. Its reference and digest are established from the
        // correlated response before any read, so an identified report that only
        // exceeds the read bound is still surfaced (unverified) by reference.
        let Some(report_ref) = resp.artifact.as_deref() else {
            return Ok(None);
        };
        let engine = self
            .launcher
            .agent_roles
            .get(role)
            .and_then(|r| r.engine.clone());
        if !leaf_report_path_ok(report_ref, dir, role, engine.as_deref()) {
            return Ok(None);
        }
        let focus = self
            .launcher
            .agent_roles
            .get(role)
            .and_then(|r| r.focus.clone());
        let recorded = child.report_sha256.clone().unwrap_or_default();

        match read_confined_report(&self.root, Path::new(report_ref))? {
            // Absent: the report is not reconciled, so the leaf is not surfaced.
            ReportRead::Missing => Ok(None),
            // Identified but out of bound: keep the reference and recorded digest
            // with an explicit unverified state, outside the verified evidence.
            ReportRead::Oversize => Ok(Some(LeafAuditReport {
                role: role.to_string(),
                auditor: name.to_string(),
                engine,
                focus,
                verdict,
                report_ref: report_ref.to_string(),
                report_sha256: recorded,
                verified: false,
                body: None,
            })),
            // Present: re-hash to the recorded digest and confirm the embedded
            // response envelope equals the recorded one on every authoritative
            // field. A tampered or mismatched report drops the leaf.
            ReportRead::Present(body) => {
                let sha = content_hash(&body);
                if Some(sha.as_str()) != child.report_sha256.as_deref() {
                    return Ok(None);
                }
                let Some(embedded) = report_envelope(&body) else {
                    return Ok(None);
                };
                if !authoritative_match(&embedded, resp) {
                    return Ok(None);
                }
                Ok(Some(LeafAuditReport {
                    role: role.to_string(),
                    auditor: name.to_string(),
                    engine,
                    focus,
                    verdict,
                    report_ref: report_ref.to_string(),
                    report_sha256: sha,
                    verified: true,
                    body: Some(body),
                }))
            }
        }
    }

    /// Validate and read the arbitration from the review journal's final
    /// response: the outer verdict from the arbiter to the implementer, of the
    /// round's phase, replying to the outer request, backed by `arbitration.md`
    /// which embeds an outer response envelope equal to the recorded one on every
    /// authoritative field. `covered_roles` are only the leaves whose recorded
    /// report digest the arbitration body actually cites. `processed` is true
    /// only when the exact outer verdict is logged in the run journal and carried
    /// in the run's processed events, so a local decision is never shown as
    /// confirmed. An identified-but-oversize arbitration is surfaced by reference
    /// with no verified body, covering nothing and unprocessed.
    fn arbitration_facts(
        &self,
        journal: &ReviewJournal,
        outer: &Envelope,
        outer_kind: &str,
        dir: &str,
    ) -> Result<Option<ArbitrationFacts>, CanonicalError> {
        let outer_id = outer.event_id.as_deref().unwrap_or_default();
        let Some(fr) = journal.final_response.as_ref() else {
            return Ok(None);
        };
        let Some(verdict) = leaf_verdict(&fr.kind) else {
            return Ok(None);
        };
        let arbitrator = self.arbitrator();
        let report_ref = format!("{dir}/arbitration.md");
        // The outer verdict replies to the external request, of its phase, and
        // carries the exact immutable scope of that request (requirements, plan,
        // revision, iteration, base and commit), so the decision provably bears
        // on the same submission that was reviewed.
        let outer_ok = verdict_matches_phase(&fr.kind, outer_kind)
            && fr.from.as_deref() == arbitrator
            && fr.to.as_deref() == self.implementer()
            && fr.in_reply_to.as_deref() == Some(outer_id)
            && fr.artifact.as_deref() == Some(report_ref.as_str())
            && scope_matches(fr, outer);
        if !outer_ok {
            return Ok(None);
        }

        // The outer verdict is confirmed only when the exact envelope recorded in
        // the review journal is also logged globally (from the arbiter, to the
        // implementer, replying to the outer request) and carried in the run's
        // processed events. Either alone is a local decision, not a received one.
        let logged = fr
            .event_id
            .as_deref()
            .and_then(|id| {
                self.events
                    .iter()
                    .find(|e| e.event_id.as_deref() == Some(id))
            })
            .is_some_and(|e| authoritative_match(e, fr));
        let in_processed = fr
            .event_id
            .as_deref()
            .is_some_and(|id| self.state.processed_event_ids.iter().any(|p| p == id));
        let processed = logged && in_processed;

        let arbitrator_name = arbitrator.unwrap_or_default().to_string();

        match read_confined_report(&self.root, Path::new(&report_ref))? {
            ReportRead::Missing => Ok(None),
            // Identified but out of bound: the body cannot be verified, so the
            // arbitration covers no leaf and is not confirmed, yet its reference
            // is kept with an explicit unavailable state.
            ReportRead::Oversize => Ok(Some(ArbitrationFacts {
                arbitrator: arbitrator_name,
                verdict,
                report_ref,
                report_sha256: String::new(),
                covered_roles: Vec::new(),
                processed: false,
                body: None,
            })),
            ReportRead::Present(body) => {
                let Some(embedded) = report_envelope(&body) else {
                    return Ok(None);
                };
                if !authoritative_match(&embedded, fr) {
                    return Ok(None);
                }

                // A leaf is covered only when one citation entry of the
                // arbitration body pairs the leaf's report file with its recorded
                // digest. The arbiter writes one entry per leaf (one line: the
                // role report name, relative to the round directory, beside its
                // digest), so the pair is read within a single line. Both present
                // but in separate entries (crossed citations, a file beside the
                // wrong digest) does not cover the role: a digest found under
                // another file never counts.
                let covered_roles = journal
                    .children
                    .iter()
                    .filter(|(_, c)| {
                        let digest = c.report_sha256.as_deref().map(str::trim).unwrap_or("");
                        let name = c
                            .response
                            .as_ref()
                            .and_then(|r| r.artifact.as_deref())
                            .map(report_file_name)
                            .unwrap_or("");
                        !digest.is_empty()
                            && !name.is_empty()
                            && body
                                .lines()
                                .any(|line| line.contains(name) && line.contains(digest))
                    })
                    .map(|(role, _)| role.clone())
                    .collect();

                Ok(Some(ArbitrationFacts {
                    arbitrator: arbitrator_name,
                    verdict,
                    report_ref,
                    report_sha256: content_hash(&body),
                    covered_roles,
                    processed,
                    body: Some(body),
                }))
            }
        }
    }

    /// Whether an envelope's iteration and commit, where a code round pins them,
    /// match the current submission. Plan rounds pin neither.
    fn commit_fields_ok(&self, e: &Envelope, commit: Option<(&Path, &str)>) -> bool {
        match commit {
            None => true,
            Some((repo, want)) => {
                e.iteration == Some(self.state.code.iteration)
                    && e.commit_sha
                        .as_deref()
                        .and_then(|c| resolve_opt(repo, c))
                        .as_deref()
                        == Some(want)
            }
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

/// Map a verdict envelope type to the phase-independent leaf verdict.
fn leaf_verdict(kind: &str) -> Option<LeafVerdict> {
    match kind {
        "PLAN_APPROVED" | "CODE_APPROVED" => Some(LeafVerdict::Approved),
        "PLAN_CHANGES_REQUESTED" | "CODE_CHANGES_REQUESTED" => Some(LeafVerdict::ChangesRequested),
        "BLOCKED" => Some(LeafVerdict::Blocked),
        _ => None,
    }
}

/// Whether a verdict type belongs to the phase of its outer request: a plan
/// round carries plan verdicts, a code round carries code verdicts, and BLOCKED
/// is valid in either. A code verdict in a plan round, or the reverse, is refused
/// so a leaf or arbiter cannot be read under the wrong phase.
fn verdict_matches_phase(kind: &str, outer_kind: &str) -> bool {
    match outer_kind {
        "PLAN_REVIEW_REQUEST" => {
            matches!(kind, "PLAN_APPROVED" | "PLAN_CHANGES_REQUESTED" | "BLOCKED")
        }
        "CODE_REVIEW_REQUEST" => {
            matches!(kind, "CODE_APPROVED" | "CODE_CHANGES_REQUESTED" | "BLOCKED")
        }
        _ => false,
    }
}

/// Whether two envelopes agree on every authoritative field: identity, peers,
/// correlation, the frozen requirements and plan digests and revision, and the
/// submission's iteration, base and commit. The journal's `summary` and other
/// non-authoritative fields are not compared, matching the documented tolerance
/// for the historical journal. Used to tie a journal-recorded envelope to the
/// exact event logged globally and to the envelope embedded in its report.
/// Whether an envelope carries the same immutable review scope as the external
/// request: the frozen requirements and plan digests and revision, and the
/// submission's iteration, base and commit, under this run and user story. Leaf
/// responses and the arbitral verdict are tied to the external request through
/// this, so a report cannot be read under a scope the request did not set. Peer
/// and correlation fields, which legitimately differ per message, are not here.
fn scope_matches(e: &Envelope, outer: &Envelope) -> bool {
    e.run_id == outer.run_id
        && e.user_story == outer.user_story
        && e.requirements_sha256 == outer.requirements_sha256
        && e.plan_sha256 == outer.plan_sha256
        && e.plan_revision == outer.plan_revision
        && e.iteration == outer.iteration
        && e.base_sha == outer.base_sha
        && e.commit_sha == outer.commit_sha
}

/// The final path component of a report reference, the role report's name as the
/// arbitration body cites it (a reference relative to the round directory).
fn report_file_name(report_ref: &str) -> &str {
    report_ref.rsplit('/').next().unwrap_or(report_ref)
}

fn authoritative_match(a: &Envelope, b: &Envelope) -> bool {
    a.event_id == b.event_id
        && a.kind == b.kind
        && a.from == b.from
        && a.to == b.to
        && a.in_reply_to == b.in_reply_to
        && a.run_id == b.run_id
        && a.user_story == b.user_story
        && a.requirements_sha256 == b.requirements_sha256
        && a.plan_sha256 == b.plan_sha256
        && a.plan_revision == b.plan_revision
        && a.iteration == b.iteration
        && a.base_sha == b.base_sha
        && a.commit_sha == b.commit_sha
        && a.artifact == b.artifact
        && a.parent_request_id == b.parent_request_id
        && a.review_role == b.review_role
}

/// Whether a leaf report reference lives directly in this review's directory and,
/// when the engine is pinned, is named `auditor-<role>-<engine>.md`. Without a
/// pinned engine the name is only required to be a markdown file in the directory.
fn leaf_report_path_ok(report_ref: &str, dir: &str, role: &str, engine: Option<&str>) -> bool {
    match engine {
        Some(engine) => report_ref == format!("{dir}/auditor-{role}-{engine}.md"),
        None => {
            let prefix = format!("{dir}/");
            report_ref.starts_with(&prefix)
                && report_ref.ends_with(".md")
                && !report_ref[prefix.len()..].contains('/')
        }
    }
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

/// Parse a report's embedded response envelope. The harness embeds it as a
/// fenced ```json block, usually pretty-printed across several lines, so that is
/// tried first (the last such block wins). A single-line JSON object on its own
/// line is accepted as a fallback, which keeps older single-line reports valid.
fn report_envelope(text: &str) -> Option<Envelope> {
    if let Some(e) = last_fenced_envelope(text) {
        return Some(e);
    }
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

/// The last fenced ```json block that parses as an envelope. Fences are matched
/// on their own line (```json to open, ``` to close), and the block's content
/// may span multiple lines.
fn last_fenced_envelope(text: &str) -> Option<Envelope> {
    let mut found = None;
    let mut buffer: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        match buffer.as_mut() {
            None => {
                if trimmed.starts_with("```json") {
                    buffer = Some(String::new());
                }
            }
            Some(acc) => {
                if trimmed == "```" {
                    if let Ok(e) = serde_json::from_str::<Envelope>(acc) {
                        found = Some(e);
                    }
                    buffer = None;
                } else {
                    acc.push_str(line);
                    acc.push('\n');
                }
            }
        }
    }
    found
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
/// The outcome of reading a leaf or arbitral report: present with its text,
/// absent, or identified on disk but beyond the read bound. The oversize case is
/// kept distinct so the reader can surface the canonical reference with an
/// explicit unavailable state instead of dropping an identified report.
enum ReportRead {
    Present(String),
    Missing,
    Oversize,
}

/// Resolve a confined artifact path to its canonical location, performing the
/// path-escape, required-prefix and containment checks. `Ok(None)` means the
/// artifact does not exist.
fn resolve_confined(
    root: &Path,
    rel: &Path,
    require_prefix: Option<&str>,
) -> Result<Option<PathBuf>, CanonicalError> {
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
    Ok(Some(resolved))
}

fn read_confined(
    root: &Path,
    rel: &Path,
    require_prefix: Option<&str>,
) -> Result<Option<String>, CanonicalError> {
    let Some(resolved) = resolve_confined(root, rel, require_prefix)? else {
        return Ok(None);
    };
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

/// Read a report, classifying an identified-but-oversize file distinctly from a
/// missing one. A file that exists and is a regular file but exceeds the read
/// bound is `Oversize`; a genuinely absent file is `Missing`. Any other
/// descriptor problem (a FIFO, device or directory) is still an error.
fn read_confined_report(root: &Path, rel: &Path) -> Result<ReportRead, CanonicalError> {
    let Some(resolved) = resolve_confined(root, rel, Some("audits"))? else {
        return Ok(ReportRead::Missing);
    };
    match a2a_core::bounded_read::read_file_bounded(&resolved, MAX_ARTIFACT_BYTES) {
        Ok(Some(bytes)) => {
            let text = String::from_utf8(bytes).map_err(|e| {
                CanonicalError::Malformed(format!(
                    "artifact is not valid UTF-8: {}: {e}",
                    rel.display()
                ))
            })?;
            Ok(ReportRead::Present(text))
        }
        Ok(None) => Ok(ReportRead::Missing),
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
            // An oversize regular file is identified but out of bound. A
            // non-regular descriptor stays an error.
            let oversize = std::fs::metadata(&resolved)
                .map(|m| m.is_file() && m.len() > MAX_ARTIFACT_BYTES)
                .unwrap_or(false);
            if oversize {
                Ok(ReportRead::Oversize)
            } else {
                Err(CanonicalError::Malformed(format!(
                    "artifact is not a bounded regular file: {}: {e}",
                    rel.display()
                )))
            }
        }
        Err(e) => Err(CanonicalError::Io(e)),
    }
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
        events.push(envelope_from_journal_line(line)?);
    }
    Ok(events)
}

/// Read one journal line as an envelope, accepting both forms the harness
/// produces: an envelope wrapped as `{"event": {...}, "direction": ...,
/// "logged_at": ...}` (the real runtime form), and a bare envelope object (the
/// form existing fixtures use). Only the envelope itself is read; the surrounding
/// bookkeeping fields are ignored.
fn envelope_from_journal_line(line: &str) -> Result<Envelope, CanonicalError> {
    let mut value: serde_json::Value = serde_json::from_str(line)
        .map_err(|e| CanonicalError::Malformed(format!("event journal: {e}")))?;
    let inner = match value.get_mut("event") {
        Some(event) if event.is_object() => event.take(),
        _ => value,
    };
    serde_json::from_value(inner)
        .map_err(|e| CanonicalError::Malformed(format!("event journal: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use uuid::Uuid;

    const RUN: &str = "qsc-us-900-abcd";
    const US: &str = "QSC-US-900";
    const IMPL: &str = "impl-agent";
    const ARB: &str = "arb-agent";
    const A1: &str = "leaf-one";
    const A2: &str = "leaf-two";
    const DOC: &str = "doc-900";

    /// Knobs for building a synthetic multi/us plan round on disk, in the exact
    /// section 10 shapes (child envelopes in review.json, fenced report
    /// envelopes), so the reader is exercised against real forms without a harness.
    struct MultiFixture {
        decomposition: Option<&'static str>,
        wrapped_journal: bool,
        a1_kind: &'static str,
        a2_kind: &'static str,
        arb_kind: &'static str,
        processed: bool,
        corrupt_a1_digest: bool,
        a1_bad_version: bool,
        a1_divergent_scope: bool,
        omit_final_event: bool,
        arb_skip_a2_citation: bool,
        arb_cross_citations: bool,
    }

    impl MultiFixture {
        fn plan_changes() -> Self {
            Self {
                decomposition: Some("us"),
                wrapped_journal: true,
                a1_kind: "PLAN_APPROVED",
                a2_kind: "PLAN_CHANGES_REQUESTED",
                arb_kind: "PLAN_CHANGES_REQUESTED",
                processed: true,
                corrupt_a1_digest: false,
                a1_bad_version: false,
                a1_divergent_scope: false,
                omit_final_event: false,
                arb_skip_a2_citation: false,
                arb_cross_citations: false,
            }
        }

        fn write(&self, dir: &Path) {
            let req_body = "# Requirements\n\nFrozen.\n";
            let plan_body = "# Plan\n\nRevision one.\n";
            let req_sha = content_hash(req_body);
            let plan_sha = content_hash(plan_body);
            let outer_id = "evt-outer";
            let final_id = "evt-final";
            let round_dir = "audits/plan/revision-01/evt-outer";
            std::fs::create_dir_all(dir.join(round_dir)).unwrap();
            std::fs::write(dir.join("requirements.md"), req_body).unwrap();
            std::fs::write(dir.join("plan.md"), plan_body).unwrap();

            let mut agents = json!({
                "implementer": IMPL,
                "auditor": ARB,
                "arbitrator": ARB,
                "auditors": { "a1": A1, "a2": A2 },
            });
            let mut launcher = json!({
                "run_id": RUN,
                "user_story": US,
                "project": "Demo",
                "repository": dir.to_string_lossy(),
                "base_branch": "main",
                "outline": { "document_id": DOC },
                "agents": agents.take(),
                "review_mode": "multi",
                "agent_roles": {
                    "a1": { "engine": "claude", "focus": "functional_correctness" },
                    "a2": { "engine": "codex", "focus": "architecture_robustness" },
                },
                "outline_auto_writeback": false,
            });
            if let Some(d) = self.decomposition {
                launcher["decomposition"] = json!(d);
            }
            std::fs::write(
                dir.join("launcher.json"),
                serde_json::to_vec_pretty(&launcher).unwrap(),
            )
            .unwrap();

            let processed: Vec<&str> = if self.processed {
                vec![final_id]
            } else {
                vec![]
            };
            let state = json!({
                "status": "REVIEWING",
                "requirements": { "sha256": req_sha, "snapshot": "requirements.md", "document_id": DOC },
                "git": { "base_sha": "base" },
                "plan": { "revision": 1, "sha256": plan_sha },
                "code": { "iteration": 0 },
                "processed_event_ids": processed,
            });
            std::fs::write(
                dir.join("state.json"),
                serde_json::to_vec_pretty(&state).unwrap(),
            )
            .unwrap();

            let outer = json!({
                "event_id": outer_id, "type": "PLAN_REVIEW_REQUEST",
                "run_id": RUN, "from": IMPL, "to": ARB, "user_story": US,
                "requirements_sha256": req_sha, "plan_revision": 1, "plan_sha256": plan_sha,
            });
            // The outer verdict the arbiter decides and logs globally. It is the
            // same envelope the review journal records as its final response, so
            // the reader can tie the two together on every authoritative field.
            let final_env = json!({
                "event_id": final_id, "type": self.arb_kind,
                "run_id": RUN, "from": ARB, "to": IMPL, "in_reply_to": outer_id,
                "user_story": US, "requirements_sha256": req_sha,
                "plan_revision": 1, "plan_sha256": plan_sha,
                "artifact": format!("{round_dir}/arbitration.md"),
            });
            // The outer request is logged in the enveloped form (per the knob) and
            // the outer verdict in the flat form, so the integration reader is
            // exercised against both journal shapes at once.
            let outer_line = if self.wrapped_journal {
                json!({ "logged_at": "2026-12-28T00:00:00Z", "direction": "outbound", "event": outer.clone() })
            } else {
                outer.clone()
            };
            let journal_lines = if self.omit_final_event {
                format!("{}\n", serde_json::to_string(&outer_line).unwrap())
            } else {
                format!(
                    "{}\n{}\n",
                    serde_json::to_string(&outer_line).unwrap(),
                    serde_json::to_string(&final_env).unwrap(),
                )
            };
            std::fs::write(dir.join("events.jsonl"), journal_lines).unwrap();

            // Leaf a1. Its response may carry a mismatched plan digest or a
            // user story that diverges from the external request, to prove the
            // reader refuses a leaf whose scope does not match the external one.
            let a1_plan_sha = if self.a1_bad_version {
                "wrong-plan-sha".to_string()
            } else {
                plan_sha.clone()
            };
            let a1_user_story = if self.a1_divergent_scope {
                "QSC-US-OTHER"
            } else {
                US
            };
            let (a1_resp, a1_sha) = self.write_leaf(
                dir,
                round_dir,
                "a1",
                A1,
                "auditor-a1-claude.md",
                outer_id,
                self.a1_kind,
                &req_sha,
                &a1_plan_sha,
                a1_user_story,
            );
            let a1_stored = if self.corrupt_a1_digest {
                "deadbeef".to_string()
            } else {
                a1_sha
            };
            // Leaf a2.
            let (a2_resp, a2_sha) = self.write_leaf(
                dir,
                round_dir,
                "a2",
                A2,
                "auditor-a2-codex.md",
                outer_id,
                self.a2_kind,
                &req_sha,
                &plan_sha,
                US,
            );

            // Arbitration. Each citation entry (one line) pairs a leaf's report
            // file with its recorded digest. A knob omits the a2 citation to
            // prove an uncited leaf is uncovered. Another knob crosses the
            // digests between the two files: both file and both digest strings
            // are present in the body, but no entry pairs a file with its own
            // digest, which must not cover either role.
            let (a1_digest, a2_digest) = if self.arb_cross_citations {
                (a2_sha.clone(), a1_stored.clone())
            } else {
                (a1_stored.clone(), a2_sha.clone())
            };
            let a2_citation = if self.arb_skip_a2_citation {
                String::new()
            } else {
                format!("Leaf a2 report auditor-a2-codex.md sha256 {a2_digest}\n")
            };
            let arb_body = format!(
                "# Arbitration\n\nLeaf a1 report auditor-a1-claude.md sha256 {a1_digest}\n{a2_citation}\n```json\n{}\n```\n",
                serde_json::to_string_pretty(&final_env).unwrap()
            );
            std::fs::write(dir.join(round_dir).join("arbitration.md"), &arb_body).unwrap();

            let a1_req = child_request("a1", A1, outer_id, &req_sha, &plan_sha, self.a1_kind);
            let a2_req = child_request("a2", A2, outer_id, &req_sha, &plan_sha, self.a2_kind);
            let review = json!({
                "run_id": RUN,
                "status": "DECIDED",
                "parent_request": outer,
                "final_response": final_env,
                "children": {
                    "a1": { "request": a1_req, "delivery": "SENT", "response": a1_resp, "report_sha256": a1_stored },
                    "a2": { "request": a2_req, "delivery": "SENT", "response": a2_resp, "report_sha256": a2_sha },
                },
            });
            std::fs::write(
                dir.join(round_dir).join("review.json"),
                serde_json::to_vec_pretty(&review).unwrap(),
            )
            .unwrap();
        }

        #[allow(clippy::too_many_arguments)]
        fn write_leaf(
            &self,
            dir: &Path,
            round_dir: &str,
            role: &str,
            name: &str,
            file: &str,
            outer_id: &str,
            kind: &str,
            req_sha: &str,
            plan_sha: &str,
            user_story: &str,
        ) -> (Value, String) {
            let resp = json!({
                "event_id": format!("evt-{role}-resp"), "type": kind,
                "run_id": RUN, "from": name, "to": ARB,
                "in_reply_to": format!("evt-{role}-req"),
                "parent_request_id": outer_id, "review_role": role,
                "user_story": user_story, "requirements_sha256": req_sha,
                "plan_revision": 1, "plan_sha256": plan_sha,
                "artifact": format!("{round_dir}/{file}"),
            });
            let body = fenced_report(&format!("Leaf {role}"), &resp);
            std::fs::write(dir.join(round_dir).join(file), &body).unwrap();
            let sha = content_hash(&body);
            (resp, sha)
        }
    }

    fn child_request(
        role: &str,
        name: &str,
        outer_id: &str,
        req_sha: &str,
        plan_sha: &str,
        _kind: &str,
    ) -> Value {
        json!({
            "event_id": format!("evt-{role}-req"), "type": "PLAN_REVIEW_REQUEST",
            "run_id": RUN, "from": ARB, "to": name,
            "parent_request_id": outer_id, "review_role": role,
            "user_story": US, "requirements_sha256": req_sha,
            "plan_revision": 1, "plan_sha256": plan_sha,
        })
    }

    /// A report whose embedded response envelope is a pretty-printed fenced
    /// ```json block, the real harness form.
    fn fenced_report(title: &str, envelope: &Value) -> String {
        format!(
            "# {title}\n\nFindings and rationale.\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(envelope).unwrap()
        )
    }

    fn temp_run() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-multi-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_multi_plan_round_projects_two_independent_leaves_and_arbitration() {
        let dir = temp_run();
        MultiFixture::plan_changes().write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        assert!(run.is_multi_us());
        let multi = run.multi_audit(&dir).unwrap();
        assert_eq!(multi.rounds().len(), 1, "one plan round");
        let round = &multi.rounds()[0];
        assert_eq!(round.leaves.len(), 2, "two independent leaf reports");
        // Identity and scope come from the pinned roles, not report prose.
        let a1 = round.leaves.iter().find(|l| l.role == "a1").unwrap();
        assert_eq!(a1.auditor, A1);
        assert_eq!(a1.engine.as_deref(), Some("claude"));
        assert_eq!(a1.focus.as_deref(), Some("functional_correctness"));
        assert!(a1.body.as_ref().unwrap().contains("Leaf a1"));
        // Divergent leaf verdicts are reported as diverged; arbitration present.
        assert_eq!(round.comparison().code(), "diverged");
        assert!(round.arbitration.is_some());
        assert_eq!(round.status().code(), "processed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn same_verdict_type_with_different_findings_keeps_both_reports() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        // Both leaves request changes (on different findings, carried in their
        // bodies); the arbiter resolves with justification.
        fx.a1_kind = "PLAN_CHANGES_REQUESTED";
        fx.a2_kind = "PLAN_CHANGES_REQUESTED";
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        assert_eq!(round.leaves.len(), 2);
        assert_eq!(round.comparison().code(), "converged");
        // Both report bodies are available so the reader surfaces the differing
        // findings and the arbiter's resolution (the full trace, not a summary).
        assert!(round.leaves.iter().all(|l| l.body.is_some()));
        assert!(round.arbitration.as_ref().unwrap().body.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_leaf_whose_report_digest_mismatches_is_dropped() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        fx.corrupt_a1_digest = true;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        // Only the leaf whose bytes match its recorded digest survives.
        assert_eq!(round.leaves.len(), 1);
        assert_eq!(round.leaves[0].role, "a2");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_unprocessed_outer_verdict_is_decided_local_not_confirmed() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        fx.processed = false;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        assert_eq!(round.status().code(), "decided_local");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_leaf_whose_response_version_mismatches_is_dropped() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        fx.a1_bad_version = true;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        // The leaf whose response carries the wrong plan digest is refused, even
        // though its report re-hashes, so a mismatched version cannot slip in.
        assert_eq!(round.leaves.len(), 1);
        assert_eq!(round.leaves[0].role, "a2");
        assert_eq!(round.status().code(), "collecting");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_leaf_whose_scope_diverges_from_the_external_request_is_dropped() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        // The a1 response carries a user story the external request did not set:
        // its scope diverges from the external request, so it is refused.
        fx.a1_divergent_scope = true;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        assert_eq!(round.leaves.len(), 1);
        assert_eq!(round.leaves[0].role, "a2");
        assert_eq!(round.status().code(), "collecting");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_outer_verdict_absent_from_the_global_journal_is_not_confirmed() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        // The id is in processed_event_ids, but the verdict is not logged
        // globally: a local decision, never a received and confirmed one.
        fx.omit_final_event = true;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        assert!(!round.arbitration.as_ref().unwrap().processed);
        assert_eq!(round.status().code(), "decided_local");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_arbitration_not_citing_a_leaf_does_not_cover_it() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        fx.arb_skip_a2_citation = true;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        let arb = round.arbitration.as_ref().unwrap();
        // Coverage comes from the body citing each leaf's digest, not the journal
        // keys, so the uncited leaf is not covered and the round is not confirmed.
        assert!(arb.covered_roles.contains(&"a1".to_string()));
        assert!(!arb.covered_roles.contains(&"a2".to_string()));
        assert_ne!(round.status().code(), "processed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn crossed_citations_pairing_a_file_with_the_wrong_digest_cover_no_role() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        // Both file names and both digests appear in the body, but each entry
        // pairs a file with the other leaf's digest. No entry binds a report to
        // its own digest, so neither role is covered and the round is unconfirmed.
        fx.arb_cross_citations = true;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        let arb = round.arbitration.as_ref().unwrap();
        assert!(arb.covered_roles.is_empty());
        assert_ne!(round.status().code(), "processed");
        assert!(round
            .consolidation()
            .unwrap_err()
            .contains(&a2a_core::multi_audit::MultiAuditBlock::ArbitrationNotCoveringAllLeaves));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_manifest_without_decomposition_defaults_to_us() {
        let dir = temp_run();
        let mut fx = MultiFixture::plan_changes();
        fx.decomposition = None;
        fx.write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        assert_eq!(run.decomposition(), "us");
        assert!(run.is_multi_us());
        // The round still reads intact from the historical manifest.
        assert_eq!(run.multi_audit(&dir).unwrap().rounds().len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn both_enveloped_and_flat_journal_lines_are_parsed() {
        let outer = json!({
            "event_id": "evt-x", "type": "PLAN_REVIEW_REQUEST", "from": IMPL, "to": ARB,
        });
        let wrapped = json!({ "logged_at": "t", "direction": "outbound", "event": outer.clone() });
        let from_wrapped =
            envelope_from_journal_line(&serde_json::to_string(&wrapped).unwrap()).unwrap();
        let from_flat =
            envelope_from_journal_line(&serde_json::to_string(&outer).unwrap()).unwrap();
        assert_eq!(from_wrapped.event_id.as_deref(), Some("evt-x"));
        assert_eq!(from_wrapped.kind, "PLAN_REVIEW_REQUEST");
        assert_eq!(from_flat.event_id.as_deref(), Some("evt-x"));
        assert_eq!(from_flat.kind, "PLAN_REVIEW_REQUEST");
    }

    #[test]
    fn report_envelope_reads_fenced_and_single_line_forms() {
        let env = json!({ "event_id": "evt-y", "type": "PLAN_APPROVED", "from": ARB });
        let fenced = fenced_report("Leaf", &env);
        assert_eq!(
            report_envelope(&fenced).unwrap().event_id.as_deref(),
            Some("evt-y")
        );
        let single = format!("# R\n\n{}\n", serde_json::to_string(&env).unwrap());
        assert_eq!(
            report_envelope(&single).unwrap().event_id.as_deref(),
            Some("evt-y")
        );
    }

    // Compatibility against a run the harness actually produced, read in place.
    // Ignored in CI (the autonomous suite above stands alone on synthetic
    // fixtures); the bounded compatibility recette runs it with `--ignored` in
    // an environment that has such a run, pointing A2A_REAL_MULTI_SAMPLE at it.
    #[test]
    #[ignore = "requires a real harness multi run; run in the compatibility recette"]
    fn a_real_harness_multi_run_reads_in_place() {
        let sample = std::env::var("A2A_REAL_MULTI_SAMPLE")
            .unwrap_or_else(|_| "/home/dimtech/Desktop/Geoffrey/.a2a/qsc/QSC-US-130".to_string());
        let dir = PathBuf::from(&sample);
        let run = CanonicalRun::load(&dir).expect("load real sample");
        assert!(
            run.is_multi_us(),
            "sample is multi/us (decomposition defaulted)"
        );
        // The reader binds to the run's real repository, exactly as the daemon
        // does, so the code round's submitted commit resolves. Read it from the
        // sample's own manifest.
        let launcher: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("launcher.json")).unwrap())
                .unwrap();
        let repo = PathBuf::from(launcher["repository"].as_str().expect("repository"));
        let multi = run.multi_audit(&repo).expect("project the real run");
        // The reader projects the current chain's rounds. Both the plan and the
        // code round of this run decided; each carries two independent leaf
        // reports whose bytes match their recorded digests (a mismatch drops the
        // leaf, so two present means two validated) and an arbitral report that
        // covers both roles and is readable in full.
        for kind in ["plan", "code"] {
            let round = multi
                .rounds()
                .iter()
                .find(|r| r.kind.code() == kind)
                .unwrap_or_else(|| panic!("a {kind} round"));
            assert_eq!(round.leaves.len(), 2, "{kind}: two independent leaves");
            assert!(
                matches!(round.comparison().code(), "converged" | "diverged"),
                "{kind}: a recognized verdict comparison"
            );
            assert!(
                round.leaves.iter().all(|l| l.body.is_some()),
                "{kind}: both leaf reports readable"
            );
            let a = round
                .arbitration
                .as_ref()
                .unwrap_or_else(|| panic!("{kind}: arbitration present"));
            assert!(a.body.is_some(), "{kind}: arbitral report readable in full");
            assert!(
                a.covered_roles.contains(&"a1".to_string())
                    && a.covered_roles.contains(&"a2".to_string()),
                "{kind}: the arbiter covers both leaves"
            );
        }
    }

    #[test]
    fn a_wrapped_outer_request_is_located_and_names_the_round_directory() {
        // The enveloped journal form must still let the reader find the outer
        // request and derive the review-local directory from its event id.
        let dir = temp_run();
        MultiFixture::plan_changes().write(&dir);
        let run = CanonicalRun::load(&dir).unwrap();
        let multi = run.multi_audit(&dir).unwrap();
        let round = &multi.rounds()[0];
        assert_eq!(round.outer_request_id, "evt-outer");
        assert_eq!(round.kind.code(), "plan");
        assert_eq!(round.index, 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}
