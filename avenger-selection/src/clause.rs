//! The clauses of a selection: the part of the selection that each owner wrote.

use std::collections::BTreeMap;

use arrow::array::ArrayRef;
use avenger_scales::scalar::Scalar;

use crate::{Condition, Result, SelectionError};

/// The typed grouping values that identify one panel of a selection writer.
/// An ungrouped writer has an empty partition.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Partition(pub(crate) BTreeMap<String, Scalar>);

impl Partition {
    /// Each named column supplies one value, which may be null.
    pub fn try_from_arrays(columns: impl IntoIterator<Item = (String, ArrayRef)>) -> Result<Self> {
        let mut values = BTreeMap::new();
        for (name, array) in columns {
            if name.is_empty()
                || array.len() != 1
                || values.insert(name, Scalar::new(array)).is_some()
            {
                return Err(SelectionError::Condition("invalid panel column".into()));
            }
        }
        Ok(Self(values))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The panel key in column name order, sharing the Arrow buffers.
    pub fn arrays(&self) -> impl Iterator<Item = (String, ArrayRef)> + '_ {
        self.0
            .iter()
            .map(|(name, value)| (name.clone(), value.array().clone()))
    }

    /// Compare a chart's panel key without building another partition.
    pub fn matches(&self, columns: &BTreeMap<String, ArrayRef>) -> bool {
        self.0.len() == columns.len()
            && columns.iter().all(|(name, value)| {
                value.len() == 1 && self.0.get(name) == Some(&Scalar(value.clone()))
            })
    }
}

/// The part of a selection that one owner, such as a plot, wrote: conditions that a row matches
/// when it matches all of them.
#[must_use]
#[derive(Clone, Debug)]
pub struct Clause {
    /// The id of the unit or the overlay that wrote it.
    pub owner: String,
    /// The partition values of the owner, its own and those of its ancestors, by column.
    pub partition: Partition,
    /// The conditions, all of which a row matches.
    pub conditions: Vec<Condition>,
}

impl Clause {
    /// A clause of the unit or the overlay with the id `owner`.
    pub fn new(owner: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            partition: Partition::default(),
            conditions: Vec::new(),
        }
    }

    /// A writer's contribution is specific to its panel within a selection.
    pub fn same_writer(&self, other: &Self) -> bool {
        self.owner == other.owner && self.partition == other.partition
    }

    /// A partition value of the owner: its own values and those of its ancestors name it, with
    /// its id.
    pub fn partition(mut self, column: impl Into<String>, value: impl Into<Scalar>) -> Self {
        self.partition.0.insert(column.into(), value.into());
        self
    }

    /// A condition, which a row matches together with the clause's other conditions.
    pub fn condition(mut self, condition: Condition) -> Self {
        self.conditions.push(condition);
        self
    }

    /// Conditions, which a row matches together with the clause's other conditions.
    pub fn conditions(mut self, conditions: impl IntoIterator<Item = Condition>) -> Self {
        self.conditions.extend(conditions);
        self
    }
}
