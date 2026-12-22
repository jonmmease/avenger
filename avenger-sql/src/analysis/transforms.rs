//! The transforms of avenger-datafusion-transforms whose arguments read other scopes than a row:
//! `lump`, whose `weight` reads the rows of each category and whose `keep` reads the categories,
//! and the table function `impute`, of a pipe `CALL` and of `FROM`.
//!
//! A call of `lump` plans as the placeholder window of [`lump::window`], whose type is the lump's
//! struct, and the window node of its projection plans it through
//! [`avenger_datafusion_transforms::plan_windows`].

use avenger_datafusion_transforms::{
    impute::{self, ImputeCall, Named},
    lump::{self, Keep, LumpCall, Nulls},
    table_function::{ArgAt, ArgError},
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    FunctionRole, TextRange,
};
use datafusion::{
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, ScalarValue,
    },
    logical_expr::{utils::find_aggregate_exprs, Expr},
};

use super::{
    expr::Scope,
    model::{CallForm, Definition, EnumValue},
    query::alias_name,
    rows::{Col, Rows},
    Pass,
};
use crate::{
    library::{Need, Over},
    types,
};

/// The arguments of a call: the positional ones, and the named ones with their names in lower
/// case, each with its range.
pub(super) struct Arguments {
    pub(super) positional: Vec<(ast::Expr, TextRange)>,
    pub(super) named: Vec<(String, ast::Expr, TextRange)>,
}

/// The columns that `expr` reads outside its aggregates and its occurrences of `category`.
fn bare_columns(expr: &Expr, category: &Expr) -> Vec<Column> {
    let stripped = expr.clone().transform_down(|e| {
        let found = matches!(e, Expr::AggregateFunction(_)) || e == *category;
        match found {
            true => Ok(Transformed::new(
                Expr::Literal(ScalarValue::Null, None),
                true,
                TreeNodeRecursion::Jump,
            )),
            false => Ok(Transformed::no(e)),
        }
    });
    match stripped {
        Ok(stripped) => stripped.data.column_refs().into_iter().cloned().collect(),
        Err(_) => Vec::new(),
    }
}

impl Pass<'_> {
    /// The arguments of `arguments`, or `None` after an error: the positional arguments come
    /// before the named ones, and `function` takes no `TABLE` argument among them.
    pub(super) fn arguments(
        &mut self,
        arguments: impl Iterator<Item = ast::Argument>,
        function: &str,
    ) -> Option<Arguments> {
        let mut args = Arguments {
            positional: Vec::new(),
            named: Vec::new(),
        };
        let mut ok = true;
        for argument in arguments {
            let at = argument.syntax().text_range();
            match &argument {
                ast::Argument::Arg(arg) => {
                    if !args.named.is_empty() {
                        self.error(at, "A positional argument comes before the named arguments");
                        ok = false;
                    }
                    match arg.expr() {
                        Some(expr) => args.positional.push((expr, at)),
                        None => ok = false,
                    }
                }
                ast::Argument::NamedArg(arg) => {
                    let name = arg.name_ref().and_then(|name| name.text());
                    match (name, arg.expr()) {
                        (Some(name), Some(expr)) => {
                            let name = name.to_ascii_lowercase();
                            if args.named.iter().any(|(seen, ..)| *seen == name) {
                                self.error(
                                    at,
                                    format!("The argument {name} of {function} is given twice"),
                                );
                                ok = false;
                            }
                            args.named.push((name, expr, at));
                        }
                        _ => ok = false,
                    }
                }
                ast::Argument::LambdaArg(arg) => {
                    self.unexpected_lambda(arg);
                    ok = false;
                    continue;
                }
                ast::Argument::TableArg(_) | ast::Argument::NamedTableArg(_) => {
                    self.error(at, format!("{function} takes no TABLE argument here"));
                    ok = false;
                }
            }
        }
        ok.then_some(args)
    }

    /// The string literal `expr`, the argument `name` of `function`, such as a column name.
    fn literal_text(&mut self, expr: &ast::Expr, function: &str, name: &str) -> Option<String> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let planned = self.expr(expr, Scope::constant(&empty, "a constant argument"))?;
        match planned {
            Expr::Literal(ScalarValue::Utf8(Some(value)), _)
            | Expr::Literal(ScalarValue::Utf8View(Some(value)), _)
            | Expr::Literal(ScalarValue::LargeUtf8(Some(value)), _) => Some(value),
            _ => {
                self.error(
                    at,
                    format!("The argument {name} of {function} must be a STRING literal"),
                );
                None
            }
        }
    }

    /// The `STRING` literal or variable `expr`, the argument `name` of `function`.
    fn text_value(
        &mut self,
        expr: &ast::Expr,
        function: &str,
        name: &str,
        scope: Scope,
    ) -> Option<Expr> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let planned = self.expr(expr, Scope::constant(&empty, "a constant argument"))?;
        let text = |ty: &datafusion::arrow::datatypes::DataType| {
            matches!(
                ty,
                datafusion::arrow::datatypes::DataType::Utf8
                    | datafusion::arrow::datatypes::DataType::Utf8View
                    | datafusion::arrow::datatypes::DataType::LargeUtf8
            )
        };
        let ok = match &planned {
            Expr::Literal(value, _) => value.try_as_str().flatten().is_some(),
            planned if crate::library::is_parameter(planned) => {
                self.type_of(planned, scope).is_some_and(|ty| text(&ty))
            }
            _ => false,
        };
        match ok {
            true => Some(planned),
            false => {
                self.error(
                    at,
                    format!(
                        "The argument {name} of {function} must be a STRING literal or variable"
                    ),
                );
                None
            }
        }
    }

    /// A call of `lump`: the lump of each row's category, as a placeholder window.
    /// Records the named arguments of `args` that are string literals and that the parameters of
    /// `function` take as one value of a set, after its call planned.
    fn record_enum_options(&mut self, function: &str, args: &Arguments) {
        let function = self.library.get(function).expect("the function");
        for (name, expr, _) in &args.named {
            if let Some(range) = super::expr::string_literal(expr) {
                if function.takes_one_of(name) {
                    self.model.enum_values.push(EnumValue {
                        range,
                        param: name.clone(),
                    });
                }
            }
        }
    }

    pub(super) fn lump(
        &mut self,
        call: &ast::CallExpr,
        scope: Scope,
        range: TextRange,
    ) -> Option<Expr> {
        if !scope.windows {
            self.error(
                range,
                format!("Analytic function lump not allowed in {}", scope.clause),
            );
            return None;
        }
        let list = call.arg_list();
        if let Some(list) = &list {
            let clauses = list.distinct_kw().is_some()
                || list.star_arg().is_some()
                || list.null_treatment().is_some()
                || list.call_where().is_some()
                || list.order_by().is_some()
                || list.having_clause().is_some()
                || list.call_limit().is_some();
            if clauses {
                self.error(
                    range,
                    "lump takes its category and named arguments, and no other clause",
                );
                return None;
            }
        }
        // In a mark's channel, a lump without `OVER` takes the whole input.
        let over = call.over_clause();
        if over.is_none() && !scope.marked {
            self.error(
                range,
                "Analytic function lump cannot be called without an OVER clause",
            );
            return None;
        }
        let args = self.arguments(list.iter().flat_map(|list| list.arguments()), "lump")?;
        let [(category, _)] = args.positional.as_slice() else {
            self.error(range, "lump takes one positional argument, the category");
            return None;
        };
        let function = self.library.get("lump").expect("lump is in the library");
        for (name, _, at) in &args.named {
            if name == "category" || function.param_named(name).is_none() {
                self.error(*at, format!("lump has no parameter named `{name}`"));
                return None;
            }
        }
        let named = |name: &str| (args.named.iter()).find(|(n, ..)| n == name);

        let at = category.syntax().text_range();
        let category = self.expr(category, scope.arguments())?;
        self.check_key(&category, scope.arguments(), at, "lump")?;
        let partition = match &over {
            Some(over) => {
                self.over(
                    over,
                    "lump",
                    Over::Required {
                        order_by: Need::Forbidden,
                        frame: false,
                    },
                    scope.arguments(),
                )?
                .partition
            }
            None => Vec::new(),
        };
        // The weight: an aggregate of the rows of each category.
        let weight = match named("weight") {
            Some((_, expr, _)) => {
                let at = expr.syntax().text_range();
                let weight_scope = Scope {
                    clause: "the weight of lump",
                    windows: false,
                    ..scope.aggregates()
                };
                let weight = self.expr(expr, weight_scope)?;
                if find_aggregate_exprs([&weight]).is_empty() {
                    self.error(at, "The weight of lump is an aggregate of the rows of each category, such as SUM(tons)");
                    return None;
                }
                if let Some(column) = bare_columns(&weight, &category).first() {
                    self.error(at, format!("The weight of lump reads the rows of each category through aggregates, and {} is not in one", column.name));
                    return None;
                }
                let ty = self.type_of(&weight, scope)?;
                if !ty.is_numeric() && !ty.is_null() {
                    let ty = types::googlesql_name(&ty);
                    self.error(at, format!("The weight of lump is a number; found {ty}"));
                    return None;
                }
                Some(weight)
            }
            None => None,
        };
        // `n` or `keep`.
        let keep = match (named("n"), named("keep")) {
            (Some((_, expr, _)), None) => {
                let at = expr.syntax().text_range();
                let empty = DFSchema::empty();
                match self.expr(expr, Scope::constant(&empty, "the n of lump"))? {
                    n @ Expr::Literal(ScalarValue::Int64(Some(1..)), _) => Keep::First(n),
                    // A variable below 1 keeps no category.
                    n if crate::library::is_parameter(&n)
                        && self.type_of(&n, scope).is_some_and(|ty| ty.is_integer()) =>
                    {
                        Keep::First(n)
                    }
                    _ => {
                        self.error(
                            at,
                            "The n of lump is a positive INT64 literal or an INT64 variable",
                        );
                        return None;
                    }
                }
            }
            (None, Some((_, expr, _))) => {
                let at = expr.syntax().text_range();
                let ranked =
                    lump::ranked(weight.as_ref().unwrap_or(&lump::count_star()), &category);
                let keep_scope = Scope {
                    clause: "the keep of lump",
                    groups: None,
                    ..scope.aggregates().windows()
                };
                let saved = self.categories.replace(ranked);
                let keep = self.expr(expr, keep_scope);
                self.categories = saved;
                let keep = keep?;
                if let Some(column) = bare_columns(&keep, &category).first() {
                    self.error(at, format!("The keep of lump reads the rows of each category through aggregates, such as SUM(tons) > 10, and {} is not in one", column.name));
                    return None;
                }
                let ty = self.type_of(&keep, scope)?;
                if !matches!(
                    ty,
                    datafusion::arrow::datatypes::DataType::Boolean
                        | datafusion::arrow::datatypes::DataType::Null
                ) {
                    let ty = types::googlesql_name(&ty);
                    self.error(
                        at,
                        format!("The keep of lump is a condition, a BOOL; found {ty}"),
                    );
                    return None;
                }
                Keep::Condition(keep)
            }
            _ => {
                self.error(range, "lump takes exactly one of n and keep");
                return None;
            }
        };
        let other = match named("other") {
            Some((_, expr, _)) => self.text_value(expr, "lump", "other", scope)?,
            None => Expr::Literal(ScalarValue::Utf8(Some("Other".to_string())), None),
        };
        let null_category = match named("null_category") {
            Some((_, expr, at)) => {
                let at = *at;
                let mode = self.text_value(expr, "lump", "null_category", scope)?;
                match mode
                    .as_literal()
                    .and_then(|value| value.try_as_str())
                    .flatten()
                {
                    Some(name) if Nulls::parse(name).is_none() => {
                        self.error(at, format!("The null_category of lump is 'keep', 'other' or 'drop'; found '{name}'"));
                        return None;
                    }
                    _ => mode,
                }
            }
            None => Nulls::Keep.expr(),
        };
        let category_type = self.type_of(&category, scope)?;
        let id = self.qualifiers.fresh("lump").table().to_string();
        let expr = lump::window(
            LumpCall {
                category,
                partition,
                weight,
                keep,
                other,
                null_category,
            },
            &id,
        );
        let ty = types::googlesql_name(&category_type);
        self.model.calls.push(CallForm {
            range,
            form: format!(
                "lump({ty}) -> STRUCT<value {ty}, other STRING, weight FLOAT64, category_count INT64>"
            ).into(),
            index: None,
        });
        self.record_enum_options("lump", &args);
        Some(expr)
    }

    /// The pipe `CALL` of `op` over `rows`.
    pub(super) fn pipe_call(&mut self, rows: Rows, op: &ast::PipeCall, range: TextRange) -> Rows {
        let Some(path) = op.path() else {
            return rows.fail();
        };
        let Some(names) = path.names() else {
            return rows.fail();
        };
        let path_range = path.syntax().text_range();
        if let Some(condition) = op.arg_list().and_then(|list| list.call_where()) {
            self.error(
                condition.syntax().text_range(),
                "WHERE modifier is not supported for non-aggregate function calls",
            );
            return rows.fail();
        }
        // A temporary or module table function takes the pipe input as its first argument.
        let Ok(function) = self.scope_function(&names, path_range) else {
            return rows.fail();
        };
        let function = function.filter(|function| function.kind == super::script::Kind::Table);
        if let Some(function) = function {
            let arguments = op
                .arg_list()
                .into_iter()
                .flat_map(|list| list.arguments())
                .collect();
            return self.call_table_function(
                function,
                &path,
                Some(rows),
                arguments,
                op.alias(),
                range,
            );
        }
        if !matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case("impute")) {
            self.hidden_error(
                path_range,
                format!("Table-valued function not found: {}", names.join(".")),
                &names,
                super::script::Item::Function,
            );
            return rows.fail();
        }
        let alias = alias_name(op.alias());
        let arguments = op.arg_list().into_iter().flat_map(|list| list.arguments());
        self.impute(rows, arguments, alias, path_range, range)
    }

    /// `FROM impute(TABLE t, ...)`, whose first argument is its input, a table or a query.
    pub(super) fn impute_source(&mut self, source: &ast::TvfSource, path_range: TextRange) -> Rows {
        let range = source.syntax().text_range();
        let mut arguments = source
            .arg_list()
            .into_iter()
            .flat_map(|list| list.arguments());
        let input = match arguments.next() {
            Some(ast::Argument::TableArg(arg)) => match arg.path().and_then(|path| path.names()) {
                Some(names) => self.table_rows(&names, arg.syntax().text_range()),
                None => return Rows::failed(Vec::new(), Vec::new()),
            },
            Some(ast::Argument::Arg(arg)) => match arg.expr() {
                Some(ast::Expr::SubqueryExpr(subquery)) => {
                    match subquery.paren_query().and_then(|paren| paren.query()) {
                        Some(query) => {
                            let inner = self.query(&query);
                            self.close(inner, None, false, range)
                        }
                        None => return Rows::failed(Vec::new(), Vec::new()),
                    }
                }
                _ => {
                    self.error(arg.syntax().text_range(), "The first argument of impute in FROM is its input, as TABLE name or a query in parentheses");
                    return Rows::failed(Vec::new(), Vec::new());
                }
            },
            _ => {
                self.error(range, "The first argument of impute in FROM is its input, as TABLE name or a query in parentheses");
                return Rows::failed(Vec::new(), Vec::new());
            }
        };
        if let Some(at) = self.reference(&input) {
            self.error(at, super::recursive::CALL);
            return input.fail();
        }
        let alias = alias_name(source.alias()).or_else(|| Some(("impute".to_string(), path_range)));
        self.impute(input, arguments, alias, path_range, range)
    }

    /// The rows of `impute` over `rows`, of the arguments after the input, with the range
    /// variable of `alias`. The arguments name the visible columns of `rows`, as a table.
    fn impute(
        &mut self,
        rows: Rows,
        arguments: impl Iterator<Item = ast::Argument>,
        alias: Option<(String, TextRange)>,
        path_range: TextRange,
        range: TextRange,
    ) -> Rows {
        self.use_name(
            path_range,
            Definition::Function {
                name: "impute".to_string(),
                role: FunctionRole::Transform,
                definition: None,
                description: None,
                mark_window: None,
                mark_title: None,
                item: None,
            },
        );
        let Some(args) = self.arguments(arguments, "impute") else {
            return rows.fail();
        };
        // The input is a table of the visible columns, which the arguments name.
        let rows = self.close(rows, None, false, range);
        let Some(plan) = rows.plan.clone() else {
            return rows.fail();
        };
        if args.positional.len() != 3 {
            self.error(range, format!("impute takes 3 positional arguments, the key, the group columns and the column to impute; found {}", args.positional.len()));
            return rows.fail();
        }
        let scope = Scope::of(&rows, "an argument of impute");
        // The ranges of the arguments and of the elements of their arrays, for the errors of
        // `impute::plan`.
        let elements = |expr: &ast::Expr| -> Option<Vec<ast::Expr>> {
            match expr {
                ast::Expr::ArrayExpr(array) => Some(array.exprs().collect()),
                _ => None,
            }
        };
        let ranges = |expr: &ast::Expr| -> Vec<TextRange> {
            (elements(expr).unwrap_or_default().iter())
                .map(|element| element.syntax().text_range())
                .collect()
        };
        let column_of =
            |pass: &mut Self, expr: &ast::Expr, what: &str, key: bool| -> Option<Column> {
                let planned = pass.expr(expr, scope)?;
                if key {
                    pass.check_key(&planned, scope, expr.syntax().text_range(), "impute")?;
                }
                match planned {
                    Expr::Column(column) => Some(column),
                    _ => {
                        pass.error(
                            expr.syntax().text_range(),
                            format!("The {what} of impute is a column of its input"),
                        );
                        None
                    }
                }
            };
        let key = column_of(self, &args.positional[0].0, "key", true);
        let groups_expr = &args.positional[1].0;
        let groups = match elements(groups_expr) {
            Some(exprs) => (exprs.iter())
                .map(|expr| column_of(self, expr, "group column", true))
                .collect::<Option<Vec<_>>>(),
            None => {
                self.error(
                    groups_expr.syntax().text_range(),
                    "The group columns of impute are an array of columns, such as [region]",
                );
                None
            }
        };
        let value = column_of(self, &args.positional[2].0, "column to impute", false);
        let mut named = Vec::new();
        let mut flag = None;
        let mut ok = true;
        for (name, expr, at) in &args.named {
            let arg = match name.as_str() {
                "flag" => self.literal_text(expr, "impute", "flag").map(Named::Name),
                "partition_by" => match elements(expr) {
                    Some(exprs) => (exprs.iter())
                        .map(|expr| column_of(self, expr, "partition column", true))
                        .collect::<Option<Vec<_>>>()
                        .map(Named::Columns),
                    None => column_of(self, expr, "partition column", true)
                        .map(|column| Named::Columns(vec![column])),
                },
                "frame" | "keys" | "extra_keys" if elements(expr).is_some() => {
                    let empty = DFSchema::empty();
                    let constant = Scope::constant(&empty, "a constant argument");
                    (elements(expr).unwrap_or_default().iter())
                        .map(|element| self.expr(element, constant))
                        .collect::<Option<Vec<_>>>()
                        .map(Named::List)
                }
                _ => {
                    let empty = DFSchema::empty();
                    self.expr(expr, Scope::constant(&empty, "a constant argument"))
                        .map(Named::Value)
                }
            };
            match arg {
                Some(arg) => {
                    if let Named::Name(name) = &arg {
                        flag = Some((name.clone(), *at));
                    }
                    named.push((name.clone(), arg));
                }
                None => ok = false,
            }
        }
        let (Some(key), Some(groups), Some(value), true) = (key, groups, value, ok) else {
            return rows.fail();
        };
        let call = ImputeCall {
            key,
            groups,
            value,
            named,
        };
        let planned = match impute::plan(plan, call) {
            Ok(planned) => planned,
            Err(ArgError { at, message }) => {
                let positional = |i: usize| &args.positional[i].0;
                let at = match at {
                    ArgAt::Call => range,
                    ArgAt::Positional(i) => args.positional[i].1,
                    ArgAt::Element(i, j) => ranges(positional(i))
                        .get(j)
                        .copied()
                        .unwrap_or(args.positional[i].1),
                    ArgAt::Named(i) => args.named[i].2,
                    ArgAt::NamedElement(i, j) => ranges(&args.named[i].1)
                        .get(j)
                        .copied()
                        .unwrap_or(args.named[i].2),
                };
                self.error(at, message);
                return rows.fail();
            }
        };
        let mut columns = rows.columns.clone();
        if let Some((flag, at)) = flag {
            columns.push(Col {
                origins: Vec::new(),
                name: flag.clone(),
                column: Column::from_name(flag),
                definition: Some(at),
                description: None,
                record: None,
                open_bound: None,
            });
        }
        self.record_enum_options("impute", &args);
        let imputed = Rows::new(planned, columns, Vec::new());
        self.close(imputed, alias, false, range)
    }
}
