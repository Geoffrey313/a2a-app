//! Flow state machine owned by the service.
//!
//! The engine validates a command against the current state and produces an
//! ordered event. Validation and durable commit are separated so a caller can
//! persist the event before advancing in-memory state: `prepare` never mutates,
//! `commit` advances only after the event is durable.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Schema version of a persisted [`Event`] line.
pub const EVENT_SCHEMA_VERSION: u32 = 1;

/// Lifecycle state of the managed flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowState {
    Idle,
    Running,
    Paused,
    Stopped,
}

/// A command the frontend may submit to drive the flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Start,
    Pause,
    Resume,
    Stop,
}

/// The kind of transition an accepted command produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Started,
    Paused,
    Resumed,
    Stopped,
}

/// An ordered, durable record of one accepted transition.
///
/// `launch_id` tags the `Started` event of a flow launch with that launch's
/// run identifier, so a persisted launch can be matched to the exact event
/// that committed it rather than to a sequence a failed append may leave
/// reusable. It is absent on every other transition and on events written
/// before this field existed; such a line still deserializes and replays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub schema_version: u32,
    pub seq: u64,
    pub kind: EventKind,
    pub state: FlowState,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_id: Option<String>,
}

/// A command rejected by the service.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CommandError {
    #[error("command {command:?} is not allowed in state {state:?}")]
    InvalidTransition { command: Command, state: FlowState },
    #[error("the flow is stopped and accepts no further command")]
    Terminal,
}

/// A commit rejected because the event does not follow the current cursor.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("event seq {got} does not follow cursor {expected}")]
pub struct CommitError {
    pub expected: u64,
    pub got: u64,
}

/// A replay rejected because the log is not a contiguous, consistent history.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReplayError {
    #[error("event seq {got} is not contiguous, expected {expected}")]
    NonContiguous { expected: u64, got: u64 },
    #[error("event at seq {seq} is inconsistent with the transition it records")]
    Inconsistent { seq: u64 },
}

/// Resolve the transition for a command, independent of sequencing.
///
/// Returns the resulting state and event kind, or a typed rejection. A stopped
/// flow rejects every command as terminal; any other disallowed pair is an
/// invalid transition.
fn transition(state: FlowState, command: Command) -> Result<(FlowState, EventKind), CommandError> {
    match (state, command) {
        (FlowState::Idle, Command::Start) => Ok((FlowState::Running, EventKind::Started)),
        (FlowState::Running, Command::Pause) => Ok((FlowState::Paused, EventKind::Paused)),
        (FlowState::Paused, Command::Resume) => Ok((FlowState::Running, EventKind::Resumed)),
        (FlowState::Running, Command::Stop) => Ok((FlowState::Stopped, EventKind::Stopped)),
        (FlowState::Paused, Command::Stop) => Ok((FlowState::Stopped, EventKind::Stopped)),
        (FlowState::Stopped, _) => Err(CommandError::Terminal),
        _ => Err(CommandError::InvalidTransition { command, state }),
    }
}

/// The command whose acceptance produces a given event kind.
fn command_for(kind: EventKind) -> Command {
    match kind {
        EventKind::Started => Command::Start,
        EventKind::Paused => Command::Pause,
        EventKind::Resumed => Command::Resume,
        EventKind::Stopped => Command::Stop,
    }
}

/// The service-owned flow state machine.
///
/// Holds the current state and the sequence cursor. Transitions are produced by
/// [`Engine::prepare`] and made effective by [`Engine::commit`]; the two steps
/// let a caller persist an event durably before advancing state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Engine {
    state: FlowState,
    cursor: u64,
}

impl Engine {
    /// A fresh engine in the initial state with an empty history.
    pub fn new() -> Self {
        Self {
            state: FlowState::Idle,
            cursor: 0,
        }
    }

    /// Current flow state.
    pub fn state(&self) -> FlowState {
        self.state
    }

    /// Sequence number of the last committed event (0 when none).
    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    /// Validate a command and produce the event it would commit, without
    /// mutating. `at_ms` is the caller's UNIX epoch timestamp in milliseconds.
    pub fn prepare(&self, command: Command, at_ms: u64) -> Result<Event, CommandError> {
        self.prepare_labeled(command, at_ms, None)
    }

    /// Like [`Engine::prepare`], but tags the produced event with a launch
    /// identifier. A flow launch passes the run's id so its `Started` event
    /// carries it; a later match on that id, not on the sequence, decides
    /// whether a persisted launch committed. Other callers pass `None`.
    pub fn prepare_labeled(
        &self,
        command: Command,
        at_ms: u64,
        launch_id: Option<String>,
    ) -> Result<Event, CommandError> {
        let (state, kind) = transition(self.state, command)?;
        Ok(Event {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: self.cursor + 1,
            kind,
            state,
            at_ms,
            launch_id,
        })
    }

    /// Make a prepared event effective. Rejects an event whose seq does not
    /// directly follow the cursor, which guards against a double commit.
    pub fn commit(&mut self, event: &Event) -> Result<(), CommitError> {
        if event.seq != self.cursor + 1 {
            return Err(CommitError {
                expected: self.cursor + 1,
                got: event.seq,
            });
        }
        self.state = event.state;
        self.cursor = event.seq;
        Ok(())
    }

    /// Rebuild an engine by replaying an ordered event history.
    ///
    /// Events must be contiguous from seq 1 and each must match a valid
    /// transition from the preceding state; otherwise replay fails rather than
    /// accept a corrupt or inconsistent log.
    pub fn replay(events: &[Event]) -> Result<Self, ReplayError> {
        let mut engine = Engine::new();
        for event in events {
            if event.seq != engine.cursor + 1 {
                return Err(ReplayError::NonContiguous {
                    expected: engine.cursor + 1,
                    got: event.seq,
                });
            }
            let expected = transition(engine.state, command_for(event.kind))
                .map_err(|_| ReplayError::Inconsistent { seq: event.seq })?;
            if expected != (event.state, event.kind) {
                return Err(ReplayError::Inconsistent { seq: event.seq });
            }
            engine.state = event.state;
            engine.cursor = event.seq;
        }
        Ok(engine)
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(engine: &mut Engine, command: Command) -> Result<Event, CommandError> {
        let event = engine.prepare(command, 0)?;
        engine.commit(&event).unwrap();
        Ok(event)
    }

    #[test]
    fn full_lifecycle_sequences_events() {
        let mut engine = Engine::new();
        assert_eq!(engine.state(), FlowState::Idle);
        let started = commit(&mut engine, Command::Start).unwrap();
        assert_eq!(started.seq, 1);
        assert_eq!(started.kind, EventKind::Started);
        assert_eq!(engine.state(), FlowState::Running);
        let paused = commit(&mut engine, Command::Pause).unwrap();
        assert_eq!(paused.seq, 2);
        assert_eq!(engine.state(), FlowState::Paused);
        commit(&mut engine, Command::Resume).unwrap();
        assert_eq!(engine.state(), FlowState::Running);
        let stopped = commit(&mut engine, Command::Stop).unwrap();
        assert_eq!(stopped.seq, 4);
        assert_eq!(engine.state(), FlowState::Stopped);
    }

    #[test]
    fn invalid_transition_is_rejected_without_mutation() {
        let engine = Engine::new();
        let err = engine.prepare(Command::Pause, 0).unwrap_err();
        assert_eq!(
            err,
            CommandError::InvalidTransition {
                command: Command::Pause,
                state: FlowState::Idle,
            }
        );
        assert_eq!(engine.state(), FlowState::Idle);
        assert_eq!(engine.cursor(), 0);
    }

    #[test]
    fn stopped_is_terminal() {
        let mut engine = Engine::new();
        commit(&mut engine, Command::Start).unwrap();
        commit(&mut engine, Command::Stop).unwrap();
        assert_eq!(
            engine.prepare(Command::Start, 0).unwrap_err(),
            CommandError::Terminal
        );
        assert_eq!(
            engine.prepare(Command::Resume, 0).unwrap_err(),
            CommandError::Terminal
        );
    }

    #[test]
    fn commit_rejects_non_sequential_event() {
        let mut engine = Engine::new();
        let event = engine.prepare(Command::Start, 0).unwrap();
        engine.commit(&event).unwrap();
        // Re-committing the same event is a double commit.
        let err = engine.commit(&event).unwrap_err();
        assert_eq!(
            err,
            CommitError {
                expected: 2,
                got: 1
            }
        );
    }

    #[test]
    fn replay_rebuilds_state() {
        let mut source = Engine::new();
        let e1 = source.prepare(Command::Start, 10).unwrap();
        source.commit(&e1).unwrap();
        let e2 = source.prepare(Command::Pause, 20).unwrap();
        source.commit(&e2).unwrap();
        let rebuilt = Engine::replay(&[e1, e2]).unwrap();
        assert_eq!(rebuilt.state(), FlowState::Paused);
        assert_eq!(rebuilt.cursor(), 2);
    }

    #[test]
    fn replay_rejects_non_contiguous_seq() {
        let event = Event {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: 2,
            kind: EventKind::Started,
            state: FlowState::Running,
            at_ms: 0,
            launch_id: None,
        };
        assert_eq!(
            Engine::replay(&[event]).unwrap_err(),
            ReplayError::NonContiguous {
                expected: 1,
                got: 2
            }
        );
    }

    #[test]
    fn replay_rejects_inconsistent_transition() {
        // seq is contiguous but the recorded state does not match a Start from Idle.
        let event = Event {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: 1,
            kind: EventKind::Started,
            state: FlowState::Paused,
            at_ms: 0,
            launch_id: None,
        };
        assert_eq!(
            Engine::replay(&[event]).unwrap_err(),
            ReplayError::Inconsistent { seq: 1 }
        );
    }
}
