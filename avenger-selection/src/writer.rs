//! Evaluate a writer's already typed inputs. The caller evaluates the guard
//! first and supplies no operands for a clear.
use std::collections::BTreeMap;

use arrow::{
    array::{new_empty_array, new_null_array, Array, ArrayRef, BooleanArray},
    compute::{concat, filter, kernels::cmp, sort},
    datatypes::DataType,
};

use crate::{condition::cast_to, Clause, Condition, Partition, Result, SelectionError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClauseTest {
    Members,
    Array,
    Lower { strict: bool },
    Upper { strict: bool },
}

/// Each slot holds one scalar, including a one-row list for IN UNNEST.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClauseTerm {
    pub field: String,
    pub data_type: DataType,
    pub test: ClauseTest,
    pub slots: std::ops::Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClauseRecipe {
    pub selection: String,
    pub owner: String,
    pub partition: Partition,
    pub terms: Vec<ClauseTerm>,
}

impl ClauseRecipe {
    pub fn clear(&self) -> Clause {
        Clause {
            partition: self.partition.clone(),
            ..Clause::new(&self.owner)
        }
    }

    /// A host snapshot may still contain a panel that no longer exists.
    /// SQL reserves the owner ID across all panels of this selection.
    pub fn reserves(&self, selection: &str, owner: &str) -> bool {
        self.selection == selection && self.owner == owner
    }

    /// Restore only a contribution from this exact panel.
    pub fn owns(&self, selection: &str, clause: &Clause) -> bool {
        self.reserves(selection, &clause.owner) && self.partition == clause.partition
    }

    pub fn evaluate(&self, inputs: &[ArrayRef]) -> Result<Clause> {
        let mut fields = BTreeMap::<&str, Field>::new();
        for term in &self.terms {
            let operands = inputs.get(term.slots.clone()).ok_or_else(|| {
                SelectionError::Condition("invalid selection operand slots".into())
            })?;
            let field = fields.entry(&term.field).or_default();
            let ty = &term.data_type;
            match term.test {
                ClauseTest::Members | ClauseTest::Array => {
                    let values = if term.test == ClauseTest::Array {
                        cast_to(&elements(operands, ty)?, ty)?
                    } else {
                        let values = operands
                            .iter()
                            .map(|v| cast_to(v, ty))
                            .collect::<Result<Vec<_>>>()?;
                        match values.as_slice() {
                            [] => new_empty_array(ty),
                            [one] => one.clone(),
                            _ => concat(&values.iter().map(|v| v.as_ref()).collect::<Vec<_>>())?,
                        }
                    };
                    let mut values = canonical(&values)?;
                    if let Some(previous) = field.members.take() {
                        let prior = Condition::values(term.field.clone(), None, previous);
                        values = filter(&values, &prior.matches(std::slice::from_ref(&values))?)?;
                    }
                    field.members = Some(values);
                }
                ClauseTest::Lower { strict } | ClauseTest::Upper { strict } => {
                    let [value] = operands else {
                        return Err(SelectionError::Condition(
                            "a range bound needs one operand".into(),
                        ));
                    };
                    if value.len() != 1 {
                        return Err(SelectionError::Condition(
                            "a range bound must be scalar".into(),
                        ));
                    }
                    if value.logical_null_count() > 0 {
                        // SQL comparisons with NULL never match, unlike an absent endpoint.
                        field.members = Some(new_empty_array(ty));
                    } else {
                        let low = matches!(term.test, ClauseTest::Lower { .. });
                        let end = if low { &mut field.low } else { &mut field.high };
                        end.tighten(cast_to(value, ty)?, strict, low)?;
                    }
                }
            }
        }
        let conditions = fields
            .into_iter()
            .map(|(name, field)| field.finish(name))
            .collect::<Result<Vec<_>>>()?;
        Ok(self.clear().conditions(conditions))
    }
}

/// IN UNNEST consumes one list scalar. A null list has no members.
fn elements(operands: &[ArrayRef], ty: &DataType) -> Result<ArrayRef> {
    use arrow::array::AsArray;
    let [array] = operands else {
        return Err(SelectionError::Condition(
            "IN UNNEST needs one array".into(),
        ));
    };
    if array.len() != 1 {
        return Err(SelectionError::Condition("expected one array".into()));
    }
    if array.is_null(0) {
        return Ok(new_empty_array(ty));
    }
    Ok(match array.data_type() {
        DataType::List(_) => array.as_list::<i32>().value(0),
        DataType::LargeList(_) => array.as_list::<i64>().value(0),
        DataType::FixedSizeList(_, _) => array.as_fixed_size_list().value(0),
        _ => return Err(SelectionError::Condition("expected an array".into())),
    })
}

fn canonical(values: &ArrayRef) -> Result<ArrayRef> {
    if values.logical_null_count() == values.len() {
        return Ok(new_empty_array(values.data_type()));
    }
    let sorted = sort(
        values,
        Some(arrow::compute::SortOptions {
            descending: false,
            nulls_first: false,
        }),
    )?;
    let len = sorted.len() - sorted.null_count();
    let values = sorted.slice(0, len);
    if len < 2 {
        return Ok(values);
    }
    let next = cmp::neq(&values.slice(0, len - 1), &values.slice(1, len - 1))?;
    let keep = BooleanArray::from_iter(std::iter::once(true).chain(next.values().iter()).map(Some));
    Ok(filter(&values, &keep)?)
}

#[derive(Default)]
struct Bound {
    value: Option<ArrayRef>,
    strict: bool,
}

impl Bound {
    fn tighten(&mut self, value: ArrayRef, strict: bool, low: bool) -> Result<()> {
        if let Some(old) = &self.value {
            if cmp::eq(old, &value)?.value(0) {
                self.strict |= strict;
                return Ok(());
            }
            if cmp::lt(old, &value)?.value(0) != low {
                return Ok(());
            }
        }
        self.value = Some(value);
        self.strict = strict;
        Ok(())
    }
}

#[derive(Default)]
struct Field {
    members: Option<ArrayRef>,
    low: Bound,
    high: Bound,
}

impl Field {
    fn finish(self, field: &str) -> Result<Condition> {
        let Self { members, low, high } = self;
        let ty = match (&low.value, &high.value) {
            (Some(l), Some(h)) => {
                if cmp::gt(l, h)?.value(0)
                    || ((low.strict || high.strict) && cmp::eq(l, h)?.value(0))
                {
                    return Ok(Condition::values(
                        field,
                        None,
                        new_empty_array(l.data_type()),
                    ));
                }
                l.data_type()
            }
            (Some(v), None) | (None, Some(v)) => v.data_type(),
            (None, None) => {
                return Ok(Condition::values(
                    field,
                    None,
                    members.expect("a field has at least one test"),
                ))
            }
        };
        let null = new_null_array(ty, 1);
        let ends = concat(&[
            low.value.as_ref().unwrap_or(&null).as_ref(),
            high.value.as_ref().unwrap_or(&null).as_ref(),
        ])?;
        let range = Condition::Range {
            column: field.to_owned(),
            channel: None,
            ends,
            exclude_start: low.strict,
            exclude_end: high.strict,
            cells: None,
        };
        match members {
            Some(values) => Ok(Condition::values(
                field,
                None,
                filter(&values, &range.matches(std::slice::from_ref(&values))?)?,
            )),
            None => Ok(range),
        }
    }
}
