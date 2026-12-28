//! Durable projection of lifecycle control actions (pause/resume/cancel).
//!
//! Each control action persists one record carrying its `action_id`, the run
//! it targets, the submitted optimistic-lock version (`requested_cursor`) and,
//! once its lifecycle event is appended, the committed sequence that makes it
//! applicable (`applicable_at_cursor`). Like [`crate::flow_store`], this store
//! is a projection: the journal append of the lifecycle event (carrying the
//! same `action_id`) is the single durable commit, and the service reconciles
//! this projection against the journal at startup. A record that is only
//! `Pending` (prepared, never appended) is invisible to a consumer and is
//! marked `Aborted` by reconciliation; a committed event whose record is
//! missing is rebuilt from the journal.
//!
//! Records are written atomically through a candidate copy, like the other
//! stores, so a failed write leaves memory and disk consistent.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const STORE_FILE: &str = "control.json";

/// A lifecycle control command. Distinct from [`a2a_core::workflow::Command`]:
/// a cancel maps to a `Stop` transition, but the control vocabulary the
/// operator and the consumer speak is pause/resume/cancel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlCommand {
    Pause,
    Resume,
    Cancel,
}

/// The decision a consumer (coordinator) records when it honors an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckDecision {
    Held,
    Resumed,
    Refused,
}

impl AckDecision {
    /// Parse a coordinator's wire decision string into a decision, or `None`
    /// for an unknown value (which then confirms nothing).
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "held" => Some(Self::Held),
            "resumed" => Some(Self::Resumed),
            "refused" => Some(Self::Refused),
            _ => None,
        }
    }

    /// Whether this acknowledgment is compatible with the command it answers.
    /// An incompatible pair (for example a `resumed` reply to a pause) never
    /// confirms the action.
    pub fn is_compatible_with(self, command: ControlCommand) -> bool {
        matches!(
            (command, self),
            (ControlCommand::Pause, AckDecision::Held)
                | (ControlCommand::Resume, AckDecision::Resumed)
                | (ControlCommand::Cancel, AckDecision::Refused)
        )
    }
}

/// How far a control action has progressed. The applicable/committed fact is
/// derived from the journal, not read from this value alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlStatus {
    /// The record is written but its lifecycle append is not confirmed. A
    /// consumer never sees a `Pending` action.
    Pending,
    /// The lifecycle event committed (its sequence is `applicable_at_cursor`);
    /// the action is readable and awaits a correlated receipt.
    Accepted,
    /// A compatible receipt was observed under the verified run identity.
    Succeeded,
    /// Committed but no compatible receipt is observed yet.
    NeedsReconciliation,
    /// A later control action for the same run replaced this one; a late
    /// receipt can no longer confirm it.
    Superseded,
    /// Reconciliation found no committing event for this record; it never
    /// applied (a prepared write whose append never happened).
    Aborted,
}

impl ControlStatus {
    /// Whether an action in this status is exposed to a consumer as the current
    /// applicable action. Prepared, superseded and aborted actions are not.
    pub fn is_applicable(self) -> bool {
        matches!(
            self,
            ControlStatus::Accepted | ControlStatus::NeedsReconciliation | ControlStatus::Succeeded
        )
    }
}

/// One persisted control action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlAction {
    pub action_id: String,
    pub run_id: String,
    pub command: ControlCommand,
    /// The optimistic-lock version the submission carried (cursor N). Used only
    /// as a submission precondition, never as the applicability version.
    pub requested_cursor: u64,
    /// The sequence of the committing lifecycle event (cursor N+1). `None`
    /// while `Pending`. This, not `requested_cursor`, is what makes the action
    /// applicable and confirmable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applicable_at_cursor: Option<u64>,
    pub status: ControlStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver_ack: Option<AckDecision>,
    pub created_at_ms: u64,
}

/// The persisted control document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ControlData {
    #[serde(default)]
    pub actions: Vec<ControlAction>,
}

/// Why a control store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// No action has the requested id.
    UnknownAction,
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The control-action projection with durable persistence.
pub struct ControlStore {
    path: Option<PathBuf>,
    data: Mutex<ControlData>,
}

impl ControlStore {
    /// Open the store under `dir`, loading an existing document if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            ControlData::default()
        };
        Ok(Self {
            path: Some(path),
            data: Mutex::new(data),
        })
    }

    /// Build an in-memory store that persists nothing.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: Mutex::new(ControlData::default()),
        }
    }

    /// A snapshot of every stored action.
    pub fn actions(&self) -> Vec<ControlAction> {
        self.lock().actions.clone()
    }

    /// Every action targeting a run, in insertion order.
    pub fn actions_for_run(&self, run_id: &str) -> Vec<ControlAction> {
        self.lock()
            .actions
            .iter()
            .filter(|a| a.run_id == run_id)
            .cloned()
            .collect()
    }

    /// The action with the given id, if any.
    pub fn get(&self, action_id: &str) -> Option<ControlAction> {
        self.lock()
            .actions
            .iter()
            .find(|a| a.action_id == action_id)
            .cloned()
    }

    /// The current applicable action for a run: the applicable action with the
    /// highest committed sequence. Prepared, superseded and aborted actions are
    /// never returned, so a consumer only ever sees a live, committed action.
    pub fn current_for_run(&self, run_id: &str) -> Option<ControlAction> {
        self.lock()
            .actions
            .iter()
            .filter(|a| a.run_id == run_id && a.status.is_applicable())
            .max_by_key(|a| a.applicable_at_cursor.unwrap_or(0))
            .cloned()
    }

    /// Insert a pending record for an action about to append its event.
    pub fn put_pending(&self, action: ControlAction) -> Result<(), StoreError> {
        let mut data = self.lock();
        let mut candidate = data.clone();
        candidate
            .actions
            .retain(|a| a.action_id != action.action_id);
        candidate.actions.push(action);
        self.persist(&candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(())
    }

    /// Mark a record committed at the given sequence, then recompute which of the
    /// run's actions is current by committed-cursor order: the applicable action
    /// with the highest `applicable_at_cursor` stays live and every other
    /// applicable action of the run drops to `Superseded`. Ordering by cursor,
    /// not by update arrival, is what keeps an out-of-order or replayed commit
    /// from resurrecting an older action. Done under one lock so the commit and
    /// the supersede cannot be split.
    pub fn set_committed(
        &self,
        action_id: &str,
        applicable_at_cursor: u64,
    ) -> Result<(), StoreError> {
        let mut data = self.lock();
        let mut candidate = data.clone();
        let record = candidate
            .actions
            .iter_mut()
            .find(|a| a.action_id == action_id)
            .ok_or(StoreError::UnknownAction)?;
        let run_id = record.run_id.clone();
        record.applicable_at_cursor = Some(applicable_at_cursor);
        // A confirmed append makes the action applicable again. An earlier
        // reconcile may have marked a prepared record `Aborted` (its append had
        // not landed yet); now that the committing event is proven, the action
        // must be able to become applicable, so an `Aborted` row is reactivated
        // alongside a `Pending` one. `resupersede_run` then decides whether a
        // later action of the run supersedes it.
        if matches!(
            record.status,
            ControlStatus::Pending | ControlStatus::Aborted
        ) {
            record.status = ControlStatus::Accepted;
        }
        Self::resupersede_run(&mut candidate, &run_id);
        self.persist(&candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(())
    }

    /// Recompute supersession for a run by committed-cursor order: the applicable
    /// action with the highest `applicable_at_cursor` is current; every other
    /// applicable action of the run becomes `Superseded`. A `Succeeded` action
    /// that a later action replaces is history, so it is superseded too.
    fn resupersede_run(data: &mut ControlData, run_id: &str) {
        let top = data
            .actions
            .iter()
            .filter(|a| a.run_id == run_id && a.status.is_applicable())
            .filter_map(|a| a.applicable_at_cursor)
            .max();
        let Some(top) = top else { return };
        for a in data.actions.iter_mut() {
            if a.run_id == run_id
                && a.status.is_applicable()
                && a.applicable_at_cursor.unwrap_or(0) < top
            {
                a.status = ControlStatus::Superseded;
            }
        }
    }

    /// Record an observed receipt decision and the resulting status, but only
    /// when the action is still the run's current applicable action. A receipt
    /// prepared against an action that a later control action has since replaced
    /// confirms nothing: applicability is re-evaluated here, at confirm time.
    /// Returns whether the record was updated.
    pub fn set_ack(
        &self,
        action_id: &str,
        ack: AckDecision,
        status: ControlStatus,
    ) -> Result<bool, StoreError> {
        let mut data = self.lock();
        let mut candidate = data.clone();
        let current = candidate
            .actions
            .iter()
            .filter(|a| a.status.is_applicable())
            .filter(|a| {
                candidate
                    .actions
                    .iter()
                    .find(|r| r.action_id == action_id)
                    .map(|r| r.run_id == a.run_id)
                    .unwrap_or(false)
            })
            .max_by_key(|a| a.applicable_at_cursor.unwrap_or(0))
            .map(|a| a.action_id.clone());
        if current.as_deref() != Some(action_id) {
            // The action is no longer the current applicable one (superseded,
            // aborted, or never committed): a late receipt does not confirm it.
            return Ok(false);
        }
        let record = candidate
            .actions
            .iter_mut()
            .find(|a| a.action_id == action_id)
            .ok_or(StoreError::UnknownAction)?;
        record.receiver_ack = Some(ack);
        record.status = status;
        self.persist(&candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(true)
    }

    /// Downgrade an action to `NeedsReconciliation`, but only when it is still
    /// `Accepted` at the given committed version under the store lock. A receipt
    /// that confirmed the action to `Succeeded` concurrently is never clobbered:
    /// applicability is re-checked here, at write time, not from a stale
    /// snapshot. Returns whether the record was downgraded.
    pub fn mark_needs_reconciliation_if_accepted(
        &self,
        action_id: &str,
        applicable_at_cursor: u64,
    ) -> Result<bool, StoreError> {
        let mut data = self.lock();
        let mut candidate = data.clone();
        let record = candidate
            .actions
            .iter_mut()
            .find(|a| a.action_id == action_id)
            .ok_or(StoreError::UnknownAction)?;
        if record.status != ControlStatus::Accepted
            || record.applicable_at_cursor != Some(applicable_at_cursor)
        {
            return Ok(false);
        }
        record.status = ControlStatus::NeedsReconciliation;
        self.persist(&candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(true)
    }

    /// Set a record's status (used by reconciliation, e.g. mark `Aborted`).
    pub fn set_status(&self, action_id: &str, status: ControlStatus) -> Result<(), StoreError> {
        let mut data = self.lock();
        let mut candidate = data.clone();
        let record = candidate
            .actions
            .iter_mut()
            .find(|a| a.action_id == action_id)
            .ok_or(StoreError::UnknownAction)?;
        record.status = status;
        self.persist(&candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControlData> {
        self.data.lock().expect("control store mutex poisoned")
    }

    fn persist(&self, data: &ControlData) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, path)
    }
}

/// Load a stored document, rejecting malformed data on reload.
fn load(path: &Path) -> io::Result<ControlData> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn action(
        action_id: &str,
        run_id: &str,
        command: ControlCommand,
        requested: u64,
    ) -> ControlAction {
        ControlAction {
            action_id: action_id.to_string(),
            run_id: run_id.to_string(),
            command,
            requested_cursor: requested,
            applicable_at_cursor: None,
            status: ControlStatus::Pending,
            receiver_ack: None,
            created_at_ms: 1,
        }
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-control-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pending_is_invisible_until_committed_then_round_trips_on_reload() {
        let dir = tempdir();
        let store = ControlStore::open(&dir).unwrap();
        store
            .put_pending(action("a1", "r1", ControlCommand::Pause, 1))
            .unwrap();
        // A prepared (pending) action is not exposed to a consumer.
        assert!(store.current_for_run("r1").is_none());
        store.set_committed("a1", 2).unwrap();
        let current = store.current_for_run("r1").unwrap();
        assert_eq!(current.status, ControlStatus::Accepted);
        assert_eq!(current.applicable_at_cursor, Some(2));
        let reopened = ControlStore::open(&dir).unwrap();
        let got = reopened.get("a1").unwrap();
        assert_eq!(got.applicable_at_cursor, Some(2));
        assert_eq!(got.status, ControlStatus::Accepted);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_later_committed_action_supersedes_the_earlier_one() {
        let store = ControlStore::in_memory();
        store
            .put_pending(action("a1", "r1", ControlCommand::Pause, 1))
            .unwrap();
        store.set_committed("a1", 2).unwrap();
        store
            .put_pending(action("a2", "r1", ControlCommand::Resume, 2))
            .unwrap();
        store.set_committed("a2", 3).unwrap();
        // The current applicable action is the latest committed one.
        let current = store.current_for_run("r1").unwrap();
        assert_eq!(current.action_id, "a2");
        // The earlier action is superseded and can no longer be confirmed.
        assert_eq!(store.get("a1").unwrap().status, ControlStatus::Superseded);
    }

    #[test]
    fn ack_records_the_decision_and_status() {
        let store = ControlStore::in_memory();
        store
            .put_pending(action("a1", "r1", ControlCommand::Pause, 1))
            .unwrap();
        store.set_committed("a1", 2).unwrap();
        assert!(store
            .set_ack("a1", AckDecision::Held, ControlStatus::Succeeded)
            .unwrap());
        let got = store.get("a1").unwrap();
        assert_eq!(got.receiver_ack, Some(AckDecision::Held));
        assert_eq!(got.status, ControlStatus::Succeeded);
    }

    #[test]
    fn an_out_of_order_commit_does_not_resurrect_an_older_action() {
        let store = ControlStore::in_memory();
        store
            .put_pending(action("a1", "r1", ControlCommand::Pause, 1))
            .unwrap();
        store
            .put_pending(action("a2", "r1", ControlCommand::Resume, 2))
            .unwrap();
        // The later action commits first (higher cursor), then the earlier one
        // commits out of order. Cursor order, not arrival, decides the current.
        store.set_committed("a2", 3).unwrap();
        store.set_committed("a1", 2).unwrap();
        let current = store.current_for_run("r1").unwrap();
        assert_eq!(current.action_id, "a2");
        assert_eq!(store.get("a1").unwrap().status, ControlStatus::Superseded);
    }

    #[test]
    fn a_stale_downgrade_never_clobbers_a_concurrent_confirmation() {
        let store = ControlStore::in_memory();
        store
            .put_pending(action("a1", "r1", ControlCommand::Pause, 1))
            .unwrap();
        store.set_committed("a1", 2).unwrap();
        // A receipt confirms the action to Succeeded.
        assert!(store
            .set_ack("a1", AckDecision::Held, ControlStatus::Succeeded)
            .unwrap());
        // A reconcile pass that read the action as Accepted before the receipt
        // tries to downgrade it: the conditional write refuses, Succeeded stands.
        assert!(!store
            .mark_needs_reconciliation_if_accepted("a1", 2)
            .unwrap());
        assert_eq!(store.get("a1").unwrap().status, ControlStatus::Succeeded);
        // The downgrade does apply when the action is genuinely still Accepted.
        store
            .put_pending(action("a2", "r2", ControlCommand::Pause, 1))
            .unwrap();
        store.set_committed("a2", 2).unwrap();
        assert!(store
            .mark_needs_reconciliation_if_accepted("a2", 2)
            .unwrap());
        assert_eq!(
            store.get("a2").unwrap().status,
            ControlStatus::NeedsReconciliation
        );
    }

    #[test]
    fn a_receipt_for_a_replaced_action_confirms_nothing() {
        let store = ControlStore::in_memory();
        store
            .put_pending(action("a1", "r1", ControlCommand::Pause, 1))
            .unwrap();
        store.set_committed("a1", 2).unwrap();
        // A later action replaces a1 before a1's receipt is reconciled.
        store
            .put_pending(action("a2", "r1", ControlCommand::Resume, 2))
            .unwrap();
        store.set_committed("a2", 3).unwrap();
        // A late held-receipt aimed at the now-superseded pause must not confirm.
        assert!(!store
            .set_ack("a1", AckDecision::Held, ControlStatus::Succeeded)
            .unwrap());
        assert_eq!(store.get("a1").unwrap().status, ControlStatus::Superseded);
        assert_eq!(store.get("a1").unwrap().receiver_ack, None);
    }

    #[test]
    fn ack_compatibility_matches_command() {
        assert!(AckDecision::Held.is_compatible_with(ControlCommand::Pause));
        assert!(AckDecision::Resumed.is_compatible_with(ControlCommand::Resume));
        assert!(AckDecision::Refused.is_compatible_with(ControlCommand::Cancel));
        assert!(!AckDecision::Resumed.is_compatible_with(ControlCommand::Pause));
        assert!(!AckDecision::Held.is_compatible_with(ControlCommand::Cancel));
    }

    #[test]
    fn set_committed_reactivates_an_aborted_record_once_its_event_is_proven() {
        let store = ControlStore::in_memory();
        store
            .put_pending(action("a1", "r1", ControlCommand::Pause, 1))
            .unwrap();
        // A reconcile wrongly marked the prepared record Aborted (its append had
        // not landed yet), so it is not exposed to a consumer.
        store.set_status("a1", ControlStatus::Aborted).unwrap();
        assert!(store.current_for_run("r1").is_none());
        // The committing event is now proven: committing it reactivates the
        // action so it can be applicable again.
        store.set_committed("a1", 2).unwrap();
        let current = store.current_for_run("r1").unwrap();
        assert_eq!(current.status, ControlStatus::Accepted);
        assert_eq!(current.applicable_at_cursor, Some(2));
    }

    #[test]
    fn operations_on_unknown_action_are_refused() {
        let store = ControlStore::in_memory();
        assert!(matches!(
            store.set_committed("ghost", 1),
            Err(StoreError::UnknownAction)
        ));
        assert!(matches!(
            store.set_status("ghost", ControlStatus::Aborted),
            Err(StoreError::UnknownAction)
        ));
    }
}
