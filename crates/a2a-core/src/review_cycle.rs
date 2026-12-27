//! Pure projection of a single-US review cycle.
//!
//! The cycle is derived from facts already validated against a canonical
//! harness run (the launcher, the journal, the immutable audit report and the
//! Git repository). This module performs no IO: it takes those facts, projects
//! the per-phase status, decides whether a run may be concluded, and classifies
//! the writeback result. Keeping it pure makes the conclusion guard and the
//! staleness rules testable without a daemon, a filesystem or a repository.
//!
//! The central invariant is a single correlated chain: an implementation and an
//! audit only count toward the current conclusion when they bind to the same
//! frozen requirements digest and the same approved plan as the plan under
//! review. An audit of an earlier plan is retained but never concludes, even
//! when its commit happens to match the latest implementation.

use serde::{Deserialize, Serialize};

/// A phase of the single review cycle, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Plan,
    Review,
    Implementation,
    Audit,
    Writeback,
}

impl Phase {
    /// The phases in cycle order.
    pub const ORDER: [Phase; 5] = [
        Phase::Plan,
        Phase::Review,
        Phase::Implementation,
        Phase::Audit,
        Phase::Writeback,
    ];
}

/// The status of a phase relative to the current chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseStatus {
    /// Nothing recorded for this phase yet.
    Pending,
    /// Recorded and in progress, not yet a terminal result for the phase.
    InProgress,
    /// A reviewer asked for changes.
    ChangesRequested,
    /// The phase reached its terminal result for the current chain.
    Done,
    /// Recorded, but bound to a superseded plan or commit, so it is excluded
    /// from the current decision.
    Stale,
}

/// Correlates one link of a run to one plan: the frozen requirements digest and
/// the plan revision and digest the link is bound to. Two links belong to the
/// same chain only when every field is equal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainKey {
    pub requirements_sha256: String,
    pub plan_revision: u32,
    pub plan_sha256: String,
}

/// The plan under review and whether it has an independent approval. The plan
/// submission itself is the Plan phase's evidence; `report_ref`/`report_sha256`
/// are the frozen plan artifact and its digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanFacts {
    pub chain: ChainKey,
    pub approved: bool,
    pub report_ref: String,
    pub report_sha256: String,
}

/// The independent plan-review verdict backing the Review phase: the chain it
/// reviewed, whether it approved, the assigned auditor and the immutable report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFacts {
    pub chain: ChainKey,
    pub approved: bool,
    pub auditor: String,
    pub report_ref: String,
    pub report_sha256: String,
}

/// The current implementation: the chain it binds to, its iteration, the
/// canonical commit it submitted, and the submission proof. `request_event_id`
/// is the implementer's own code-review request for this submission, and
/// `report_ref`/`report_sha256` its frozen implementation report, so the
/// Implementation phase is traceable to a real submission, not to a status.
/// `submission_verified` is true only when that request was found and the
/// report's bytes matched the digest the request committed to: an unverified
/// submission is recorded but never counts as a proven implementation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplFacts {
    pub chain: ChainKey,
    pub iteration: u32,
    pub commit: String,
    pub request_event_id: String,
    pub report_ref: String,
    pub report_sha256: String,
    pub submission_verified: bool,
}

/// An independent code-review verdict: the chain and commit it reviewed, the
/// assigned auditor who emitted it, and the immutable report it is backed by.
/// `request_event_id` is the implementer's code-review request this verdict
/// replied to, so the approval and the shown submission are tied to one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFacts {
    pub chain: ChainKey,
    pub iteration: u32,
    pub commit: String,
    pub approved: bool,
    pub auditor: String,
    pub request_event_id: String,
    pub report_ref: String,
    pub report_sha256: String,
}

/// The validated facts the projection consumes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleInputs {
    pub plan: Option<PlanFacts>,
    pub review: Option<ReviewFacts>,
    pub implementation: Option<ImplFacts>,
    pub audit: Option<AuditFacts>,
}

/// Why a run cannot be concluded. Each block is independent, so a caller can
/// report every missing precondition at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConclusionBlock {
    /// No independent approval of the plan under review.
    NoApprovedPlan,
    /// No implementation bound to the current chain.
    NoCurrentImplementation,
    /// An implementation or audit binds to a superseded plan.
    ChainMismatch,
    /// No independent code approval for the current implementation.
    NoIndependentApproval,
    /// The approved commit is empty.
    NoSourceCommit,
}

impl ConclusionBlock {
    /// A stable snake_case code for transport and tests.
    pub fn code(self) -> &'static str {
        match self {
            ConclusionBlock::NoApprovedPlan => "no_approved_plan",
            ConclusionBlock::NoCurrentImplementation => "no_current_implementation",
            ConclusionBlock::ChainMismatch => "chain_mismatch",
            ConclusionBlock::NoIndependentApproval => "no_independent_approval",
            ConclusionBlock::NoSourceCommit => "no_source_commit",
        }
    }
}

/// The result of a satisfied conclusion guard: the commit the independent audit
/// approved and the report that backs it, with the chain they share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conclusion {
    pub approved_commit: String,
    pub approval_report_ref: String,
    pub approval_report_sha256: String,
    pub chain: ChainKey,
}

/// Whether the run's pinned policy requires an Outline writeback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WritebackPolicy {
    /// Writeback disabled by the pinned read-only policy.
    Disabled,
    /// Writeback required.
    Enabled,
}

/// The canonical writeback result read from the harness run, normalized across
/// its presentations (a structured `OUTLINE_UPDATED` event, or a result
/// described in `completion.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WritebackResult {
    /// No writeback result recorded yet.
    None,
    /// The run reports a publication. `target` is the pinned authorized document;
    /// `published_document` is the document actually written (the pinned source
    /// itself, or a managed child established against the source by its receipt);
    /// `revision` is that published document's own revision, if the receipt
    /// records one. `verified` is false when the proof is incomplete (no
    /// established published document), which must not be treated as confirmed.
    Updated {
        target: String,
        published_document: Option<String>,
        revision: Option<u32>,
        verified: bool,
    },
    /// The pinned policy explicitly disabled writeback.
    Skipped,
    /// The run reports the writeback failed, or the harness blocked on it.
    Failed,
    /// A correlated writeback result names a document other than the authorized
    /// target. This is never a pending writeback: it is a target violation (D2),
    /// which the daemon refuses at conclusion.
    WrongTarget { target: String },
}

/// The writeback outcome the application reports for a conclusion. The daemon
/// still checks the target is the authorized one before trusting `Verified`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WritebackOutcome {
    /// A required writeback has not produced a verified result yet.
    Pending,
    /// The writeback was applied and verified. `document` is the document
    /// actually published (the pinned source or an established managed child);
    /// `revision` is that document's own revision, if recorded.
    Verified {
        revision: Option<u32>,
        document: Option<String>,
    },
    /// The policy disabled writeback and the run recorded the skip.
    Skipped,
    /// The writeback failed, or the harness blocked on it.
    Failed,
    /// A correlated result targeted a document other than the authorized one.
    WrongTarget,
    /// The result is inconsistent with the policy.
    Unknown,
}

impl WritebackOutcome {
    /// A stable snake_case code for transport and tests.
    pub fn code(&self) -> &'static str {
        match self {
            WritebackOutcome::Pending => "pending",
            WritebackOutcome::Verified { .. } => "verified",
            WritebackOutcome::Skipped => "skipped",
            WritebackOutcome::Failed => "failed",
            WritebackOutcome::WrongTarget => "wrong_target",
            WritebackOutcome::Unknown => "unknown",
        }
    }
}

/// Classify the writeback outcome from the pinned policy and the canonical
/// result. An `Updated` result that is not `verified` stays `Pending`, so an
/// incomplete proof is never reported as confirmed.
pub fn classify_writeback(policy: WritebackPolicy, result: &WritebackResult) -> WritebackOutcome {
    match (policy, result) {
        // A target violation outranks everything: D2 is refused, not retried.
        (_, WritebackResult::WrongTarget { .. }) => WritebackOutcome::WrongTarget,
        (_, WritebackResult::Failed) => WritebackOutcome::Failed,
        (WritebackPolicy::Disabled, WritebackResult::Skipped) => WritebackOutcome::Skipped,
        (WritebackPolicy::Disabled, WritebackResult::None) => WritebackOutcome::Pending,
        // The policy disabled writeback but the run reports an update: the two
        // disagree, so the application does not confirm the conclusion.
        (WritebackPolicy::Disabled, WritebackResult::Updated { .. }) => WritebackOutcome::Unknown,
        (
            WritebackPolicy::Enabled,
            WritebackResult::Updated {
                revision,
                published_document,
                verified: true,
                ..
            },
        ) => WritebackOutcome::Verified {
            revision: *revision,
            document: published_document.clone(),
        },
        (
            WritebackPolicy::Enabled,
            WritebackResult::Updated {
                verified: false, ..
            },
        ) => WritebackOutcome::Pending,
        (WritebackPolicy::Enabled, WritebackResult::None) => WritebackOutcome::Pending,
        // The policy requires writeback but the run recorded a skip.
        (WritebackPolicy::Enabled, WritebackResult::Skipped) => WritebackOutcome::Unknown,
    }
}

/// A projected single review cycle.
#[derive(Debug, Clone)]
pub struct ReviewCycle {
    inputs: CycleInputs,
}

impl ReviewCycle {
    /// Build a cycle from validated facts.
    pub fn from_inputs(inputs: CycleInputs) -> Self {
        Self { inputs }
    }

    /// The facts the cycle was built from.
    pub fn inputs(&self) -> &CycleInputs {
        &self.inputs
    }

    /// The current chain: the chain of the plan under review, if any.
    fn current_chain(&self) -> Option<&ChainKey> {
        self.inputs.plan.as_ref().map(|p| &p.chain)
    }

    /// Whether the plan under review has an independent approval.
    fn plan_approved(&self) -> bool {
        self.inputs.plan.as_ref().is_some_and(|p| p.approved)
    }

    /// The implementation when it binds to the current chain and its submission
    /// is verified. An implementation recorded for the current chain but whose
    /// submission proof does not hold is not a current implementation.
    fn current_implementation(&self) -> Option<&ImplFacts> {
        let chain = self.current_chain()?;
        self.inputs
            .implementation
            .as_ref()
            .filter(|i| &i.chain == chain && i.submission_verified)
    }

    /// The audit when it binds to the current implementation on the current
    /// chain: same commit, same iteration, and replying to the exact request
    /// that carries the shown submission proof. This one correlation is shared
    /// by the Audit-phase projection and the conclusion guard, so an audit of a
    /// different request can never show as the current audit in the timeline
    /// while the guard refuses it. Approval is not required: a correlated
    /// changes-request is the current audit too.
    fn current_audit(&self) -> Option<&AuditFacts> {
        let chain = self.current_chain()?;
        let implementation = self.current_implementation()?;
        self.inputs.audit.as_ref().filter(|a| {
            &a.chain == chain
                && a.commit == implementation.commit
                && a.iteration == implementation.iteration
                && !a.request_event_id.trim().is_empty()
                && a.request_event_id == implementation.request_event_id
        })
    }

    /// The current audit when it is an independent approval.
    fn current_approval(&self) -> Option<&AuditFacts> {
        self.current_audit()
            .filter(|a| a.approved && !a.auditor.trim().is_empty())
    }

    /// The request id the current approval replied to, if any. The daemon uses
    /// it to tie the displayed writeback to the same chain decision the guard
    /// applies, so a writeback is never shown verified for another request.
    pub fn current_approval_request(&self) -> Option<&str> {
        self.current_approval().map(|a| a.request_event_id.as_str())
    }

    /// The status of `phase`, excluding the writeback phase, whose outcome the
    /// daemon supplies from the canonical result (see [`classify_writeback`]).
    pub fn phase_status(&self, phase: Phase) -> PhaseStatus {
        let chain = self.current_chain();
        match phase {
            // The plan submission is the Plan phase's terminal result; the
            // independent plan verdict is the Review phase's.
            Phase::Plan => match &self.inputs.plan {
                None => PhaseStatus::Pending,
                Some(_) => PhaseStatus::Done,
            },
            Phase::Review => match (&self.inputs.review, chain) {
                (None, _) => PhaseStatus::Pending,
                (Some(r), Some(c)) if &r.chain == c => {
                    if r.approved {
                        PhaseStatus::Done
                    } else {
                        PhaseStatus::ChangesRequested
                    }
                }
                (Some(_), _) => PhaseStatus::Stale,
            },
            Phase::Implementation => match (&self.inputs.implementation, chain) {
                (None, _) => PhaseStatus::Pending,
                // On the current chain, the phase is proven only when the
                // submission is verified; a recorded-but-unverified submission
                // is in progress, not done.
                (Some(i), Some(c)) if &i.chain == c => {
                    if i.submission_verified {
                        PhaseStatus::Done
                    } else {
                        PhaseStatus::InProgress
                    }
                }
                (Some(_), _) => PhaseStatus::Stale,
            },
            Phase::Audit => match (self.current_audit(), &self.inputs.audit) {
                // The current audit uses the same correlation as the conclusion
                // guard: a verdict on the shown submission's exact request.
                (Some(a), _) if a.approved => PhaseStatus::Done,
                (Some(_), _) => PhaseStatus::ChangesRequested,
                (None, None) => PhaseStatus::Pending,
                // An audit recorded but not for the current submission and
                // request (a superseded plan, a stale commit, or a verdict on a
                // different request) is retained but excluded from the decision.
                (None, Some(_)) => PhaseStatus::Stale,
            },
            Phase::Writeback => PhaseStatus::Pending,
        }
    }

    /// Whether every non-writeback precondition for conclusion is met.
    pub fn conclusion_ready(&self) -> bool {
        self.conclusion().is_ok()
    }

    /// The conclusion guard (CA-02): a run may be concluded only with an
    /// independent approval bound to the current plan and a real source commit.
    /// Returns every unmet precondition when it cannot.
    pub fn conclusion(&self) -> Result<Conclusion, Vec<ConclusionBlock>> {
        let mut blocks = Vec::new();

        if !self.plan_approved() {
            blocks.push(ConclusionBlock::NoApprovedPlan);
        }

        let chain = self.current_chain().cloned();

        // A link bound to a plan other than the current one is a chain mismatch.
        let implementation_off_chain = self
            .inputs
            .implementation
            .as_ref()
            .zip(chain.as_ref())
            .is_some_and(|(i, c)| &i.chain != c);
        let audit_off_chain = self
            .inputs
            .audit
            .as_ref()
            .zip(chain.as_ref())
            .is_some_and(|(a, c)| &a.chain != c);
        if implementation_off_chain || audit_off_chain {
            blocks.push(ConclusionBlock::ChainMismatch);
        }

        let implementation = self.current_implementation();
        if implementation.is_none() {
            blocks.push(ConclusionBlock::NoCurrentImplementation);
        }

        let approval = self.current_approval();
        if approval.is_none() {
            blocks.push(ConclusionBlock::NoIndependentApproval);
        }

        if let Some(a) = approval {
            if a.commit.trim().is_empty() {
                blocks.push(ConclusionBlock::NoSourceCommit);
            }
        }

        if !blocks.is_empty() {
            return Err(blocks);
        }

        let approval = approval.expect("no blocks implies an approval");
        let chain = chain.expect("an approval implies a current chain");
        Ok(Conclusion {
            approved_commit: approval.commit.clone(),
            approval_report_ref: approval.report_ref.clone(),
            approval_report_sha256: approval.report_sha256.clone(),
            chain,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain(rev: u32, plan: &str) -> ChainKey {
        ChainKey {
            requirements_sha256: "req".into(),
            plan_revision: rev,
            plan_sha256: plan.into(),
        }
    }

    fn ready_inputs() -> CycleInputs {
        let c = chain(1, "plan-1");
        CycleInputs {
            plan: Some(PlanFacts {
                chain: c.clone(),
                approved: true,
                report_ref: "plan.md".into(),
                report_sha256: "planhash".into(),
            }),
            review: Some(ReviewFacts {
                chain: c.clone(),
                approved: true,
                auditor: "a2a-us-013-codex".into(),
                report_ref: "audits/plan-r1.md".into(),
                report_sha256: "revhash".into(),
            }),
            implementation: Some(ImplFacts {
                chain: c.clone(),
                iteration: 1,
                commit: "c0ffee".into(),
                request_event_id: "evt-code-req".into(),
                report_ref: "implementation.md".into(),
                report_sha256: "implhash".into(),
                submission_verified: true,
            }),
            audit: Some(AuditFacts {
                chain: c,
                iteration: 1,
                commit: "c0ffee".into(),
                approved: true,
                auditor: "a2a-us-013-codex".into(),
                request_event_id: "evt-code-req".into(),
                report_ref: "audits/code-i1.md".into(),
                report_sha256: "deadbeef".into(),
            }),
        }
    }

    #[test]
    fn complete_chain_concludes_on_the_audited_commit() {
        let cycle = ReviewCycle::from_inputs(ready_inputs());
        let conclusion = cycle.conclusion().expect("ready");
        assert_eq!(conclusion.approved_commit, "c0ffee");
        assert_eq!(conclusion.approval_report_ref, "audits/code-i1.md");
        assert!(cycle.conclusion_ready());
        assert_eq!(cycle.phase_status(Phase::Plan), PhaseStatus::Done);
        assert_eq!(cycle.phase_status(Phase::Implementation), PhaseStatus::Done);
        assert_eq!(cycle.phase_status(Phase::Audit), PhaseStatus::Done);
    }

    #[test]
    fn plan_and_review_phases_carry_distinct_status() {
        let mut inputs = ready_inputs();
        // The plan is submitted, but its review asked for changes.
        inputs.review.as_mut().unwrap().approved = false;
        inputs.plan.as_mut().unwrap().approved = false;
        let cycle = ReviewCycle::from_inputs(inputs);
        assert_eq!(cycle.phase_status(Phase::Plan), PhaseStatus::Done);
        assert_eq!(
            cycle.phase_status(Phase::Review),
            PhaseStatus::ChangesRequested
        );
    }

    #[test]
    fn an_unapproved_plan_blocks_conclusion() {
        let mut inputs = ready_inputs();
        inputs.plan.as_mut().unwrap().approved = false;
        let err = ReviewCycle::from_inputs(inputs).conclusion().unwrap_err();
        assert!(err.contains(&ConclusionBlock::NoApprovedPlan));
    }

    #[test]
    fn a_verdict_from_the_implementer_role_is_not_independent() {
        // The pure module models independence as "approved by a named auditor";
        // provenance of the name is the daemon's job, but an empty auditor (as
        // when no auditor emitted the verdict) is not independent.
        let mut inputs = ready_inputs();
        inputs.audit.as_mut().unwrap().auditor = "  ".into();
        let err = ReviewCycle::from_inputs(inputs).conclusion().unwrap_err();
        assert!(err.contains(&ConclusionBlock::NoIndependentApproval));
    }

    #[test]
    fn an_audit_of_a_superseded_plan_does_not_conclude_even_with_a_matching_commit() {
        // A new plan (revision 2) is approved; the implementation is on the new
        // plan, but the only audit still binds to plan revision 1 while sharing
        // the same commit. It must not satisfy the guard.
        let old = chain(1, "plan-1");
        let new = chain(2, "plan-2");
        let inputs = CycleInputs {
            plan: Some(PlanFacts {
                chain: new.clone(),
                approved: true,
                report_ref: "plan.md".into(),
                report_sha256: "planhash".into(),
            }),
            review: Some(ReviewFacts {
                chain: new.clone(),
                approved: true,
                auditor: "a2a-us-013-codex".into(),
                report_ref: "audits/plan-r2.md".into(),
                report_sha256: "revhash".into(),
            }),
            implementation: Some(ImplFacts {
                chain: new,
                iteration: 2,
                commit: "c0ffee".into(),
                request_event_id: "evt-code-req-2".into(),
                report_ref: "implementation.md".into(),
                report_sha256: "implhash2".into(),
                submission_verified: true,
            }),
            audit: Some(AuditFacts {
                chain: old,
                iteration: 1,
                commit: "c0ffee".into(),
                approved: true,
                auditor: "a2a-us-013-codex".into(),
                request_event_id: "evt-code-req-old".into(),
                report_ref: "audits/code-i1.md".into(),
                report_sha256: "deadbeef".into(),
            }),
        };
        let cycle = ReviewCycle::from_inputs(inputs);
        let err = cycle.conclusion().unwrap_err();
        assert!(err.contains(&ConclusionBlock::ChainMismatch));
        assert!(err.contains(&ConclusionBlock::NoIndependentApproval));
        assert_eq!(cycle.phase_status(Phase::Audit), PhaseStatus::Stale);
        assert!(!cycle.conclusion_ready());
    }

    #[test]
    fn an_audit_of_a_stale_commit_does_not_conclude() {
        let mut inputs = ready_inputs();
        inputs.implementation.as_mut().unwrap().commit = "newer".into();
        inputs.implementation.as_mut().unwrap().iteration = 2;
        // audit still points at the previous commit c0ffee / iteration 1
        let cycle = ReviewCycle::from_inputs(inputs);
        let err = cycle.conclusion().unwrap_err();
        assert!(err.contains(&ConclusionBlock::NoIndependentApproval));
    }

    #[test]
    fn an_unverified_submission_is_not_a_current_implementation() {
        // The implementation binds to the current chain, but its submission proof
        // did not hold (the request was absent or its report bytes did not match).
        // It cannot conclude, and the phase shows in progress rather than done.
        let mut inputs = ready_inputs();
        inputs.implementation.as_mut().unwrap().submission_verified = false;
        let cycle = ReviewCycle::from_inputs(inputs);
        assert_eq!(
            cycle.phase_status(Phase::Implementation),
            PhaseStatus::InProgress
        );
        let err = cycle.conclusion().unwrap_err();
        assert!(err.contains(&ConclusionBlock::NoCurrentImplementation));
        assert!(err.contains(&ConclusionBlock::NoIndependentApproval));
    }

    #[test]
    fn an_approval_of_a_different_request_does_not_conclude() {
        // The approval replies to a request other than the one carrying the shown
        // submission proof. Even on the same chain, commit and iteration, it does
        // not approve this submission, and the timeline must not show it as the
        // current audit: the projection and the guard apply the same correlation.
        let mut inputs = ready_inputs();
        inputs.audit.as_mut().unwrap().request_event_id = "evt-other-request".into();
        let cycle = ReviewCycle::from_inputs(inputs);
        assert_eq!(cycle.phase_status(Phase::Audit), PhaseStatus::Stale);
        let err = cycle.conclusion().unwrap_err();
        assert!(err.contains(&ConclusionBlock::NoIndependentApproval));
    }

    #[test]
    fn missing_implementation_blocks_conclusion() {
        let mut inputs = ready_inputs();
        inputs.implementation = None;
        let err = ReviewCycle::from_inputs(inputs).conclusion().unwrap_err();
        assert!(err.contains(&ConclusionBlock::NoCurrentImplementation));
        assert!(err.contains(&ConclusionBlock::NoIndependentApproval));
    }

    #[test]
    fn writeback_enabled_and_verified_is_verified() {
        let out = classify_writeback(
            WritebackPolicy::Enabled,
            &WritebackResult::Updated {
                target: "doc".into(),
                published_document: Some("doc".into()),
                revision: Some(8),
                verified: true,
            },
        );
        assert_eq!(
            out,
            WritebackOutcome::Verified {
                revision: Some(8),
                document: Some("doc".into()),
            }
        );
    }

    #[test]
    fn a_verified_child_publication_carries_the_child_document_and_its_revision() {
        // The pinned source is preserved; a managed child is the published
        // document. The outcome carries the child, not the source, and stays
        // verified even when the child's own revision is not recorded.
        let out = classify_writeback(
            WritebackPolicy::Enabled,
            &WritebackResult::Updated {
                target: "parent-doc".into(),
                published_document: Some("child-doc".into()),
                revision: None,
                verified: true,
            },
        );
        assert_eq!(
            out,
            WritebackOutcome::Verified {
                revision: None,
                document: Some("child-doc".into()),
            }
        );
    }

    #[test]
    fn writeback_enabled_without_result_is_pending() {
        let out = classify_writeback(WritebackPolicy::Enabled, &WritebackResult::None);
        assert_eq!(out, WritebackOutcome::Pending);
    }

    #[test]
    fn an_incomplete_update_proof_stays_pending() {
        let out = classify_writeback(
            WritebackPolicy::Enabled,
            &WritebackResult::Updated {
                target: "doc".into(),
                published_document: None,
                revision: None,
                verified: false,
            },
        );
        assert_eq!(out, WritebackOutcome::Pending);
    }

    #[test]
    fn disabled_policy_with_a_skip_is_not_applicable() {
        let out = classify_writeback(WritebackPolicy::Disabled, &WritebackResult::Skipped);
        assert_eq!(out, WritebackOutcome::Skipped);
    }

    #[test]
    fn a_wrong_target_result_is_a_target_violation_not_a_pending() {
        let out = classify_writeback(
            WritebackPolicy::Enabled,
            &WritebackResult::WrongTarget {
                target: "other-doc".into(),
            },
        );
        assert_eq!(out, WritebackOutcome::WrongTarget);
    }

    #[test]
    fn a_failed_result_is_failed_under_any_policy() {
        assert_eq!(
            classify_writeback(WritebackPolicy::Enabled, &WritebackResult::Failed),
            WritebackOutcome::Failed
        );
        assert_eq!(
            classify_writeback(WritebackPolicy::Disabled, &WritebackResult::Failed),
            WritebackOutcome::Failed
        );
    }
}
