//! Pure projection of a multi-auditor review round and its arbitration.
//!
//! In a multi-audit topology (protocol section 10) one review is carried out by
//! several independent leaf auditors and consolidated by a single arbiter. The
//! arbiter keeps a review-local journal (`review.json`) recording the outer
//! request, each leaf's child request and response and the digest of each
//! immutable leaf report, and writes `arbitration.md` with the outer verdict.
//!
//! This module performs no IO. It consumes facts the reader has already
//! validated against those artifacts (identities, correlation, re-hashed
//! reports, embedded envelopes) and projects, for one round: how the leaf
//! verdicts compare, whether the round has been consolidated, and whether the
//! arbiter's outer verdict has been processed by the implementer. Divergence is
//! not reduced to a verdict-type comparison: the leaf reports and the arbitral
//! report carry the finding-level trace, which the reader surfaces as full
//! bodies; the comparison here is only a coarse summary beside that trace.

use serde::{Deserialize, Serialize};

use crate::review_cycle::ChainKey;

/// A verdict kind shared by leaf auditors and the arbiter, independent of the
/// plan or code phase it was rendered in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeafVerdict {
    Approved,
    ChangesRequested,
    Blocked,
}

impl LeafVerdict {
    /// A stable snake_case code for transport and tests.
    pub fn code(self) -> &'static str {
        match self {
            LeafVerdict::Approved => "approved",
            LeafVerdict::ChangesRequested => "changes_requested",
            LeafVerdict::Blocked => "blocked",
        }
    }
}

/// Which review phase a round belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundKind {
    Plan,
    Code,
}

impl RoundKind {
    /// A stable snake_case code for transport and tests.
    pub fn code(self) -> &'static str {
        match self {
            RoundKind::Plan => "plan",
            RoundKind::Code => "code",
        }
    }
}

/// One independent leaf auditor's report, as validated by the reader. `body` is
/// the full report text within the reader's size bound, or `None` when the
/// report exceeds it and cannot be shown (the reference still lets the reader
/// point at the canonical file). `verified` is true only when the reader read
/// the report bytes and matched them to the recorded digest and the embedded
/// response envelope; an identified-but-oversize report is carried with
/// `verified = false` so it is shown yet never counts as reconciled evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafAuditReport {
    pub role: String,
    pub auditor: String,
    pub engine: Option<String>,
    pub focus: Option<String>,
    pub verdict: LeafVerdict,
    pub report_ref: String,
    pub report_sha256: String,
    pub verified: bool,
    pub body: Option<String>,
}

/// The arbiter's decision for a round, as validated by the reader. `verdict` is
/// the outer verdict type; `covered_roles` are the roles the review journal
/// recorded a reconciled child response for; `processed` is true only when the
/// outer verdict event has been processed by the implementer (it is recorded in
/// the run's processed events), distinguishing a locally decided round from a
/// globally received one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArbitrationFacts {
    pub arbitrator: String,
    pub verdict: LeafVerdict,
    pub report_ref: String,
    pub report_sha256: String,
    pub covered_roles: Vec<String>,
    pub processed: bool,
    pub body: Option<String>,
}

/// One multi-audit review round (a plan revision or a code iteration).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiAuditRound {
    pub kind: RoundKind,
    pub index: u32,
    pub outer_request_id: String,
    pub chain: ChainKey,
    pub commit: Option<String>,
    /// The leaf roles the launcher pinned for this review.
    pub expected_roles: Vec<String>,
    /// The review journal status recorded by the arbiter (COLLECTING, DECIDED or
    /// BLOCKED). Carried verbatim so an unexpected value is never read as decided.
    pub journal_status: String,
    pub leaves: Vec<LeafAuditReport>,
    pub arbitration: Option<ArbitrationFacts>,
}

/// How the leaf verdicts compare. Divergence of verdict type is a summary beside
/// the finding-level trace the reports carry, never a replacement for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    /// Every expected leaf is present and all leaf verdicts are equal.
    Converged,
    /// Every expected leaf is present but the leaf verdicts differ.
    Diverged,
    /// At least one expected leaf is not yet present.
    Incomplete,
}

impl Comparison {
    /// A stable snake_case code for transport and tests.
    pub fn code(self) -> &'static str {
        match self {
            Comparison::Converged => "converged",
            Comparison::Diverged => "diverged",
            Comparison::Incomplete => "incomplete",
        }
    }
}

/// The processing state of a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundStatus {
    /// Not every expected leaf has arrived, or no arbitration is recorded yet.
    Collecting,
    /// The arbiter recorded a decision, but the implementer has not processed the
    /// outer verdict yet: a locally decided round, not a confirmed one.
    DecidedLocal,
    /// The arbiter decided and the implementer processed the outer verdict.
    Processed,
    /// The review journal recorded a blocked status.
    Blocked,
}

impl RoundStatus {
    /// A stable snake_case code for transport and tests.
    pub fn code(self) -> &'static str {
        match self {
            RoundStatus::Collecting => "collecting",
            RoundStatus::DecidedLocal => "decided_local",
            RoundStatus::Processed => "processed",
            RoundStatus::Blocked => "blocked",
        }
    }
}

/// Why a round is not a confirmed, consolidated decision. Each block is
/// independent so a caller can report every unmet precondition at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiAuditBlock {
    /// Fewer than two distinct independent leaf reports are present.
    InsufficientIndependentAuditors,
    /// An expected leaf role has no reconciled report.
    MissingLeafReport,
    /// The review journal is not in its decided final state.
    JournalNotDecided,
    /// No arbitral decision is recorded.
    ArbitrationMissing,
    /// The arbitration does not cover every expected leaf role.
    ArbitrationNotCoveringAllLeaves,
    /// The outer verdict has not been processed by the implementer.
    ArbitrationNotProcessed,
}

impl MultiAuditBlock {
    /// A stable snake_case code for transport and tests.
    pub fn code(self) -> &'static str {
        match self {
            MultiAuditBlock::InsufficientIndependentAuditors => "insufficient_independent_auditors",
            MultiAuditBlock::MissingLeafReport => "missing_leaf_report",
            MultiAuditBlock::JournalNotDecided => "journal_not_decided",
            MultiAuditBlock::ArbitrationMissing => "arbitration_missing",
            MultiAuditBlock::ArbitrationNotCoveringAllLeaves => {
                "arbitration_not_covering_all_leaves"
            }
            MultiAuditBlock::ArbitrationNotProcessed => "arbitration_not_processed",
        }
    }
}

/// A satisfied consolidation guard: the arbiter's verdict for the round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Consolidated {
    pub verdict: LeafVerdict,
}

impl MultiAuditRound {
    /// The leaf report for `role`, if present.
    fn leaf(&self, role: &str) -> Option<&LeafAuditReport> {
        self.leaves.iter().find(|l| l.role == role)
    }

    /// Whether every expected role has a reconciled leaf report. A leaf counts
    /// only when the reader verified its bytes against the recorded digest and
    /// the embedded envelope, so an identified-but-oversize leaf, carried for
    /// display, is not reconciled evidence.
    fn all_leaves_present(&self) -> bool {
        !self.expected_roles.is_empty()
            && self
                .expected_roles
                .iter()
                .all(|role| self.leaf(role).is_some_and(|l| l.verified))
    }

    /// How the present leaf verdicts compare.
    pub fn comparison(&self) -> Comparison {
        if !self.all_leaves_present() {
            return Comparison::Incomplete;
        }
        let mut verdicts = self.expected_roles.iter().filter_map(|r| self.leaf(r));
        let Some(first) = verdicts.next() else {
            return Comparison::Incomplete;
        };
        if verdicts.all(|l| l.verdict == first.verdict) {
            Comparison::Converged
        } else {
            Comparison::Diverged
        }
    }

    /// Whether the review journal is in its decided final state.
    fn is_decided(&self) -> bool {
        self.journal_status.eq_ignore_ascii_case("decided")
    }

    /// The number of distinct independent auditors with a reconciled report. Two
    /// roles bound to the same agent are not two independent auditors.
    fn distinct_auditors(&self) -> usize {
        self.leaves
            .iter()
            .filter(|l| l.verified)
            .map(|l| l.auditor.as_str())
            .collect::<std::collections::BTreeSet<&str>>()
            .len()
    }

    /// The processing state of the round, derived from the same unmet conditions
    /// the consolidation guard reports, so the status and the guard can never
    /// disagree. `Processed` means every consolidation condition holds (a
    /// confirmed, received and consolidated decision); `DecidedLocal` means the
    /// only thing missing is the implementer having processed the outer verdict,
    /// which keeps the reception of the external event distinct from the review's
    /// probative consolidation; anything else substantive missing is `Collecting`.
    pub fn status(&self) -> RoundStatus {
        if self.journal_status.eq_ignore_ascii_case("blocked") {
            return RoundStatus::Blocked;
        }
        let blocks = self.consolidation_blocks();
        if blocks.is_empty() {
            return RoundStatus::Processed;
        }
        if blocks == [MultiAuditBlock::ArbitrationNotProcessed] {
            return RoundStatus::DecidedLocal;
        }
        RoundStatus::Collecting
    }

    /// Whether the arbitration's covered roles include every expected role.
    fn arbitration_covers_expected(&self, arbitration: &ArbitrationFacts) -> bool {
        self.expected_roles
            .iter()
            .all(|role| arbitration.covered_roles.iter().any(|c| c == role))
    }

    /// Every unmet precondition for a confirmed, consolidated decision: two or
    /// more distinct independent auditors, every expected leaf reconciled, the
    /// journal in its decided final state, an arbitration covering every leaf,
    /// and the outer verdict processed by the implementer. `status()` and
    /// `consolidation()` both read this one list, so they share a single
    /// confirmation decision.
    fn consolidation_blocks(&self) -> Vec<MultiAuditBlock> {
        let mut blocks = Vec::new();
        if self.distinct_auditors() < 2 {
            blocks.push(MultiAuditBlock::InsufficientIndependentAuditors);
        }
        if !self.all_leaves_present() {
            blocks.push(MultiAuditBlock::MissingLeafReport);
        }
        if !self.is_decided() {
            blocks.push(MultiAuditBlock::JournalNotDecided);
        }
        match self.arbitration.as_ref() {
            None => blocks.push(MultiAuditBlock::ArbitrationMissing),
            Some(arbitration) => {
                if !self.arbitration_covers_expected(arbitration) {
                    blocks.push(MultiAuditBlock::ArbitrationNotCoveringAllLeaves);
                }
                if !arbitration.processed {
                    blocks.push(MultiAuditBlock::ArbitrationNotProcessed);
                }
            }
        }
        blocks
    }

    /// The consolidation guard: `Ok` only when `consolidation_blocks` is empty,
    /// the exact condition under which `status()` returns `Processed`. Returns
    /// every unmet precondition otherwise.
    pub fn consolidation(&self) -> Result<Consolidated, Vec<MultiAuditBlock>> {
        let blocks = self.consolidation_blocks();
        if !blocks.is_empty() {
            return Err(blocks);
        }
        let arbitration = self
            .arbitration
            .as_ref()
            .expect("no blocks implies an arbitration");
        Ok(Consolidated {
            verdict: arbitration.verdict,
        })
    }
}

/// A projected multi-audit review: its rounds, most recent last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiAudit {
    rounds: Vec<MultiAuditRound>,
}

impl MultiAudit {
    /// Build a projection from validated round facts.
    pub fn from_rounds(rounds: Vec<MultiAuditRound>) -> Self {
        Self { rounds }
    }

    /// The projected rounds.
    pub fn rounds(&self) -> &[MultiAuditRound] {
        &self.rounds
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chain() -> ChainKey {
        ChainKey {
            requirements_sha256: "req".into(),
            plan_revision: 1,
            plan_sha256: "plan-1".into(),
        }
    }

    fn leaf(role: &str, verdict: LeafVerdict) -> LeafAuditReport {
        LeafAuditReport {
            role: role.into(),
            auditor: format!("agent-{role}"),
            engine: Some("claude".into()),
            focus: Some("functional".into()),
            verdict,
            report_ref: format!("audits/code/iteration-01/outer/auditor-{role}-claude.md"),
            report_sha256: format!("sha-{role}"),
            verified: true,
            body: Some("report body".into()),
        }
    }

    fn arbitration(verdict: LeafVerdict, processed: bool, roles: &[&str]) -> ArbitrationFacts {
        ArbitrationFacts {
            arbitrator: "arb".into(),
            verdict,
            report_ref: "audits/code/iteration-01/outer/arbitration.md".into(),
            report_sha256: "arb-sha".into(),
            covered_roles: roles.iter().map(|r| r.to_string()).collect(),
            processed,
            body: Some("arbitration body".into()),
        }
    }

    fn round(
        leaves: Vec<LeafAuditReport>,
        arbitration: Option<ArbitrationFacts>,
        journal_status: &str,
    ) -> MultiAuditRound {
        MultiAuditRound {
            kind: RoundKind::Code,
            index: 1,
            outer_request_id: "outer".into(),
            chain: chain(),
            commit: Some("c0ffee".into()),
            expected_roles: vec!["a1".into(), "a2".into()],
            journal_status: journal_status.into(),
            leaves,
            arbitration,
        }
    }

    #[test]
    fn two_independent_leaves_with_a_processed_arbitration_is_consolidated() {
        let r = round(
            vec![
                leaf("a1", LeafVerdict::Approved),
                leaf("a2", LeafVerdict::Approved),
            ],
            Some(arbitration(LeafVerdict::Approved, true, &["a1", "a2"])),
            "DECIDED",
        );
        assert_eq!(r.comparison(), Comparison::Converged);
        assert_eq!(r.status(), RoundStatus::Processed);
        assert_eq!(
            r.consolidation().expect("consolidated").verdict,
            LeafVerdict::Approved
        );
    }

    #[test]
    fn processed_status_holds_exactly_when_consolidation_succeeds() {
        // The status and the guard share one confirmation decision: a round reads
        // Processed if and only if it consolidates, across the decided/processed,
        // decided-local, same-auditor and journal-collecting shapes.
        let cases = [
            (true, true, "DECIDED", vec!["a1", "a2"], true),
            (true, false, "DECIDED", vec!["a1", "a2"], false),
            (false, true, "DECIDED", vec!["a1", "a2"], false),
            (true, true, "COLLECTING", vec!["a1", "a2"], false),
            (true, true, "DECIDED", vec!["a1"], false),
        ];
        for (distinct, processed, journal, covers, expect_processed) in cases {
            let (mut a1, mut a2) = (
                leaf("a1", LeafVerdict::Approved),
                leaf("a2", LeafVerdict::Approved),
            );
            if !distinct {
                a1.auditor = "same".into();
                a2.auditor = "same".into();
            }
            let r = round(
                vec![a1, a2],
                Some(arbitration(LeafVerdict::Approved, processed, &covers)),
                journal,
            );
            assert_eq!(
                r.status() == RoundStatus::Processed,
                r.consolidation().is_ok(),
                "status and guard disagree for {journal} distinct={distinct} processed={processed}"
            );
            assert_eq!(r.status() == RoundStatus::Processed, expect_processed);
        }
    }

    #[test]
    fn same_verdict_type_with_different_findings_still_converges_by_type_but_keeps_both_reports() {
        // Verdict-type comparison is a coarse summary: two change requests
        // converge on type, yet both leaf reports stay present so the reader can
        // surface their differing findings and the arbiter's resolution.
        let r = round(
            vec![
                leaf("a1", LeafVerdict::ChangesRequested),
                leaf("a2", LeafVerdict::ChangesRequested),
            ],
            Some(arbitration(
                LeafVerdict::ChangesRequested,
                true,
                &["a1", "a2"],
            )),
            "DECIDED",
        );
        assert_eq!(r.comparison(), Comparison::Converged);
        assert_eq!(r.leaves.len(), 2);
        assert_eq!(r.status(), RoundStatus::Processed);
    }

    #[test]
    fn divergent_leaf_verdicts_are_reported_as_diverged() {
        let r = round(
            vec![
                leaf("a1", LeafVerdict::Approved),
                leaf("a2", LeafVerdict::ChangesRequested),
            ],
            Some(arbitration(
                LeafVerdict::ChangesRequested,
                true,
                &["a1", "a2"],
            )),
            "DECIDED",
        );
        assert_eq!(r.comparison(), Comparison::Diverged);
        assert_eq!(r.status(), RoundStatus::Processed);
    }

    #[test]
    fn a_decided_but_unprocessed_round_is_decided_local_not_confirmed() {
        let r = round(
            vec![
                leaf("a1", LeafVerdict::Approved),
                leaf("a2", LeafVerdict::Approved),
            ],
            Some(arbitration(LeafVerdict::Approved, false, &["a1", "a2"])),
            "DECIDED",
        );
        assert_eq!(r.status(), RoundStatus::DecidedLocal);
        let err = r.consolidation().unwrap_err();
        assert!(err.contains(&MultiAuditBlock::ArbitrationNotProcessed));
    }

    #[test]
    fn a_missing_leaf_is_incomplete_and_collecting() {
        let r = round(vec![leaf("a1", LeafVerdict::Approved)], None, "COLLECTING");
        assert_eq!(r.comparison(), Comparison::Incomplete);
        assert_eq!(r.status(), RoundStatus::Collecting);
        let err = r.consolidation().unwrap_err();
        assert!(err.contains(&MultiAuditBlock::MissingLeafReport));
        assert!(err.contains(&MultiAuditBlock::InsufficientIndependentAuditors));
        assert!(err.contains(&MultiAuditBlock::ArbitrationMissing));
    }

    #[test]
    fn a_blocked_journal_status_is_blocked() {
        let r = round(
            vec![
                leaf("a1", LeafVerdict::Approved),
                leaf("a2", LeafVerdict::Blocked),
            ],
            Some(arbitration(LeafVerdict::Blocked, false, &["a1", "a2"])),
            "BLOCKED",
        );
        assert_eq!(r.status(), RoundStatus::Blocked);
    }

    #[test]
    fn two_roles_bound_to_the_same_agent_are_not_independent() {
        // Both leaf roles map to the same auditor name: not two independent
        // auditors, so the round cannot consolidate however else it is complete.
        let mut a1 = leaf("a1", LeafVerdict::Approved);
        let mut a2 = leaf("a2", LeafVerdict::Approved);
        a1.auditor = "same-agent".into();
        a2.auditor = "same-agent".into();
        let r = round(
            vec![a1, a2],
            Some(arbitration(LeafVerdict::Approved, true, &["a1", "a2"])),
            "DECIDED",
        );
        let err = r.consolidation().unwrap_err();
        assert!(err.contains(&MultiAuditBlock::InsufficientIndependentAuditors));
        // The status shares the guard's decision: an unconsolidatable round is
        // never presented as a confirmed decision.
        assert_eq!(r.status(), RoundStatus::Collecting);
        assert_ne!(r.status(), RoundStatus::Processed);
    }

    #[test]
    fn an_identified_but_oversize_leaf_is_not_reconciled_evidence() {
        // A leaf carried only for display (verified = false, body dropped)
        // keeps its reference but never counts toward the leaves present or the
        // independent-auditor count, so the round cannot consolidate on it.
        let mut a2 = leaf("a2", LeafVerdict::Approved);
        a2.verified = false;
        a2.body = None;
        let r = round(
            vec![leaf("a1", LeafVerdict::Approved), a2],
            Some(arbitration(LeafVerdict::Approved, true, &["a1", "a2"])),
            "DECIDED",
        );
        assert_eq!(r.comparison(), Comparison::Incomplete);
        let err = r.consolidation().unwrap_err();
        assert!(err.contains(&MultiAuditBlock::MissingLeafReport));
        assert!(err.contains(&MultiAuditBlock::InsufficientIndependentAuditors));
    }

    #[test]
    fn a_journal_not_in_its_decided_state_does_not_consolidate() {
        // Every leaf and a processed arbitration are present, but the journal is
        // still deciding: this is not merely the external verdict pending, so the
        // round is still collecting, never confirmed.
        let r = round(
            vec![
                leaf("a1", LeafVerdict::Approved),
                leaf("a2", LeafVerdict::Approved),
            ],
            Some(arbitration(LeafVerdict::Approved, true, &["a1", "a2"])),
            "COLLECTING",
        );
        assert_eq!(r.status(), RoundStatus::Collecting);
        let err = r.consolidation().unwrap_err();
        assert!(err.contains(&MultiAuditBlock::JournalNotDecided));
    }

    #[test]
    fn an_arbitration_not_covering_all_leaves_does_not_consolidate() {
        let r = round(
            vec![
                leaf("a1", LeafVerdict::Approved),
                leaf("a2", LeafVerdict::Approved),
            ],
            Some(arbitration(LeafVerdict::Approved, true, &["a1"])),
            "DECIDED",
        );
        assert_eq!(r.status(), RoundStatus::Collecting);
        let err = r.consolidation().unwrap_err();
        assert!(err.contains(&MultiAuditBlock::ArbitrationNotCoveringAllLeaves));
    }
}
