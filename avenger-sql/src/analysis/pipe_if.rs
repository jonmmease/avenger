//! Analysis-time choice of a single subpipeline.

use super::{expr::Scope, rows::Rows, Pass};
use avenger_sql_syntax::{
    ast::{self, AstNode, BinaryOp, LiteralKind, PrefixOp},
    TextEdit, TextRange,
};
use datafusion::{
    arrow::{
        array::{RecordBatch, RecordBatchOptions},
        datatypes::DataType,
    },
    common::{tree_node::TreeNode, DFSchema, ScalarValue},
    logical_expr::{
        execution_props::ExecutionProps, physical_planning_context::PhysicalPlanningContext, Expr,
    },
    physical_expr::create_physical_expr,
};

/// Offer a local fix for the condition that triggered the diagnostic.
fn case_edits(op: &ast::PipeIf) -> Option<Vec<TextEdit>> {
    let mut edits = vec![TextEdit::new(op.if_kw()?.text_range(), "CASE WHEN")];
    op.condition()?;
    op.then_kw()?;
    let mut last = op.subpipeline()?.r_paren()?;
    for arm in op.if_else_ifs() {
        arm.condition()?;
        arm.then_kw()?;
        last = arm.subpipeline()?.r_paren()?;
        edits.push(TextEdit::new(arm.elseif_kw()?.text_range(), "WHEN"));
    }
    if let Some(arm) = op.if_else() {
        last = arm.subpipeline()?.r_paren()?;
    }
    edits.push(TextEdit::new(
        TextRange::empty(last.text_range().end()),
        " END",
    ));
    Some(edits)
}

/// A folded expression can lose evidence of a runtime call. Track the original argument too.
#[derive(Clone, Copy, Debug)]
pub(super) enum Origin {
    Static,
    Formal,
    Runtime(Option<TextRange>),
}

impl Origin {
    fn argument(self, at: TextRange) -> Self {
        match self {
            Self::Runtime(None) => Self::Runtime(Some(at)),
            other => other,
        }
    }
}

fn supported(ty: &DataType) -> bool {
    matches!(
        ty,
        DataType::Null
            | DataType::Boolean
            | DataType::Int64
            | DataType::Float64
            | DataType::Utf8
            | DataType::Utf8View
            | DataType::LargeUtf8
    )
}

fn closed(expr: &Expr) -> bool {
    !expr
        .exists(|part| {
            Ok(match part {
                Expr::Literal(value, _) => !supported(&value.data_type()),
                Expr::Cast(c) => !supported(c.field.data_type()),
                Expr::TryCast(c) => !supported(c.field.data_type()),
                Expr::Alias(_)
                | Expr::BinaryExpr(_)
                | Expr::Not(_)
                | Expr::Negative(_)
                | Expr::IsNull(_)
                | Expr::IsNotNull(_)
                | Expr::ScalarFunction(_)
                | Expr::Case(_) => false,
                _ => true,
            })
        })
        .unwrap_or(true)
}

/// Only expressions from the syntax allowlist reach the scalar kernels.
fn evaluate(expr: &Expr) -> datafusion::common::Result<bool> {
    let empty = DFSchema::empty();
    let physical = create_physical_expr(
        expr,
        &empty,
        &ExecutionProps::new(),
        &PhysicalPlanningContext::default(),
    )?;
    let options = RecordBatchOptions::new().with_row_count(Some(1));
    let row = RecordBatch::try_new_with_options(empty.inner().clone(), vec![], &options)?;
    let result = physical.evaluate(&row)?.into_array(1)?;
    Ok(matches!(
        ScalarValue::try_from_array(&result, 0)?,
        ScalarValue::Boolean(Some(true))
    ))
}

impl Pass<'_> {
    pub(super) fn argument_origin(&mut self, expr: &ast::Expr, at: TextRange) -> Origin {
        if !self.conditional_bodies {
            return Origin::Runtime(None);
        }
        let origin = self.origin(expr);
        // Only a span in the outer document can replace the outer call's range.
        if self.inline_depth == 0 {
            origin.argument(at)
        } else {
            origin
        }
    }

    pub(super) fn origin(&mut self, expr: &ast::Expr) -> Origin {
        let mut result = Origin::Static;
        for child in expr.syntax().descendants().filter_map(ast::Expr::cast) {
            let allowed = match child {
                ast::Expr::Literal(lit) => !matches!(lit.kind(), Some(LiteralKind::Bytes) | None),
                ast::Expr::ParenExpr(_) => true,
                ast::Expr::PrefixExpr(p) => matches!(
                    p.operator(),
                    Some(PrefixOp::Plus | PrefixOp::Neg | PrefixOp::Not)
                ),
                ast::Expr::BinExpr(b) => matches!(
                    b.operator(),
                    Some(
                        BinaryOp::And
                            | BinaryOp::Or
                            | BinaryOp::Eq
                            | BinaryOp::NotEq
                            | BinaryOp::Lt
                            | BinaryOp::Gt
                            | BinaryOp::LtEq
                            | BinaryOp::GtEq
                            | BinaryOp::Add
                            | BinaryOp::Sub
                            | BinaryOp::Mul
                            | BinaryOp::Div
                    )
                ),
                ast::Expr::TypeTestExpr(test) => {
                    super::generic::test_name(&test).is_some_and(|name| {
                        self.type_args.contains(&name)
                            && !self.has_local(&name)
                            && self.param_arg(&name).is_none()
                            && self.table_columns.lookup(&name).is_none()
                            && !(self.bodies == 0
                                && self
                                    .variables
                                    .iter()
                                    .any(|v| v.name.eq_ignore_ascii_case(&name)))
                    })
                }
                ast::Expr::IsExpr(i) => i.null_kw().is_some(),
                ast::Expr::CastExpr(c) => {
                    c.format_clause().is_none()
                        && c.ty()
                            .and_then(|t| self.type_args.resolve(&self.aliases, &t).ok())
                            .is_some_and(|ty| supported(&ty.arrow()))
                }
                ast::Expr::PathExpr(path) => {
                    if path
                        .syntax()
                        .parent()
                        .is_some_and(|n| ast::TypeTestExpr::can_cast(n.kind()))
                    {
                        continue;
                    }

                    if path
                        .syntax()
                        .parent()
                        .and_then(ast::IsExpr::cast)
                        .is_some_and(|is| {
                            self.table_columns.presence(&is).is_some()
                                || self.measure_param_presence(&is, None).is_some()
                                || self.row_param_presence(&is).is_some()
                        })
                    {
                        continue;
                    }
                    let Some(names) = path.path().and_then(|p| p.names()) else {
                        return Origin::Runtime(None);
                    };
                    if let [name] = &names[..] {
                        if self.param_arg(name).is_some() {
                            match self
                                .static_args
                                .iter()
                                .find(|(p, _)| p.eq_ignore_ascii_case(name))
                                .map(|(_, o)| *o)
                            {
                                Some(Origin::Static) => (),
                                Some(Origin::Formal) => result = Origin::Formal,
                                other => return other.unwrap_or(Origin::Runtime(None)),
                            }
                            continue;
                        }
                        if self.module_context.is_empty()
                            && self
                                .variables
                                .iter()
                                .any(|v| v.name.eq_ignore_ascii_case(name))
                        {
                            return Origin::Runtime(None);
                        }
                    }
                    let at = path.syntax().text_range();
                    self.resolve_constant(&names, at)
                        && matches!(self.scope_constant(&names, at),Ok(Some(c)) if c.eligible)
                }
                _ => false,
            };
            if !allowed {
                return Origin::Runtime(None);
            }
        }
        result
    }

    pub(super) fn choice(&mut self, op: &ast::PipeIf) -> Option<Option<ast::Subpipeline>> {
        let arms = std::iter::once((op.condition(), op.subpipeline()))
            .chain(op.if_else_ifs().map(|a| (a.condition(), a.subpipeline())));
        let empty = DFSchema::empty();
        let mut predicates = Vec::new();
        let mut defer = false;
        for (condition, branch) in arms {
            let condition = condition?;
            let at = condition.syntax().text_range();
            let origin = self.origin(&condition);
            let scope = Scope::constant(&empty, "Pipe IF condition");
            let value = match origin {
                Origin::Runtime(_) => {
                    // Origin probes also run for arguments outside guards. Only a
                    // reached guard should emit a bad cast target diagnostic.
                    for cast in condition
                        .syntax()
                        .descendants()
                        .filter_map(ast::CastExpr::cast)
                    {
                        self.cast_target(&cast.ty()?)?;
                    }
                    None
                }
                _ => Some(self.condition(&condition, scope, "Pipe IF condition")?),
            };
            if matches!(origin, Origin::Formal) {
                defer = true;
                continue;
            }
            let Some(value) = value.filter(closed) else {
                let label = condition.syntax().text();
                let message = format!("Pipe IF requires a constant condition. Use pipe CASE for runtime values in `{label}`");
                if let Origin::Runtime(Some(argument)) = origin {
                    self.guard_errors.push((self.diagnostics.len(), argument));
                }
                let diagnostic = self.report(at, message);
                if let Some(edits) = case_edits(op) {
                    diagnostic.fix("Convert pipe IF to CASE", edits);
                }
                return None;
            };
            predicates.push((value, at, branch?));
        }
        if defer {
            self.deferred.get_or_insert(self.diagnostics.len());
            return None;
        }
        for (predicate, at, branch) in predicates {
            match evaluate(&predicate) {
                Ok(true) => return Some(Some(branch)),
                Ok(false) => (),
                Err(e) => {
                    self.error(at, format!("Cannot evaluate pipe IF condition: {e}"));
                    return None;
                }
            }
        }
        Some(op.if_else().and_then(|arm| arm.subpipeline()))
    }

    pub(super) fn record_active_arm(&mut self, branch: &ast::Subpipeline) {
        self.active_arms.push((
            instance_path(&self.instances, self.instance),
            branch.clone(),
        ));
    }

    pub(super) fn pipe_if(&mut self, rows: Rows, op: &ast::PipeIf, _range: TextRange) -> Rows {
        let Some(selected) = self.choice(op) else {
            return rows.fail();
        };
        let Some(branch) = selected else { return rows };
        self.record_active_arm(&branch);
        let count = self.with_names.len();
        let result = self.operators(rows, branch.pipe_operators());
        self.with_names.truncate(count);
        result
    }
}

pub(super) fn has_conditional_body(root: &avenger_sql_syntax::SyntaxNode) -> bool {
    root.descendants().any(|n| {
        ast::PipeIf::can_cast(n.kind())
            && n.ancestors().any(|parent| {
                ast::CreateFunctionStmt::can_cast(parent.kind())
                    || ast::CreateComponentStmt::can_cast(parent.kind())
            })
    })
}

use avenger_sql_syntax::{SyntaxKind, SyntaxNode};

pub(super) fn in_branch(node: &SyntaxNode) -> bool {
    node.ancestors()
        .filter_map(ast::Subpipeline::cast)
        .any(|arm| owner(&arm).is_some())
}

fn owner(arm: &ast::Subpipeline) -> Option<ast::PipeIf> {
    let parent = arm.syntax().parent()?;
    match parent.kind() {
        SyntaxKind::IF_ELSE | SyntaxKind::IF_ELSE_IF => ast::PipeIf::cast(parent.parent()?),
        _ => ast::PipeIf::cast(parent),
    }
}

// An instance index and an autogenerated id can both change when another
// branch opens. The chain of qualified call sites is stable across rounds.
type Path = Vec<(Vec<String>, TextRange)>;
pub(super) type Reached = (Path, ast::Subpipeline);

fn instance_path(instances: &[super::component::Instance], instance: Option<usize>) -> Path {
    std::iter::successors(instance, |i| instances[*i].parent)
        .map(|i| (instances[i].path.clone(), instances[i].range()))
        .collect()
}

/// Early scans run before argument binding. A discovery round records the arms
/// reached by real calls. Module parsing can produce a fresh root in each round.
#[derive(Clone, Default)]
pub(super) struct Active {
    arms: Vec<Reached>,
}

impl Active {
    fn includes(&self, path: Option<&Path>, candidate: &ast::Subpipeline) -> bool {
        self.arms.iter().any(|(owner, known)| {
            if path.is_some_and(|p| p != owner) {
                return false;
            }

            known == candidate
                || (known.syntax().text_range() == candidate.syntax().text_range()
                    && known.syntax().ancestors().last().unwrap().green()
                        == candidate.syntax().ancestors().last().unwrap().green())
        })
    }

    pub(super) fn discover(&mut self, reached: &[Reached]) -> bool {
        let mut again = false;
        for arm in reached {
            if !self.includes(Some(&arm.0), &arm.1) {
                self.arms.push(arm.clone());
                again = true;
            }
        }
        again
    }

    // Only document-wide scans (such as finding stray target markers)
    // should use the union of arms reached by different instances.
    pub(super) fn scoped(
        &self,
        instances: &[super::component::Instance],
        instance: Option<usize>,
    ) -> Self {
        if self.arms.is_empty() {
            return Self::default();
        }
        let path = instance_path(instances, instance);
        Self {
            arms: self
                .arms
                .iter()
                .filter(|(p, _)| *p == path)
                .cloned()
                .collect(),
        }
    }

    pub(super) fn contains(&self, node: &SyntaxNode) -> bool {
        node.ancestors()
            .filter_map(ast::Subpipeline::cast)
            .all(|arm| owner(&arm).is_none() || self.includes(None, &arm))
    }
}

impl Pass<'_> {
    /// Recursive reads depend on the bindings of this invocation, even inside
    /// a function whose other calls select a different arm.
    pub(super) fn selected(&self, root: &SyntaxNode, node: &SyntaxNode) -> bool {
        node.ancestors()
            .take_while(|n| n != root)
            .filter_map(ast::Subpipeline::cast)
            .all(|arm| {
                let Some(op) = owner(&arm) else { return true };
                self.clone().choice(&op).flatten().as_ref() == Some(&arm)
            })
    }
}
