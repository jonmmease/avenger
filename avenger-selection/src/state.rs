//! A selection's state: its resolution and its clauses.

use crate::{Clause, Resolution};

/// A selection's resolution and its clauses, in the order of their owners.
#[derive(Clone, Debug, Default)]
pub struct SelectionState {
    pub resolution: Resolution,
    pub clauses: Vec<Clause>,
}

impl SelectionState {
    /// Apply a changed contribution. An empty list of conditions clears just this
    /// writer, even when a different owner has won a global selection. A condition
    /// containing a set of zero tuples is an active contribution.
    pub fn write(&mut self, clause: Clause) {
        let same_key =
            |old: &Clause| old.owner == clause.owner && old.partition == clause.partition;
        if clause.conditions.is_empty() {
            self.clauses.retain(|old| !same_key(old));
        } else if self.resolution == Resolution::Global {
            self.clauses.clear();
            self.clauses.push(clause);
        } else if let Some(old) = self.clauses.iter_mut().find(|old| same_key(old)) {
            *old = clause;
        } else {
            self.clauses.push(clause);
        }
    }

    /// A state of `resolution` with `clauses`.
    pub fn new(resolution: Resolution, clauses: Vec<Clause>) -> Self {
        Self {
            resolution,
            clauses,
        }
    }
}
