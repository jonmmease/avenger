//! A selection SET describes conditions on future rows. Only its guard and
//! operands are scalar SQL expressions evaluated in the scope of the SET.

use super::{
    expr::{literal_string, Scope},
    model::PlaceKind,
    selection::{named, single_name},
    selection_checks::{Owner, OwnerId, Write, Writer},
    Pass, Selection, StatementPlan,
};
use avenger_sql_syntax::{
    ast::{self, AstNode, BinaryOp as Op, LiteralKind, PrefixOp},
    TextEdit, TextRange,
};
use datafusion::{arrow::datatypes::DataType, common::DFSchema, logical_expr::LogicalPlan};
use std::collections::{HashMap, HashSet};

/// Each input has its own plan so an inactive guard can skip all operands.
/// A false or NULL guard clears this writer's clause.
#[derive(Clone, Debug)]
pub struct ClausePlan {
    pub partition: avenger_selection::Partition,
    pub selection: String,
    pub id: String,
    pub guard: Option<LogicalPlan>,
    pub conditions: Vec<ClauseCondition>,
}

impl ClausePlan {
    pub fn plans(&self) -> impl Iterator<Item = &LogicalPlan> {
        self.guard
            .iter()
            .chain(self.conditions.iter().flat_map(|c| &c.operands))
    }
}

/// One conjunct. Multiple bounds on a field are intersected at evaluation time.
#[derive(Clone, Debug)]
pub struct ClauseCondition {
    pub field: String,
    pub range: TextRange,
    pub test: ClauseTest,
    pub operands: Vec<LogicalPlan>,
    /// The type of the reader column, after checking all readers.
    pub data_type: Option<DataType>,
}

pub use avenger_selection::ClauseTest;

pub(super) fn input_type(test: ClauseTest, plan: &LogicalPlan) -> &DataType {
    let ty = plan.schema().field(0).data_type();
    match (test, ty) {
        (
            ClauseTest::Array,
            DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _),
        ) => f.data_type(),
        _ => ty,
    }
}

/// Reserve explicit names even when their statement follows a generated name.
/// Keep allocation separate from the counter for anonymous marks.
#[derive(Default, Clone)]
pub(super) struct Ids {
    reserved: HashSet<String>,
    by_statement: HashMap<(Option<usize>, TextRange), String>,
}

impl Ids {
    pub(super) fn reserve(
        stmts: &[ast::Stmt],
        instances: &[super::component::Instance],
        active: &super::pipe_if::Active,
    ) -> Self {
        let mut ids = Self::default();
        let selections: HashMap<_, _> = stmts
            .iter()
            .filter_map(|stmt| match stmt {
                ast::Stmt::DeclareStmt(d) if crate::data::declares_selection(d) => Some(d),
                _ => None,
            })
            .flat_map(|d| d.names().filter_map(|n| n.text()))
            .map(|n| (n.to_ascii_lowercase(), n))
            .collect();
        ids.reserved
            .extend(instances.iter().map(|i| i.id.to_ascii_lowercase()));
        ids.scope(stmts, &selections, None, "", &active.scoped(&[], None));
        for (index, instance) in instances.iter().enumerate() {
            let Some(body) = &instance.body else { continue };
            let Some(create) = body
                .syntax()
                .ancestors()
                .find_map(ast::CreateComponentStmt::cast)
            else {
                continue;
            };
            let targets = create
                .param_list()
                .iter()
                .flat_map(|list| list.parameters())
                .filter(|p| p.param_type().is_some_and(|ty| ty.is_selection()))
                .filter_map(|p| p.name()?.text())
                .map(|n| (n.to_ascii_lowercase(), n))
                .collect();
            ids.scope(
                &super::component::body_statements(body),
                &targets,
                Some(index),
                &format!("{}.", instance.id),
                &active.scoped(instances, Some(index)),
            );
        }
        ids
    }

    fn scope(
        &mut self,
        stmts: &[ast::Stmt],
        selections: &HashMap<String, String>,
        instance: Option<usize>,
        prefix: &str,
        active: &super::pipe_if::Active,
    ) {
        if selections.is_empty() {
            return;
        }
        let mut writers = Vec::new();
        for stmt in stmts {
            if matches!(stmt, ast::Stmt::CreateComponentStmt(_)) {
                continue;
            }
            if let ast::Stmt::SetStmt(set) = stmt {
                if let Some(name) = set
                    .name_ref()
                    .and_then(|n| n.text())
                    .and_then(|n| selections.get(&n.to_ascii_lowercase()))
                {
                    let explicit = set
                        .options()
                        .and_then(|opts| {
                            opts.syntax()
                                .children()
                                .filter_map(ast::OptionEntry::cast)
                                .find(|e| {
                                    e.name()
                                        .and_then(|n| n.text())
                                        .is_some_and(|n| n.eq_ignore_ascii_case("id"))
                                })
                        })
                        .and_then(|e| literal_string(&e.expr()?));
                    writers.push((set.syntax().text_range(), name, explicit));
                }
            }
            for node in stmt.syntax().descendants().filter(|n| active.contains(n)) {
                let value = if let Some(call) = ast::CallExpr::cast(node.clone()) {
                    named(call.arg_list().as_ref(), "id")
                } else if let Some(entry) = ast::OptionEntry::cast(node) {
                    entry
                        .name()
                        .and_then(|n| n.text())
                        .filter(|n| n.eq_ignore_ascii_case("id"))
                        .and_then(|_| entry.expr())
                } else {
                    None
                };
                if let Some(id) = value.as_ref().and_then(literal_string) {
                    self.reserved
                        .insert(format!("{prefix}{id}").to_ascii_lowercase());
                }
            }
        }
        // Earlier readers need the exact spelling that a later writer will use.
        for (at, name, explicit) in writers {
            let id = if let Some(id) = explicit {
                format!("{prefix}{id}")
            } else {
                let base = format!("{prefix}set_{name}");
                let mut id = base.clone();
                let mut n = 2;
                while !self.reserved.insert(id.to_ascii_lowercase()) {
                    id = format!("{base}_{n}");
                    n += 1;
                }
                id
            };
            self.by_statement.insert((instance, at), id);
        }
    }

    pub(super) fn canonical(&self, id: &str) -> Option<&str> {
        self.by_statement
            .values()
            .find(|known| known.eq_ignore_ascii_case(id))
            .map(String::as_str)
    }
}

pub(super) fn unparen(mut expr: ast::Expr) -> Option<ast::Expr> {
    while let ast::Expr::ParenExpr(p) = expr {
        expr = p.expr()?;
    }
    Some(expr)
}

fn null(expr: &ast::Expr) -> bool {
    matches!(expr, ast::Expr::Literal(lit) if lit.kind() == Some(LiteralKind::Null))
}

impl Pass<'_> {
    pub(super) fn set_selection(
        &mut self,
        set: &ast::SetStmt,
        selection: Selection,
    ) -> Option<StatementPlan> {
        let at = set.syntax().text_range();
        let mut explicit = None;
        if let Some(options) = set.options() {
            for entry in options
                .syntax()
                .children()
                .filter_map(ast::OptionEntry::cast)
            {
                let name = entry.name()?;
                if !name.text()?.eq_ignore_ascii_case("id") {
                    self.report(
                        name.syntax().text_range(),
                        "A selection SET accepts only the id option",
                    )
                    .help(
                        "Schedule an upstream variable or table and use its value in the predicate",
                    );
                    return None;
                }
                let expr = entry.expr()?;
                let span = expr.syntax().text_range();
                if explicit.is_some() {
                    self.error(span, "A selection SET can have only one id");
                    return None;
                }
                let Some(id) =
                    literal_string(&expr).filter(|id| !id.is_empty() && !id.contains('.'))
                else {
                    self.error(
                        span,
                        "A selection SET id must be a nonempty string literal without dots",
                    );
                    return None;
                };
                explicit = Some((id, span));
            }
        }
        let (id, span) = match explicit {
            Some((id, span)) => (self.instance_qualified(&id), span),
            None => (
                self.selection_set_ids
                    .by_statement
                    .get(&(self.instance, at))?
                    .clone(),
                at,
            ),
        };
        if self
            .instances
            .iter()
            .any(|i| i.id.eq_ignore_ascii_case(&id))
        {
            self.report(
                span,
                format!("The selection SET id `{id}` also names a component instance"),
            )
            .help("Choose a distinct id so exclude can name the writer unambiguously");
            return None;
        }
        let mut plan = ClausePlan {
            partition: Default::default(),
            selection: selection.name.clone(),
            id: id.clone(),
            guard: None,
            conditions: vec![],
        };
        let mut rhs = unparen(set.expr()?)?;
        if null(&rhs) {
            self.report(
                rhs.syntax().text_range(),
                format!(
                    "SET {} = NULL cannot clear another selection writer",
                    selection.name
                ),
            )
            .help("Use IF(condition, predicate, NULL) in the SET that owns the clause");
            return None;
        }
        if let ast::Expr::CallExpr(call) = &rhs {
            if matches!(call.path()?.names()?.as_slice(), [name] if name.eq_ignore_ascii_case("if"))
            {
                let args = call
                    .arg_list()?
                    .arguments()
                    .map(|a| match a {
                        ast::Argument::Arg(a) if a.amp().is_none() => unparen(a.expr()?),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>();
                let Some([guard, predicate, otherwise]) = args.as_deref() else {
                    self.error(
                        at,
                        "Use IF(guard, predicate, NULL) for a conditional selection",
                    );
                    return None;
                };
                if !null(otherwise) {
                    self.error(
                        otherwise.syntax().text_range(),
                        "The third argument of a selection IF must be NULL",
                    );
                    return None;
                }
                plan.guard = Some(self.selection_operand(guard, true)?);
                rhs = predicate.clone();
            }
        }
        self.conjunct(rhs, &mut plan.conditions)?;
        let mut fields: Vec<String> = Vec::new();

        for c in &mut plan.conditions {
            if let Some(field) = fields.iter().find(|s| s.eq_ignore_ascii_case(&c.field)) {
                c.field.clone_from(field);
            } else {
                fields.push(c.field.clone());
            }
            for operand in &c.operands {
                let ty = input_type(c.test, operand);
                if c.test == ClauseTest::Array
                    && !matches!(
                        operand.schema().field(0).data_type(),
                        DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(_, _)
                    )
                {
                    self.error(c.range, "IN UNNEST requires an array of scalar values");
                    return None;
                }
                if let Some(ty) = crate::library::Ty::of_arrow(ty) {
                    self.interval_key(&ty, c.range, "Selection SET")?;
                }
                if ty.is_nested() {
                    self.error(c.range, "Selection predicates require scalar values");
                    return None;
                }
            }
        }
        if !self
            .owner_ids
            .iter()
            .any(|o| o.call == at && o.instance == self.instance)
        {
            self.owner_ids.push(OwnerId {
                id: id.clone(),
                owner: Owner::Set,
                call: at,
                at: span,
                instance: self.instance,
            });
            self.selection_writes.push(Write {
                selection: selection.name,
                fields: Some(fields),
                id: Some(id),
                statement: self.statement,
                mark: at,
                instance: self.instance,
                writer: Writer::Set,
            });
        }
        Some(StatementPlan::Clause(plan))
    }

    fn selection_operand(&mut self, expr: &ast::Expr, guard: bool) -> Option<LogicalPlan> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "SET");
        self.place(
            at,
            PlaceKind::Variable,
            &scope,
            guard.then(|| crate::types::plain(DataType::Boolean)),
        );
        let mut value = self.expr(expr, scope)?;
        if guard {
            value = self.value_of_type(value, &DataType::Boolean, at, scope)?;
        }
        self.value_plan(value, at)
    }

    fn selection_field_name(&mut self, expr: &ast::Expr) -> Option<(String, TextRange)> {
        let (name, at) = single_name(expr)?;
        if self.row_param(&name).is_some() {
            return Some((name, at));
        }
        if (self.instance.is_none() && self.declared(&name))
            || self.param_arg(&name).is_some()
            || self
                .instance
                .is_some_and(|i| self.instance_variable(i, &name).is_some())
            || self
                .waiting_variables
                .iter()
                .any(|v| v.eq_ignore_ascii_case(&name))
            || self
                .scope_constant(std::slice::from_ref(&name), at)
                .ok()?
                .is_some()
        {
            return None;
        }
        Some((name, at))
    }

    fn field_error(&mut self, expr: &ast::Expr) {
        self.report(
            expr.syntax().text_range(),
            "A selection field must be a single unbound column name",
        )
        .help("Materialize the expression as a named column before testing it");
    }

    fn conjunct(&mut self, expr: ast::Expr, out: &mut Vec<ClauseCondition>) -> Option<()> {
        let expr = unparen(expr)?;
        let range = expr.syntax().text_range();
        let mut push =
            |this: &mut Self, (field, at): (String, TextRange), test, values: Vec<ast::Expr>| {
                if let Some((component, param)) = this.row_param(&field).filter(|(_, p)| !p.column)
                {
                    let help = format!(
                        "Add COLUMN after the type of `{}` in the {} definition",
                        param.name,
                        component.noun()
                    );
                    this.report(
                        at,
                        format!("Selection field `{field}` requires a COLUMN parameter"),
                    )
                    .help(help);
                    return None;
                }
                let operands = values
                    .iter()
                    .map(|e| this.selection_operand(e, false))
                    .collect::<Option<Vec<_>>>()?;
                out.push(ClauseCondition {
                    field,
                    range,
                    test,
                    operands,
                    data_type: None,
                });
                Some(())
            };
        match &expr {
            ast::Expr::BinExpr(bin) => {
                let (lhs, rhs) = (unparen(bin.lhs()?)?, unparen(bin.rhs()?)?);
                let op = bin.operator()?;
                match op {
                    Op::And => {
                        self.conjunct(lhs, out)?;
                        return self.conjunct(rhs, out);
                    }
                    Op::Or => {
                        self.selection_or(range, lhs, rhs);
                        return None;
                    }
                    Op::Eq | Op::Lt | Op::LtEq | Op::Gt | Op::GtEq => {}
                    _ => {
                        self.report(range, "Unsupported operator in a selection predicate")
                            .help("Use =, <, <=, >, >=, BETWEEN, IN or AND");
                        return None;
                    }
                }
                let (field, value, reversed) = match (
                    self.selection_field_name(&lhs),
                    self.selection_field_name(&rhs),
                ) {
                    (Some(field), None) => (field, rhs, false),
                    (None, Some(field)) => (field, lhs, true),
                    (Some(_), Some(_)) => {
                        self.report(range, "Both sides look like selection fields")
                            .help("Declare the bound as a scalar variable or use a literal");
                        return None;
                    }
                    (None, None) => {
                        if let Some((name, at)) = [&lhs, &rhs].into_iter().find_map(single_name) {
                            self.report(at, "A selection comparison needs one field")
                                .help(format!("`{name}` is already bound. Rename the variable or give the column a distinct alias"));
                        } else if let Some(computed) = [&lhs, &rhs].into_iter().find(|e| {
                            matches!(
                                e,
                                ast::Expr::CallExpr(_)
                                    | ast::Expr::BinExpr(_)
                                    | ast::Expr::PathExpr(_)
                            )
                        }) {
                            self.field_error(computed);
                        } else {
                            self.report(range, "A selection comparison needs one field")
                                .help("Use a constant comparison as the guard of IF(guard, predicate, NULL)");
                        }
                        return None;
                    }
                };
                let strict = matches!(op, Op::Lt | Op::Gt);
                let test = if op == Op::Eq {
                    ClauseTest::Members
                } else if matches!(op, Op::Gt | Op::GtEq) != reversed {
                    ClauseTest::Lower { strict }
                } else {
                    ClauseTest::Upper { strict }
                };
                push(self, field, test, vec![value])
            }
            ast::Expr::BetweenExpr(b) if b.not_kw().is_none() => {
                let value = unparen(b.value()?)?;
                let Some(field) = self.selection_field_name(&value) else {
                    self.field_error(&value);
                    return None;
                };
                push(
                    self,
                    field.clone(),
                    ClauseTest::Lower { strict: false },
                    vec![b.low()?],
                )?;
                push(
                    self,
                    field,
                    ClauseTest::Upper { strict: false },
                    vec![b.high()?],
                )
            }
            ast::Expr::InExpr(i) if i.not_kw().is_none() => {
                let value = unparen(i.expr()?)?;
                if matches!(value, ast::Expr::TupleExpr(_) | ast::Expr::StructExpr(_)) {
                    self.report(
                        value.syntax().text_range(),
                        "Selection IN accepts one field, not a tuple",
                    )
                    .help("Materialize a single key column for tuple membership");
                    return None;
                }
                let Some(field) = self.selection_field_name(&value) else {
                    self.field_error(&value);
                    return None;
                };
                match i.in_set()? {
                    ast::InSet::InList(list) => {
                        push(self, field, ClauseTest::Members, list.exprs().collect())
                    }
                    ast::InSet::InUnnest(u) => {
                        push(self, field, ClauseTest::Array, vec![u.expr()?])
                    }
                    _ => {
                        self.report(range, "Selection IN does not support a subquery")
                            .help("Use IN UNNEST with an array of scalar values");
                        None
                    }
                }
            }
            ast::Expr::InExpr(_) | ast::Expr::BetweenExpr(_) => self.negated_selection(range),
            ast::Expr::PrefixExpr(p) if p.operator() == Some(PrefixOp::Not) => {
                self.negated_selection(range)
            }
            ast::Expr::CallExpr(_) => {
                self.report(range, "A function call cannot define a selection predicate")
                    .help("Use functions as scalar bounds or in the guard of IF(guard, predicate, NULL)");
                None
            }
            _ => {
                self.report(range, "SET of a selection requires a supported predicate")
                    .help("Use a field comparison, BETWEEN or IN, combined with AND. Only the outer IF(guard, predicate, NULL) may guard a predicate");
                None
            }
        }
    }

    fn negated_selection(&mut self, range: TextRange) -> Option<()> {
        self.report(range, "A selection SET does not support negated predicates")
            .help("Use a positive comparison or apply NOT when reading the selection");
        None
    }

    // Limit the rewrite to two literal equalities. A rewrite must never change
    // how often a volatile expression runs, or drop a test on another field.
    fn selection_or(&mut self, at: TextRange, lhs: ast::Expr, rhs: ast::Expr) {
        let mut equality = |e| {
            let ast::Expr::BinExpr(b) = e else {
                return None;
            };
            if b.operator()? != Op::Eq {
                return None;
            }
            let (left, right) = (unparen(b.lhs()?)?, unparen(b.rhs()?)?);
            let (name, value) = if matches!(left, ast::Expr::Literal(_)) {
                (right, left)
            } else {
                (left, right)
            };
            self.selection_field_name(&name)?;
            matches!(value, ast::Expr::Literal(_)).then(|| {
                (
                    name.syntax().text().to_string(),
                    value.syntax().text().to_string(),
                )
            })
        };
        let pair = equality(lhs).zip(equality(rhs));
        let report = self.report(at, "A selection predicate cannot combine conditions with OR")
            .help("Use IN for several values of one field, or combine independent writers with union resolution");
        if let Some(((a, x), (b, y))) = pair {
            if a == b {
                report.fix(
                    "Use IN",
                    vec![TextEdit::new(at, format!("{a} IN ({x}, {y})"))],
                );
            }
        }
    }
}
