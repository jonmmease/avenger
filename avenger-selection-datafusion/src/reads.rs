//! What a query reads of the states of selections, call by call, so a dataflow over the query's
//! plan can cut it where a part stops reading an input that changes, such as the clause of a plot
//! that a brush moves.

use std::collections::BTreeSet;

use datafusion::{
    common::{
        tree_node::{TreeNode, TreeNodeRecursion},
        DFSchema, Result,
    },
    logical_expr::{
        expr::{Placeholder, ScalarFunction},
        Expr,
    },
};

use crate::{
    bind::marker,
    lower::{fold_options, selected_function, Options},
};

/// The clauses of one selection that a call reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionRead {
    /// The placeholder of the selection's state, such as `$brush`.
    pub parameter: String,
    pub owners: Owners,
}

/// The owners whose clauses a call reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owners {
    /// The clauses of every owner but these.
    AllBut {
        prefixes: BTreeSet<String>,
        exact: BTreeSet<String>,
    },
    /// The clauses of these owners alone.
    Only(BTreeSet<String>),
}

impl Owners {
    /// Keep equivalent exclusions equal when the graph decides where to cut.
    pub fn all_but(prefixes: BTreeSet<String>, mut exact: BTreeSet<String>) -> Self {
        exact.retain(|name| {
            !prefixes
                .iter()
                .any(|p| avenger_selection::owner_matches(p, name))
        });
        Self::AllBut { prefixes, exact }
    }

    pub fn reads(&self, owner: &str) -> bool {
        match self {
            Self::Only(names) => names.contains(owner),
            Self::AllBut { prefixes, exact } => {
                !exact.contains(owner)
                    && !prefixes
                        .iter()
                        .any(|p| avenger_selection::owner_matches(p, owner))
            }
        }
    }
}

/// What `expr`, an expression over the rows of `schema` in an unbound plan, reads of the states of
/// selections: a read for each `selected` call and each `in_keys` call of a pre-aggregation's
/// rollup whose state is a placeholder.
///
/// - `selected` reads the clauses of every owner but those that it skips: the owners of
///   `without`, and the owners of `exclude_own` unless it is faceted. With `empty => 'none'`, it
///   also reads whether the selection has clauses, so it reads every owner.
/// - `in_keys($s, owner, keys)` reads the clauses of `owner` alone.
pub fn selection_reads(expr: &Expr, schema: &DFSchema) -> Result<Vec<SelectionRead>> {
    let mut reads = Vec::new();
    expr.apply(|expr| {
        let Expr::ScalarFunction(ScalarFunction { func, args }) = expr else {
            return Ok(TreeNodeRecursion::Continue);
        };
        let Some(Expr::Placeholder(Placeholder { id, .. })) = args.first() else {
            return Ok(TreeNodeRecursion::Continue);
        };
        if let Some(selected) = selected_function(func) {
            let options = Options::parse(&fold_options(args, schema)?)?.selected;
            let mut prefixes = BTreeSet::new();
            let mut exact = BTreeSet::new();
            if !options.empty_selects_none {
                prefixes.extend(options.without);
                if !options.faceted {
                    exact.extend(options.exclude_own);
                }
            }
            debug_assert!(!options.empty_selects_none || selected.moving.is_none());
            exact.extend(selected.moving.iter().cloned());
            reads.push(SelectionRead {
                parameter: id.clone(),
                owners: Owners::all_but(prefixes, exact),
            });
        } else if let (Some(_), [_, Expr::Literal(owner, _), _]) = (marker(func), args.as_slice()) {
            let owner = owner.try_as_str().flatten().unwrap_or_default().to_string();
            reads.push(SelectionRead {
                parameter: id.clone(),
                owners: Owners::Only(BTreeSet::from([owner])),
            });
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(reads)
}
