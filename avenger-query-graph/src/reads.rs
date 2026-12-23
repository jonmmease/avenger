//! What a plan reads of a run's inputs: the parameters that its expressions read, the owners
//! whose clauses its selection calls read, and whether it calls a volatile or a stable function.

use std::collections::{BTreeMap, BTreeSet};

use avenger_selection_datafusion::{selection_reads, Owners, SelectionRead};
use datafusion::{
    arrow::{array::Array, datatypes::DataType},
    common::{
        metadata::FieldMetadata,
        tree_node::{TreeNode, TreeNodeRecursion},
        DFSchema, Result, ScalarValue,
    },
    logical_expr::{
        expr::{AggregateFunction, ScalarFunction, WindowFunction},
        utils::merge_schema,
        Expr, LogicalPlan, Volatility,
    },
};

/// If `expr` is a nested `get_field(..., 'f')` chain rooted at a placeholder `$p`, returns
/// `("$p", ["f1", "f2", ...])` from outermost struct down to the accessed leaf field.
pub(crate) fn struct_field_access(expr: &Expr) -> Option<(String, Vec<String>)> {
    let mut path = Vec::new();
    let mut cur = expr;
    while let Expr::ScalarFunction(ScalarFunction { func, args }) = cur {
        if *func != datafusion::functions::core::get_field() || args.len() != 2 {
            return None;
        }
        let Expr::Literal(key, _) = &args[1] else {
            return None;
        };
        let field = key.try_as_str().flatten()?;
        path.push(field.to_string());
        cur = &args[0];
    }
    if path.is_empty() {
        return None;
    }
    let Expr::Placeholder(placeholder) = cur else {
        return None;
    };
    path.reverse();
    Some((placeholder.id.clone(), path))
}

/// Extracts the value (and optional Arrow field metadata) at `path` inside a `ScalarValue::Struct`.
/// Returns `None` if `value` is not a struct or any path segment is missing.
pub(crate) fn extract_struct_field(
    value: &ScalarValue,
    path: &[String],
) -> Option<(ScalarValue, Option<FieldMetadata>)> {
    let mut cur = value.clone();
    let mut meta: Option<FieldMetadata> = None;
    for (idx, segment) in path.iter().enumerate() {
        let ScalarValue::Struct(arr) = &cur else {
            return None;
        };
        let (pos, field) = arr.fields().find(segment)?;
        meta = (!field.metadata().is_empty()).then(|| FieldMetadata::from(field.metadata()));
        if arr.is_null(0) {
            // A NULL struct yields NULL for any nested field; walk remaining schema for leaf type.
            let mut dt = field.data_type();
            let mut leaf_meta = meta;
            for rest in &path[idx + 1..] {
                let DataType::Struct(fields) = dt else {
                    return None;
                };
                let (_, next_field) = fields.find(rest)?;
                dt = next_field.data_type();
                leaf_meta = (!next_field.metadata().is_empty())
                    .then(|| FieldMetadata::from(next_field.metadata()));
            }
            return Some((ScalarValue::try_new_null(dt).ok()?, leaf_meta));
        }
        cur = ScalarValue::try_from_array(arr.column(pos), 0).ok()?;
    }
    Some((cur, meta))
}

/// Whether an expression observes a parameter's full value or only its nullness (`IS [NOT] NULL`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ReadMode {
    Nullness,
    Value,
}

/// How a plan reads one parameter placeholder.
#[derive(Clone, Debug, Eq)]
pub(crate) enum ParamRead {
    /// The whole parameter is read directly (either its full value or only `IS [NOT] NULL`).
    Whole(ReadMode),
    /// Every read accesses literal `get_field` paths of a struct parameter.
    Fields(BTreeMap<Vec<String>, ReadMode>),
}

impl PartialEq for ParamRead {
    /// Graph cut boundaries (`Reads::eq`) depend on *which* parameter/fields are read, not whether
    /// one operator checks `IS [NOT] NULL` on the same field another operator compares by value.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Whole(_), Self::Whole(_)) => true,
            (Self::Fields(a), Self::Fields(b)) => a.len() == b.len() && a.keys().eq(b.keys()),
            _ => false,
        }
    }
}

/// The inputs of a run that a plan reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reads {
    /// The ids of the placeholders of parameters, such as `$year`.
    pub params: BTreeSet<String>,
    /// Per-parameter precision: whether the whole value, whole nullness, or specific struct field
    /// paths (value or nullness) are read.
    pub param_fields: BTreeMap<String, ParamRead>,
    /// The owners whose clauses the plan reads, by the id of the selection's placeholder.
    pub selections: BTreeMap<String, Owners>,
    /// Whether the plan calls a volatile or a stable function.
    pub volatile: bool,
}

impl Reads {
    /// The number of inputs, for ordering the conjuncts of a filter.
    pub fn count(&self) -> usize {
        self.params.len() + self.selections.len()
    }

    fn record_whole_param(&mut self, id: String, mode: ReadMode) {
        self.params.insert(id.clone());
        match self.param_fields.entry(id) {
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(ParamRead::Whole(mode));
            }
            std::collections::btree_map::Entry::Occupied(mut e) => match e.get_mut() {
                ParamRead::Whole(cur) => *cur = (*cur).max(mode),
                ParamRead::Fields(_) => *e.get_mut() = ParamRead::Whole(ReadMode::Value),
            },
        }
    }

    fn record_field_param(&mut self, id: String, path: Vec<String>, mode: ReadMode) {
        self.params.insert(id.clone());
        match self.param_fields.entry(id) {
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(ParamRead::Fields(BTreeMap::from([(path, mode)])));
            }
            std::collections::btree_map::Entry::Occupied(mut e) => match e.get_mut() {
                ParamRead::Whole(cur) => *cur = ReadMode::Value,
                ParamRead::Fields(paths) => {
                    paths
                        .entry(path)
                        .and_modify(|cur| *cur = (*cur).max(mode))
                        .or_insert(mode);
                }
            },
        }
    }

    /// Add the inputs that `other` reads.
    pub fn add(&mut self, other: &Reads) {
        self.params.extend(other.params.iter().cloned());
        for (id, other_read) in &other.param_fields {
            match (self.param_fields.get_mut(id), other_read) {
                (None, _) => {
                    self.param_fields.insert(id.clone(), other_read.clone());
                }
                (Some(ParamRead::Whole(a)), ParamRead::Whole(b)) => {
                    *a = (*a).max(*b);
                }
                (Some(ParamRead::Fields(a)), ParamRead::Fields(b)) => {
                    for (path, mode) in b {
                        a.entry(path.clone())
                            .and_modify(|cur| *cur = (*cur).max(*mode))
                            .or_insert(*mode);
                    }
                }
                (Some(slot), _) => {
                    *slot = ParamRead::Whole(ReadMode::Value);
                }
            }
        }
        // Any param in `other.params` without a `param_fields` entry is treated as whole value.
        for id in &other.params {
            if !other.param_fields.contains_key(id) {
                self.param_fields
                    .insert(id.clone(), ParamRead::Whole(ReadMode::Value));
            }
        }
        for (parameter, owners) in &other.selections {
            let merged = match self.selections.get(parameter) {
                Some(mine) => union(mine, owners),
                None => owners.clone(),
            };
            self.selections.insert(parameter.clone(), merged);
        }
        self.volatile |= other.volatile;
    }

    /// The selection reads, one for each selection.
    pub fn selection_reads(&self) -> Vec<SelectionRead> {
        (self.selections.iter())
            .map(|(parameter, owners)| SelectionRead {
                parameter: parameter.clone(),
                owners: owners.clone(),
            })
            .collect()
    }

    /// What `expr`, an expression over the rows of `schema`, reads, without its subqueries. Each
    /// selection call that `selection_reads` reports takes its selection's placeholder as its
    /// first argument. A placeholder is a parameter when it appears more often than its
    /// selection calls, so a parameter can share a selection's name.
    pub fn of_expr(expr: &Expr, schema: &DFSchema) -> Result<Reads> {
        let mut reads = Reads::default();
        let mut calls: BTreeMap<String, usize> = BTreeMap::new();
        for read in selection_reads(expr, schema)? {
            *calls.entry(read.parameter.clone()).or_default() += 1;
            reads.add(&Reads {
                selections: BTreeMap::from([(read.parameter, read.owners)]),
                ..Reads::default()
            });
        }
        expr.apply(|expr| {
            if let Expr::IsNull(inner) | Expr::IsNotNull(inner) = expr {
                if let Some((id, path)) = struct_field_access(inner) {
                    if calls.get(&id).copied().unwrap_or(0) == 0 {
                        reads.record_field_param(id, path, ReadMode::Nullness);
                        return Ok(TreeNodeRecursion::Jump);
                    }
                }
                if let Expr::Placeholder(placeholder) = inner.as_ref() {
                    if calls.get(&placeholder.id).copied().unwrap_or(0) == 0 {
                        reads.record_whole_param(placeholder.id.clone(), ReadMode::Nullness);
                        return Ok(TreeNodeRecursion::Jump);
                    }
                }
            }
            if let Some((id, path)) = struct_field_access(expr) {
                if calls.get(&id).copied().unwrap_or(0) == 0 {
                    reads.record_field_param(id, path, ReadMode::Value);
                    return Ok(TreeNodeRecursion::Jump);
                }
            }
            match expr {
                Expr::ScalarFunction(ScalarFunction { func, .. }) => {
                    reads.volatile |= func.signature().volatility != Volatility::Immutable;
                }
                Expr::AggregateFunction(AggregateFunction { func, .. }) => {
                    reads.volatile |= func.signature().volatility != Volatility::Immutable;
                }
                Expr::WindowFunction(window) => {
                    let WindowFunction { fun, .. } = window.as_ref();
                    reads.volatile |= fun.signature().volatility != Volatility::Immutable;
                }
                Expr::Placeholder(placeholder) => {
                    let calls = calls.entry(placeholder.id.clone()).or_default();
                    match *calls {
                        0 => {
                            reads.record_whole_param(placeholder.id.clone(), ReadMode::Value);
                        }
                        _ => *calls -= 1,
                    }
                }
                _ => {}
            }
            Ok(TreeNodeRecursion::Continue)
        })?;
        Ok(reads)
    }

    /// What the operator `plan` reads through its own expressions and their subqueries, without
    /// its inputs.
    pub fn of_operator(plan: &LogicalPlan) -> Result<Reads> {
        let schema = match plan {
            LogicalPlan::TableScan(scan) => scan.projected_schema.as_ref().clone(),
            _ => merge_schema(&plan.inputs()),
        };
        let mut reads = Reads::default();
        reads.volatile |= avenger_sql_external_functions::table::Node::of(plan).is_some();
        if matches!(plan, LogicalPlan::TableScan(_)) {
            reads.volatile |= avenger_sql_js_functions::contains_js(plan)?
                || avenger_sql_wasm_functions::contains_wasm(plan)?;
        }
        for expr in plan.expressions() {
            reads.add(&Reads::of_expr(&expr, &schema)?);
        }
        plan.apply_subqueries(|subquery| {
            reads.add(&Reads::of_plan(subquery)?);
            Ok(TreeNodeRecursion::Continue)
        })?;
        Ok(reads)
    }

    /// What the plan `plan` reads, with its inputs and its subqueries.
    pub fn of_plan(plan: &LogicalPlan) -> Result<Reads> {
        let mut reads = Reads::of_operator(plan)?;
        for input in plan.inputs() {
            reads.add(&Reads::of_plan(input)?);
        }
        Ok(reads)
    }
}

/// The owners that two reads of one selection read together.
fn union(a: &Owners, b: &Owners) -> Owners {
    use avenger_selection::owner_matches;
    use Owners::{AllBut, Only};
    match (a, b) {
        (
            AllBut {
                prefixes: left,
                exact: l,
            },
            AllBut {
                prefixes: right,
                exact: r,
            },
        ) => {
            let covered = |name: &str, prefixes: &BTreeSet<String>| {
                prefixes.iter().any(|p| owner_matches(p, name))
            };
            // A name stays excluded only when both reads skip it.
            let prefixes = left
                .union(right)
                .filter(|p| covered(p, left) && covered(p, right))
                .cloned()
                .collect();
            let exact = l
                .union(r)
                .filter(|name| !a.reads(name) && !b.reads(name))
                .cloned()
                .collect();
            Owners::all_but(prefixes, exact)
        }
        (Only(a), Only(b)) => Only(a.union(b).cloned().collect()),
        (AllBut { prefixes, exact }, Only(read)) | (Only(read), AllBut { prefixes, exact }) => {
            AllBut {
                prefixes: prefixes
                    .iter()
                    .filter(|p| !read.iter().any(|r| owner_matches(p, r)))
                    .cloned()
                    .collect(),
                exact: exact.difference(read).cloned().collect(),
            }
        }
    }
}

#[test]
fn combined_reads_distinguish_subtrees_from_individual_owners() {
    let parent = Owners::all_but(BTreeSet::from(["delay".into()]), BTreeSet::new());
    let child = BTreeSet::from(["delay.range".to_string()]);
    assert_eq!(
        Owners::all_but(BTreeSet::from(["delay".into()]), child.clone()),
        parent
    );
    let exact = Owners::all_but(BTreeSet::new(), child.clone());
    assert_eq!(union(&parent, &exact), exact);
    assert!(union(&parent, &Owners::Only(child)).reads("delay.range"));
    assert!(exact.reads("delay.range.low"));
}
