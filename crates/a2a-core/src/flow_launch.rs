//! Pure validation for launching the managed flow.
//!
//! Launching a flow is an atomic preflight followed by a single durable commit.
//! This module owns the preflight: given a snapshot of the resolved source,
//! the selected workflow template, the role assignments, the target host and
//! the flow's current occupancy, it reports every reason a launch may be
//! refused, with a stable code per reason. It performs no input or output: the
//! service resolves specs, git and stores, then hands the facts here and acts
//! on the verdict. A dry run calls exactly this and nothing else, so it cannot
//! change any state.
//!
//! The decision whether a persisted launch committed is made elsewhere, by
//! matching a launch's `run_id` against the `launch_id` its `Started` event
//! carries. This module only decides whether a launch may proceed.

use crate::agents::{EngineKind, EngineProfile, Role, RoleAssignments};
use crate::hosts::{is_stale, HostHealth};
use crate::skills::Skill;
use crate::templates::WorkflowManifest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// How a flow is reviewed. Chosen in the wizard, validated against the template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    Single,
    Multi,
}

/// How the work is decomposed. Chosen in the wizard, validated against the
/// template.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decomposition {
    Us,
    Tickets,
}

impl ReviewMode {
    /// The wire form the template parameters use.
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewMode::Single => "single",
            ReviewMode::Multi => "multi",
        }
    }
}

impl Decomposition {
    /// The wire form the template parameters use.
    pub fn as_str(self) -> &'static str {
        match self {
            Decomposition::Us => "us",
            Decomposition::Tickets => "tickets",
        }
    }
}

/// The roles a topology actually needs, derived from the review mode rather than
/// from the template's declared role files.
///
/// The template declares auxiliary roles (a ticket worker, an escalator) and a
/// single auditor file shared across review assignments, so its file list is
/// not the set of assignments a launch must have. A single review needs an
/// implementer and one auditor; a multi review needs an implementer, two
/// independent auditors and an arbitrator. The decomposition does not change
/// the review roles: in ticket mode the implementer also drives the tickets
/// with the same engine, which is not a separate assignment.
pub fn effective_roles(mode: ReviewMode) -> Vec<Role> {
    match mode {
        ReviewMode::Single => vec![Role::Implementer, Role::Auditor],
        ReviewMode::Multi => vec![Role::Implementer, Role::A1, Role::A2, Role::Arbitrator],
    }
}

/// The template role-file key a product role maps to. A1 and A2 share the
/// auditor file.
fn role_file_key(role: Role) -> &'static str {
    match role {
        Role::Implementer => "implementer",
        Role::Auditor | Role::A1 | Role::A2 => "auditor",
        Role::Arbitrator => "arbitrator",
    }
}

/// A source resolved to a stable fingerprint, compared at launch against the
/// value captured when the launch was prepared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSource {
    /// The project the source belongs to.
    pub project_id: String,
    /// The project's repository, canonicalized.
    pub repository: String,
    /// The project's specification provider, when one is bound.
    pub provider_id: Option<String>,
    /// The locator the provider resolved, canonicalized within the project.
    pub locator: String,
    /// SHA-256 of the resolved specification body.
    pub spec_sha256: String,
    /// The project's base branch.
    pub base_branch: String,
    /// The commit the base branch resolved to, when the repository is readable.
    pub base_sha: Option<String>,
}

/// The persisted record of a launch. A replay of the same request returns the
/// same run rather than starting a second one; the idempotency key is the
/// digest of the launch identity, not of the whole manifest. The `run_id` is
/// assigned at launch and is not part of the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchManifest {
    pub project_id: String,
    pub source: ResolvedSource,
    pub review_mode: ReviewMode,
    pub decomposition: Decomposition,
    pub host_id: String,
    pub template_id: String,
    pub template_revision: u32,
    pub manifest_sha256: String,
    /// Effective role to profile id, sorted by role key: the request's choices
    /// resolved against the global preferences. Persisted so the record shows
    /// every profile the flow uses, but not part of the idempotency key.
    pub roles: BTreeMap<String, String>,
    /// The role overrides the request stated explicitly, sorted by role key.
    /// Part of the replay identity; the resolved `roles` are not, so the key is
    /// stable when a global role preference changes.
    pub requested_roles: BTreeMap<String, String>,
    pub tracker: Option<String>,
    pub writeback: bool,
}

/// The fields that identify a launch for idempotency. It excludes the resolved
/// `roles` (which depend on mutable global preferences) and includes only the
/// request's explicit `requested_roles`, so replaying the same request yields
/// the same key even after a global preference changes.
#[derive(Serialize)]
struct LaunchIdentity<'a> {
    project_id: &'a str,
    source: &'a ResolvedSource,
    review_mode: ReviewMode,
    decomposition: Decomposition,
    host_id: &'a str,
    template_id: &'a str,
    template_revision: u32,
    manifest_sha256: &'a str,
    requested_roles: &'a BTreeMap<String, String>,
    tracker: Option<&'a str>,
    writeback: bool,
}

impl LaunchManifest {
    /// The idempotency key: SHA-256 of the launch identity's canonical JSON.
    /// Every map is sorted and field order is fixed by declaration, so the
    /// digest is stable for equal requests. Neither the `run_id` nor the
    /// resolved `roles` are part of it.
    pub fn idempotency_key(&self) -> String {
        let identity = LaunchIdentity {
            project_id: &self.project_id,
            source: &self.source,
            review_mode: self.review_mode,
            decomposition: self.decomposition,
            host_id: &self.host_id,
            template_id: &self.template_id,
            template_revision: self.template_revision,
            manifest_sha256: &self.manifest_sha256,
            requested_roles: &self.requested_roles,
            tracker: self.tracker.as_deref(),
            writeback: self.writeback,
        };
        let json = serde_json::to_string(&identity).expect("launch identity serializes");
        crate::skills::content_hash(&json)
    }
}

/// A reason a launch is refused. Serialized snake_case for the API and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    ProjectInvalid,
    SourceMissing,
    SourceChanged,
    BaseChanged,
    WorkflowUnknown,
    WorkflowVersionConflict,
    WorkflowIncompatibleTopology,
    RolesIncomplete,
    EngineUnknown,
    ProfileMissing,
    SkillMissing,
    HostUnreachable,
    HostCapacityUnverified,
    HostAtCapacity,
    FlowAlreadyActive,
}

/// One refusal with a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub code: FailureCode,
    pub message: String,
}

impl Failure {
    /// Build a refusal with a stable code and a human-readable message.
    pub fn new(code: FailureCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// The verdict of a preflight: ready, or the reasons it is not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightReport {
    pub ok: bool,
    pub failures: Vec<Failure>,
}

/// How the template id and revision resolved against the registry.
pub enum WorkflowResolution<'a> {
    /// No template with the requested id is registered.
    Unknown,
    /// The id is registered but not at the requested revision.
    RevisionNotFound,
    /// Resolved; `manifest_sha_matches` is whether the pinned digest still holds.
    Resolved {
        manifest: &'a WorkflowManifest,
        manifest_sha_matches: bool,
    },
}

/// Whether the single managed flow is free to launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occupancy {
    /// Idle, or already holding this exact launch (an idempotent replay).
    Available,
    /// Running another launch or a bare command-driven flow.
    OtherFlowActive,
}

/// The host facts a launch needs, read from the stored record and its sessions.
pub struct HostFacts {
    pub health: HostHealth,
    pub observed_at_ms: Option<u64>,
    pub concurrency_limit: u32,
    pub used_slots: u32,
    pub now_ms: u64,
    pub capacity_ttl_ms: u64,
}

/// Every fact a preflight needs, assembled by the service from its stores.
pub struct Preflight<'a> {
    /// Whether the project exists and still validates (repo, branch, scope).
    pub project_valid: bool,
    /// The source captured when the launch was prepared.
    pub prepared_source: &'a ResolvedSource,
    /// The source re-resolved now. Equal to `prepared_source` on a first
    /// preflight; compared at launch to detect drift.
    pub current_source: &'a ResolvedSource,
    /// Whether the bound specification provider is within the project's scope.
    pub provider_in_scope: bool,
    pub workflow: WorkflowResolution<'a>,
    pub review_mode: ReviewMode,
    pub decomposition: Decomposition,
    pub assignments: &'a RoleAssignments,
    pub profiles: &'a [EngineProfile],
    pub available_engines: &'a BTreeSet<EngineKind>,
    pub skills: &'a [Skill],
    pub host: &'a HostFacts,
    pub occupancy: Occupancy,
}

impl Preflight<'_> {
    /// Run every check and collect the refusals. The order groups failures by
    /// concern; an empty list means the launch may proceed.
    pub fn run(&self) -> PreflightReport {
        let mut failures = Vec::new();
        self.check_project(&mut failures);
        self.check_source(&mut failures);
        let manifest = self.check_workflow(&mut failures);
        self.check_roles(manifest, &mut failures);
        self.check_host(&mut failures);
        self.check_occupancy(&mut failures);
        PreflightReport {
            ok: failures.is_empty(),
            failures,
        }
    }

    fn check_project(&self, out: &mut Vec<Failure>) {
        if !self.project_valid {
            out.push(Failure::new(
                FailureCode::ProjectInvalid,
                "the project is missing or no longer validates",
            ));
        }
    }

    fn check_source(&self, out: &mut Vec<Failure>) {
        let prepared = self.prepared_source;
        let current = self.current_source;
        if current.provider_id.is_none() || current.locator.trim().is_empty() {
            out.push(Failure::new(
                FailureCode::SourceMissing,
                "no specification source is bound to the project",
            ));
            return;
        }
        if !self.provider_in_scope {
            out.push(Failure::new(
                FailureCode::SourceMissing,
                "the specification provider is outside the project scope",
            ));
            return;
        }
        // The canonical identity of the source must match the confirmation: the
        // project, its repository, the bound provider and the resolved locator,
        // as well as the content fingerprint.
        if current.project_id != prepared.project_id
            || current.repository != prepared.repository
            || current.provider_id != prepared.provider_id
            || current.locator != prepared.locator
            || current.spec_sha256 != prepared.spec_sha256
        {
            out.push(Failure::new(
                FailureCode::SourceChanged,
                "the specification changed since the launch was prepared",
            ));
        }
        if current.base_branch != prepared.base_branch || current.base_sha != prepared.base_sha {
            out.push(Failure::new(
                FailureCode::BaseChanged,
                "the base commit changed since the launch was prepared",
            ));
        }
    }

    /// Resolve the workflow, pushing a failure when it cannot be used. Returns
    /// the manifest only when it is usable, so role checks can read it.
    fn check_workflow(&self, out: &mut Vec<Failure>) -> Option<&WorkflowManifest> {
        match &self.workflow {
            WorkflowResolution::Unknown => {
                out.push(Failure::new(
                    FailureCode::WorkflowUnknown,
                    "no workflow template with the requested id is registered",
                ));
                None
            }
            WorkflowResolution::RevisionNotFound => {
                out.push(Failure::new(
                    FailureCode::WorkflowVersionConflict,
                    "the requested workflow revision is not registered",
                ));
                None
            }
            WorkflowResolution::Resolved {
                manifest,
                manifest_sha_matches,
            } => {
                if !manifest_sha_matches {
                    out.push(Failure::new(
                        FailureCode::WorkflowVersionConflict,
                        "the workflow content changed since it was pinned",
                    ));
                    return None;
                }
                if !self.topology_compatible(manifest) {
                    out.push(Failure::new(
                        FailureCode::WorkflowIncompatibleTopology,
                        "the workflow does not allow the chosen review mode or decomposition",
                    ));
                    return None;
                }
                Some(manifest)
            }
        }
    }

    fn topology_compatible(&self, manifest: &WorkflowManifest) -> bool {
        manifest_allows(
            manifest,
            "review_mode",
            self.review_mode.as_str(),
            manifest.review_mode(),
        ) && manifest_allows(
            manifest,
            "decomposition",
            self.decomposition.as_str(),
            manifest.decomposition(),
        )
    }

    fn check_roles(&self, manifest: Option<&WorkflowManifest>, out: &mut Vec<Failure>) {
        let Some(manifest) = manifest else {
            return;
        };
        for role in effective_roles(self.review_mode) {
            let file_key = role_file_key(role);
            if !manifest.role_files.contains_key(file_key) {
                out.push(Failure::new(
                    FailureCode::WorkflowIncompatibleTopology,
                    format!("the workflow declares no file for the {file_key} role"),
                ));
                continue;
            }
            if !self.assignments.by_role.contains_key(&role) {
                out.push(Failure::new(
                    FailureCode::RolesIncomplete,
                    format!(
                        "the {} role is not assigned to an engine",
                        role_file_key(role)
                    ),
                ));
                continue;
            }
            match self.assignments.resolve(role, self.profiles) {
                None => out.push(Failure::new(
                    FailureCode::ProfileMissing,
                    format!(
                        "the {} role points to an unknown profile",
                        role_file_key(role)
                    ),
                )),
                Some(resolved) => {
                    if !self.available_engines.contains(&resolved.engine) {
                        out.push(Failure::new(
                            FailureCode::EngineUnknown,
                            format!(
                                "the {} engine for the {} role is not available",
                                resolved.engine.as_str(),
                                role_file_key(role)
                            ),
                        ));
                    }
                }
            }
            self.check_role_skills(role, out);
        }
    }

    /// A skill bound to a role must be validated for it. An unvalidated binding
    /// is a readiness gap, reported once per skill.
    fn check_role_skills(&self, role: Role, out: &mut Vec<Failure>) {
        for skill in self.skills {
            if skill.roles.contains(&role) && !skill.available_for(role) {
                out.push(Failure::new(
                    FailureCode::SkillMissing,
                    format!(
                        "the skill {} for the {} role is not validated",
                        skill.name,
                        role_file_key(role)
                    ),
                ));
            }
        }
    }

    fn check_host(&self, out: &mut Vec<Failure>) {
        let host = self.host;
        if matches!(host.health, HostHealth::Unreachable | HostHealth::Offline) {
            out.push(Failure::new(
                FailureCode::HostUnreachable,
                "the host is unreachable",
            ));
            return;
        }
        if is_stale(host.observed_at_ms, host.now_ms, host.capacity_ttl_ms) {
            out.push(Failure::new(
                FailureCode::HostCapacityUnverified,
                "the host capacity is unverified; refresh its session inventory",
            ));
            return;
        }
        if host.used_slots >= host.concurrency_limit {
            out.push(Failure::new(
                FailureCode::HostAtCapacity,
                "the host has no free capacity",
            ));
        }
    }

    fn check_occupancy(&self, out: &mut Vec<Failure>) {
        if matches!(self.occupancy, Occupancy::OtherFlowActive) {
            out.push(Failure::new(
                FailureCode::FlowAlreadyActive,
                "another flow is already active on this daemon",
            ));
        }
    }
}

/// Whether a template admits `value` for a parameter: the effective default is
/// always admitted, otherwise the value must appear in the parameter's allowed
/// set. A parameter with no declared allowed set admits only its default.
fn manifest_allows(
    manifest: &WorkflowManifest,
    key: &str,
    value: &str,
    effective_default: &str,
) -> bool {
    if value == effective_default {
        return true;
    }
    match manifest.parameters.get(key) {
        Some(param) => match &param.allowed {
            Some(allowed) => allowed.iter().any(|v| v.as_str() == Some(value)),
            None => false,
        },
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{EngineProfile, ReasoningEffort};
    use crate::templates::{Parameter, WorkflowManifest};
    use serde_json::{json, Value};

    fn profile(id: &str, engine: EngineKind) -> EngineProfile {
        EngineProfile {
            id: id.to_string(),
            name: id.to_string(),
            engine,
            model: "m".to_string(),
            reasoning_effort: Some(ReasoningEffort::Medium),
            secret_env: None,
        }
    }

    fn manifest_with(
        review_allowed: Vec<&str>,
        decomp_allowed: Vec<&str>,
        roles: &[&str],
    ) -> WorkflowManifest {
        let mut parameters = BTreeMap::new();
        parameters.insert(
            "review_mode".to_string(),
            Parameter {
                config_key: None,
                default: json!("single"),
                allowed: Some(review_allowed.into_iter().map(Value::from).collect()),
            },
        );
        parameters.insert(
            "decomposition".to_string(),
            Parameter {
                config_key: None,
                default: json!("us"),
                allowed: Some(decomp_allowed.into_iter().map(Value::from).collect()),
            },
        );
        let mut role_files = BTreeMap::new();
        for r in roles {
            role_files.insert(r.to_string(), format!("{r}.md"));
        }
        WorkflowManifest {
            name: "implementation-review".to_string(),
            version: 1,
            description: None,
            initial_state: "planning".to_string(),
            terminal_states: vec!["completed".to_string()],
            paused_states: vec![],
            state_owner: None,
            role_files,
            protocol_file: "protocol.md".to_string(),
            parameters,
            states: BTreeMap::new(),
            extra: BTreeMap::new(),
        }
    }

    fn source() -> ResolvedSource {
        ResolvedSource {
            project_id: "proj".to_string(),
            repository: "/repos/demo".to_string(),
            provider_id: Some("specs".to_string()),
            locator: "US.md".to_string(),
            spec_sha256: "abc".to_string(),
            base_branch: "main".to_string(),
            base_sha: Some("deadbeef".to_string()),
        }
    }

    fn host_ok(now: u64) -> HostFacts {
        HostFacts {
            health: HostHealth::Connected,
            observed_at_ms: Some(now),
            concurrency_limit: 4,
            used_slots: 1,
            now_ms: now,
            capacity_ttl_ms: 60_000,
        }
    }

    struct Fixture {
        src_prepared: ResolvedSource,
        src_current: ResolvedSource,
        manifest: WorkflowManifest,
        assignments: RoleAssignments,
        profiles: Vec<EngineProfile>,
        available: BTreeSet<EngineKind>,
        skills: Vec<Skill>,
        host: HostFacts,
        review: ReviewMode,
        decomposition: Decomposition,
        occupancy: Occupancy,
        sha_matches: bool,
    }

    impl Fixture {
        fn single() -> Self {
            let mut by_role = BTreeMap::new();
            by_role.insert(Role::Implementer, "p1".to_string());
            by_role.insert(Role::Auditor, "p2".to_string());
            let available: BTreeSet<EngineKind> = [EngineKind::Claude, EngineKind::Codex]
                .into_iter()
                .collect();
            Self {
                src_prepared: source(),
                src_current: source(),
                manifest: manifest_with(
                    vec!["single", "multi"],
                    vec!["us", "tickets"],
                    &[
                        "implementer",
                        "auditor",
                        "arbitrator",
                        "ticket_implementer",
                        "escalator",
                    ],
                ),
                assignments: RoleAssignments { by_role },
                profiles: vec![
                    profile("p1", EngineKind::Claude),
                    profile("p2", EngineKind::Codex),
                ],
                available,
                skills: vec![],
                host: host_ok(1_000),
                review: ReviewMode::Single,
                decomposition: Decomposition::Us,
                occupancy: Occupancy::Available,
                sha_matches: true,
            }
        }

        fn report(&self) -> PreflightReport {
            Preflight {
                project_valid: true,
                prepared_source: &self.src_prepared,
                current_source: &self.src_current,
                provider_in_scope: true,
                workflow: WorkflowResolution::Resolved {
                    manifest: &self.manifest,
                    manifest_sha_matches: self.sha_matches,
                },
                review_mode: self.review,
                decomposition: self.decomposition,
                assignments: &self.assignments,
                profiles: &self.profiles,
                available_engines: &self.available,
                skills: &self.skills,
                host: &self.host,
                occupancy: self.occupancy,
            }
            .run()
        }

        fn codes(&self) -> Vec<FailureCode> {
            self.report().failures.into_iter().map(|f| f.code).collect()
        }
    }

    #[test]
    fn single_topology_accepts_implementer_and_auditor() {
        let f = Fixture::single();
        assert!(f.report().ok, "{:?}", f.report().failures);
    }

    #[test]
    fn multi_topology_refuses_a_missing_second_auditor() {
        let mut f = Fixture::single();
        f.review = ReviewMode::Multi;
        // Assign implementer, a1, arbitrator but not a2.
        let mut by_role = BTreeMap::new();
        by_role.insert(Role::Implementer, "p1".to_string());
        by_role.insert(Role::A1, "p2".to_string());
        by_role.insert(Role::Arbitrator, "p1".to_string());
        f.assignments = RoleAssignments { by_role };
        assert!(f.codes().contains(&FailureCode::RolesIncomplete));
    }

    #[test]
    fn multi_topology_accepts_two_auditors_and_an_arbitrator() {
        let mut f = Fixture::single();
        f.review = ReviewMode::Multi;
        let mut by_role = BTreeMap::new();
        by_role.insert(Role::Implementer, "p1".to_string());
        by_role.insert(Role::A1, "p2".to_string());
        by_role.insert(Role::A2, "p1".to_string());
        by_role.insert(Role::Arbitrator, "p2".to_string());
        f.assignments = RoleAssignments { by_role };
        assert!(f.report().ok, "{:?}", f.report().failures);
    }

    #[test]
    fn source_change_is_refused() {
        let mut f = Fixture::single();
        f.src_current.spec_sha256 = "zzz".to_string();
        assert!(f.codes().contains(&FailureCode::SourceChanged));
    }

    #[test]
    fn base_change_is_refused() {
        let mut f = Fixture::single();
        f.src_current.base_sha = Some("other".to_string());
        assert!(f.codes().contains(&FailureCode::BaseChanged));
    }

    #[test]
    fn missing_source_is_refused() {
        let mut f = Fixture::single();
        f.src_current.provider_id = None;
        f.src_prepared.provider_id = None;
        assert!(f.codes().contains(&FailureCode::SourceMissing));
    }

    #[test]
    fn unknown_profile_is_refused() {
        let mut f = Fixture::single();
        // Auditor points to a profile id that does not exist.
        f.assignments
            .by_role
            .insert(Role::Auditor, "ghost".to_string());
        assert!(f.codes().contains(&FailureCode::ProfileMissing));
    }

    #[test]
    fn unavailable_engine_is_refused() {
        let mut f = Fixture::single();
        f.available = [EngineKind::Claude].into_iter().collect();
        // Auditor uses Codex, now unavailable.
        assert!(f.codes().contains(&FailureCode::EngineUnknown));
    }

    #[test]
    fn incompatible_topology_is_refused() {
        let mut f = Fixture::single();
        f.manifest = manifest_with(vec!["single"], vec!["us"], &["implementer", "auditor"]);
        f.review = ReviewMode::Multi;
        assert!(f
            .codes()
            .contains(&FailureCode::WorkflowIncompatibleTopology));
    }

    #[test]
    fn every_review_mode_and_decomposition_combination_is_accepted() {
        // A workflow that allows both review modes and both decompositions must
        // pass preflight for each of the four configurations the plan requires,
        // with the roles its topology needs assigned.
        let single_roles = {
            let mut by_role = BTreeMap::new();
            by_role.insert(Role::Implementer, "p1".to_string());
            by_role.insert(Role::Auditor, "p2".to_string());
            RoleAssignments { by_role }
        };
        let multi_roles = {
            let mut by_role = BTreeMap::new();
            by_role.insert(Role::Implementer, "p1".to_string());
            by_role.insert(Role::A1, "p2".to_string());
            by_role.insert(Role::A2, "p1".to_string());
            by_role.insert(Role::Arbitrator, "p2".to_string());
            RoleAssignments { by_role }
        };
        for review in [ReviewMode::Single, ReviewMode::Multi] {
            for decomposition in [Decomposition::Us, Decomposition::Tickets] {
                let mut f = Fixture::single();
                f.review = review;
                f.decomposition = decomposition;
                f.assignments = if review == ReviewMode::Multi {
                    multi_roles.clone()
                } else {
                    single_roles.clone()
                };
                assert!(
                    f.report().ok,
                    "config {review:?}/{decomposition:?} refused: {:?}",
                    f.report().failures
                );
            }
        }
    }

    #[test]
    fn pinned_content_mismatch_is_a_version_conflict() {
        let mut f = Fixture::single();
        f.sha_matches = false;
        assert!(f.codes().contains(&FailureCode::WorkflowVersionConflict));
    }

    #[test]
    fn unverified_capacity_is_refused() {
        let mut f = Fixture::single();
        f.host.observed_at_ms = None;
        assert!(f.codes().contains(&FailureCode::HostCapacityUnverified));
    }

    #[test]
    fn stale_capacity_is_refused() {
        let mut f = Fixture::single();
        f.host.observed_at_ms = Some(1);
        f.host.now_ms = 1_000_000;
        assert!(f.codes().contains(&FailureCode::HostCapacityUnverified));
    }

    #[test]
    fn full_host_is_refused() {
        let mut f = Fixture::single();
        f.host.used_slots = f.host.concurrency_limit;
        assert!(f.codes().contains(&FailureCode::HostAtCapacity));
    }

    #[test]
    fn unreachable_host_is_refused() {
        let mut f = Fixture::single();
        f.host.health = HostHealth::Unreachable;
        assert!(f.codes().contains(&FailureCode::HostUnreachable));
    }

    #[test]
    fn an_active_flow_refuses_a_new_launch() {
        let mut f = Fixture::single();
        f.occupancy = Occupancy::OtherFlowActive;
        assert!(f.codes().contains(&FailureCode::FlowAlreadyActive));
    }

    fn manifest_for_key(
        roles: BTreeMap<String, String>,
        requested_roles: BTreeMap<String, String>,
    ) -> LaunchManifest {
        LaunchManifest {
            project_id: "p".to_string(),
            source: source(),
            review_mode: ReviewMode::Single,
            decomposition: Decomposition::Us,
            host_id: "h".to_string(),
            template_id: "t".to_string(),
            template_revision: 1,
            manifest_sha256: "sha".to_string(),
            roles,
            requested_roles,
            tracker: None,
            writeback: true,
        }
    }

    #[test]
    fn idempotency_key_ignores_run_id_and_is_stable() {
        let manifest = manifest_for_key(
            BTreeMap::from([("implementer".to_string(), "p1".to_string())]),
            BTreeMap::new(),
        );
        let again = manifest.clone();
        assert_eq!(manifest.idempotency_key(), again.idempotency_key());
    }

    #[test]
    fn idempotency_key_ignores_resolved_roles_but_tracks_requested_roles() {
        // The resolved roles come from mutable global preferences, so two
        // launches of the same request with different resolved profiles share a
        // key: a replay after a preference change returns the same run.
        let a = manifest_for_key(
            BTreeMap::from([("auditor".to_string(), "p2".to_string())]),
            BTreeMap::new(),
        );
        let b = manifest_for_key(
            BTreeMap::from([("auditor".to_string(), "p9".to_string())]),
            BTreeMap::new(),
        );
        assert_eq!(a.idempotency_key(), b.idempotency_key());

        // An explicit role override is part of the request identity, so it does
        // change the key.
        let c = manifest_for_key(
            BTreeMap::from([("auditor".to_string(), "p2".to_string())]),
            BTreeMap::from([("auditor".to_string(), "p2".to_string())]),
        );
        assert_ne!(a.idempotency_key(), c.idempotency_key());
    }
}
