//! Local ticket tracker: tickets with a lifecycle state kept distinct from the
//! flow's own state, a dependency graph validated against cycles, and an
//! optional attachment to a flow run.
//!
//! This module is pure domain logic with no I/O. A ticket carries a title, a
//! lifecycle `state`, an optional `acceptance` note surfaced in the ticket
//! detail, dependency references to other tickets and an optional `run_id`
//! linking it to a flow. A dependency edge points from a ticket to a ticket it
//! depends on. The module validates a ticket's own fields and validates a whole
//! set of tickets together, so a self-dependency, an unknown dependency or a
//! cycle is refused before anything is stored. The lifecycle states are a
//! separate type from `workflow::FlowState`: a ticket's state never mixes with
//! the flow's state.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum size, in bytes, of a ticket title accepted and stored.
pub const MAX_TITLE_BYTES: usize = 200;

/// Maximum size, in bytes, of a ticket acceptance note accepted and stored. It
/// sits well below the daemon's transport body limit so an oversize value is
/// refused with a domain reason rather than a transport error.
pub const MAX_ACCEPTANCE_BYTES: usize = 4 * 1024;

/// A ticket's lifecycle state, distinct from the flow's own state.
///
/// These are tracking states for local decomposition, not execution-scheduling
/// states. They are deliberately separate from `crate::workflow::FlowState` so
/// the two can never be conflated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketState {
    Todo,
    InProgress,
    Blocked,
    Done,
    Cancelled,
}

impl Default for TicketState {
    fn default() -> Self {
        Self::Todo
    }
}

/// A local ticket with its lifecycle state, dependencies and optional flow link.
///
/// `deps` holds the ids of tickets this ticket depends on. `run_id` links the
/// ticket to a flow by the flow's stable identity; `None` means unattached.
/// `created_at_ms` and `updated_at_ms` are assigned by the store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    pub id: String,
    pub title: String,
    pub state: TicketState,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub acceptance: String,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Why a ticket or a set of tickets is not valid.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TicketError {
    #[error("ticket field '{field}' must not be empty")]
    Empty { field: &'static str },
    #[error("ticket title exceeds the maximum of {limit} bytes")]
    TitleTooLong { limit: usize },
    #[error("ticket acceptance exceeds the maximum of {limit} bytes")]
    AcceptanceTooLong { limit: usize },
    #[error("ticket '{id}' lists the same dependency more than once")]
    DuplicateDependency { id: String },
    #[error("ticket '{id}' cannot depend on itself")]
    SelfDependency { id: String },
    #[error("ticket '{from}' depends on unknown ticket '{to}'")]
    UnknownDependency { from: String, to: String },
    #[error("dependencies form a cycle through ticket '{id}'")]
    DependencyCycle { id: String },
}

impl Ticket {
    /// Validate the ticket's own fields, independent of the rest of the set.
    ///
    /// The id and timestamps are assigned by the store and not checked here.
    /// Dependency references to other tickets are validated by
    /// [`validate_graph`], which needs the whole set.
    pub fn validate(&self) -> Result<(), TicketError> {
        if self.title.trim().is_empty() {
            return Err(TicketError::Empty { field: "title" });
        }
        if self.title.len() > MAX_TITLE_BYTES {
            return Err(TicketError::TitleTooLong {
                limit: MAX_TITLE_BYTES,
            });
        }
        if self.acceptance.len() > MAX_ACCEPTANCE_BYTES {
            return Err(TicketError::AcceptanceTooLong {
                limit: MAX_ACCEPTANCE_BYTES,
            });
        }
        if let Some(run_id) = &self.run_id {
            if run_id.trim().is_empty() {
                return Err(TicketError::Empty { field: "run_id" });
            }
        }
        for (i, dep) in self.deps.iter().enumerate() {
            if dep == &self.id {
                return Err(TicketError::SelfDependency {
                    id: self.id.clone(),
                });
            }
            if self.deps[..i].contains(dep) {
                return Err(TicketError::DuplicateDependency {
                    id: self.id.clone(),
                });
            }
        }
        Ok(())
    }
}

/// Validate a whole set of tickets as a dependency graph.
///
/// Every ticket must pass its own field validation, every dependency must
/// reference a ticket present in the set, and the directed graph of
/// dependencies must be acyclic. This is called on the candidate set at each
/// mutation, so a rejected mutation never changes the stored graph.
pub fn validate_graph(tickets: &[Ticket]) -> Result<(), TicketError> {
    for t in tickets {
        t.validate()?;
    }
    for t in tickets {
        for dep in &t.deps {
            if !tickets.iter().any(|other| &other.id == dep) {
                return Err(TicketError::UnknownDependency {
                    from: t.id.clone(),
                    to: dep.clone(),
                });
            }
        }
    }
    detect_cycle(tickets)
}

/// Depth-first cycle detection over the dependency edges, three-colour marking.
///
/// `White` is unvisited, `Grey` is on the current path and `Black` is fully
/// explored. Reaching a `Grey` node again closes a cycle.
fn detect_cycle(tickets: &[Ticket]) -> Result<(), TicketError> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        White,
        Grey,
        Black,
    }

    fn visit<'a>(
        id: &'a str,
        tickets: &'a [Ticket],
        marks: &mut std::collections::HashMap<&'a str, Mark>,
    ) -> Result<(), TicketError> {
        marks.insert(id, Mark::Grey);
        if let Some(t) = tickets.iter().find(|t| t.id == id) {
            for dep in &t.deps {
                match marks.get(dep.as_str()).copied().unwrap_or(Mark::White) {
                    Mark::Grey => return Err(TicketError::DependencyCycle { id: dep.clone() }),
                    Mark::Black => {}
                    Mark::White => visit(dep, tickets, marks)?,
                }
            }
        }
        marks.insert(id, Mark::Black);
        Ok(())
    }

    let mut marks: std::collections::HashMap<&str, Mark> = std::collections::HashMap::new();
    for t in tickets {
        if marks.get(t.id.as_str()).copied().unwrap_or(Mark::White) == Mark::White {
            visit(&t.id, tickets, &mut marks)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(id: &str, deps: &[&str]) -> Ticket {
        Ticket {
            id: id.to_string(),
            title: format!("Ticket {id}"),
            state: TicketState::Todo,
            deps: deps.iter().map(|d| d.to_string()).collect(),
            run_id: None,
            acceptance: String::new(),
            created_at_ms: 0,
            updated_at_ms: 0,
        }
    }

    #[test]
    fn a_minimal_ticket_is_valid_and_defaults_to_todo() {
        let t = ticket("a", &[]);
        assert_eq!(t.state, TicketState::default());
        assert_eq!(t.state, TicketState::Todo);
        t.validate().unwrap();
    }

    #[test]
    fn an_empty_title_is_refused() {
        let mut t = ticket("a", &[]);
        t.title = "   ".to_string();
        assert!(matches!(
            t.validate(),
            Err(TicketError::Empty { field: "title" })
        ));
    }

    #[test]
    fn an_oversize_title_or_acceptance_is_refused() {
        let mut t = ticket("a", &[]);
        t.title = "x".repeat(MAX_TITLE_BYTES + 1);
        assert!(matches!(
            t.validate(),
            Err(TicketError::TitleTooLong { .. })
        ));
        let mut t = ticket("a", &[]);
        t.acceptance = "x".repeat(MAX_ACCEPTANCE_BYTES + 1);
        assert!(matches!(
            t.validate(),
            Err(TicketError::AcceptanceTooLong { .. })
        ));
    }

    #[test]
    fn a_blank_run_id_is_refused_but_none_is_allowed() {
        let mut t = ticket("a", &[]);
        t.run_id = Some("  ".to_string());
        assert!(matches!(
            t.validate(),
            Err(TicketError::Empty { field: "run_id" })
        ));
        t.run_id = None;
        t.validate().unwrap();
        t.run_id = Some("local".to_string());
        t.validate().unwrap();
    }

    #[test]
    fn a_self_dependency_and_a_duplicate_dependency_are_refused() {
        let t = ticket("a", &["a"]);
        assert!(matches!(
            t.validate(),
            Err(TicketError::SelfDependency { .. })
        ));
        let t = ticket("a", &["b", "b"]);
        assert!(matches!(
            t.validate(),
            Err(TicketError::DuplicateDependency { .. })
        ));
    }

    #[test]
    fn a_dependency_exposes_its_prerequisites_in_an_acyclic_set() {
        // a -> b -> c, plus a -> c: a valid diamond-free chain.
        let set = vec![
            ticket("a", &["b", "c"]),
            ticket("b", &["c"]),
            ticket("c", &[]),
        ];
        validate_graph(&set).unwrap();
        // The dependency references are preserved and visible on the ticket.
        assert_eq!(set[0].deps, vec!["b".to_string(), "c".to_string()]);
    }

    #[test]
    fn an_unknown_dependency_is_refused() {
        let set = vec![ticket("a", &["ghost"])];
        assert!(matches!(
            validate_graph(&set),
            Err(TicketError::UnknownDependency { .. })
        ));
    }

    #[test]
    fn a_direct_cycle_is_refused() {
        let set = vec![ticket("a", &["b"]), ticket("b", &["a"])];
        assert!(matches!(
            validate_graph(&set),
            Err(TicketError::DependencyCycle { .. })
        ));
    }

    #[test]
    fn a_longer_cycle_is_refused() {
        let set = vec![
            ticket("a", &["b"]),
            ticket("b", &["c"]),
            ticket("c", &["a"]),
        ];
        assert!(matches!(
            validate_graph(&set),
            Err(TicketError::DependencyCycle { .. })
        ));
    }
}
