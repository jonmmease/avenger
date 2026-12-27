//! Resolve column roles against the visible schema of a particular table argument.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SelectorDefault {
    Column(String),
    Columns(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Selector {
    pub source: usize,
    pub many: bool,
    pub ty: Option<Ty>,
    pub default: Option<SelectorDefault>,
}

#[derive(Clone, Debug)]
pub(super) struct ReturnTable {
    star: Option<(usize, Vec<usize>, TextRange)>,
    fields: Vec<(FieldName, Ty, TextRange)>,
}

#[derive(Clone, Debug)]
enum FieldName {
    Fixed(String),
    Parameter(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct Selected {
    pub index: usize,
    pub ty: Option<Ty>,
    pub name: String,
}

#[derive(Clone, Debug)]
pub(crate) enum GroupColumnSource {
    /// Captured as a hygienic hidden column (`__cols_{param_idx}_{i}`) on `GROUP ROWS`.
    Hidden(String),
    /// Direct column expression when an aggregate function body does not read `GROUP ROWS`.
    Direct(Expr),
}

#[derive(Clone, Debug)]
pub(crate) struct GroupSelected {
    pub source: GroupColumnSource,
    /// Original caller column name (preserved across forwarding and pipe operators).
    pub name: String,
    /// Declared element type from `COLUMNS<T>` (or `None` for untyped `COLUMNS`).
    pub ty: Option<Ty>,
    /// Caller's `Record` index carrying `OPTIONS (title = '...')`.
    pub record: Option<usize>,
    /// Caller's open-struct bound if any.
    pub open_bound: Option<Ty>,
    /// Actual caller column type observed at the call site (for post-inference checking).
    pub actual_ty: Option<Ty>,
    /// Unique origin `(scope_id, param_index, field_index)` for tracking across `SELECT`/`EXTEND`.
    pub origin: (usize, usize, usize),
}

#[derive(Clone, Debug)]
pub(crate) enum Binding {
    Columns {
        source: usize,
        many: bool,
        fields: Vec<Selected>,
    },
    GroupColumns {
        fields: Vec<GroupSelected>,
    },
    Name(Option<String>),
}

#[derive(Clone, Debug)]
pub(crate) struct SelectedItem {
    pub name: String,
    pub expr: Expr,
    pub record: Option<usize>,
    pub origin: Option<super::super::rows::InputColumn>,
    pub open_bound: Option<Ty>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Columns(pub Vec<(usize, String, Binding)>);

impl Columns {
    fn get(&self, index: usize) -> Option<&Binding> {
        self.0.iter().find(|b| b.0 == index).map(|b| &b.2)
    }

    fn name(&self, index: usize) -> Option<&str> {
        match self.get(index)? {
            Binding::Columns { fields, .. } => Some(&fields.first()?.name),
            Binding::GroupColumns { fields } => Some(&fields.first()?.name),
            Binding::Name(name) => name.as_deref(),
        }
    }
}

impl Param {
    pub(super) fn optional(&self) -> bool {
        self.default.is_some()
            || self.measure_default.is_some()
            || matches!(
                &self.ty,
                ParamTy::Selector(Selector {
                    default: Some(_),
                    ..
                }) | ParamTy::GroupColumns {
                    default: Some(_),
                    ..
                } | ParamTy::OutputName(Some(_))
            )
    }
}

fn open_bound_child<'a>(ty: &'a Ty, field: &str) -> Option<&'a Ty> {
    match ty {
        Ty::OpenStruct(fields) | Ty::Struct(fields) => fields
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(field))
            .map(|(_, t)| t),
        _ => None,
    }
}

fn identifier(expr: &ast::Expr) -> Option<String> {
    let ast::Expr::PathExpr(path) = expr else {
        return None;
    };
    let names = path.path()?.names()?;
    (names.len() == 1).then(|| names[0].clone())
}

impl Pass<'_> {
    pub(super) fn output_name(
        &mut self,
        expr: &ast::Expr,
        nullable: bool,
    ) -> Option<Option<String>> {
        if let ast::Expr::Literal(literal) = expr {
            if nullable && literal.kind() == Some(ast::LiteralKind::Null) {
                return Some(None);
            }
            if literal.kind() == Some(ast::LiteralKind::String) {
                if let Some(value) = literal.string_value().filter(|s| !s.is_empty()) {
                    return Some(Some(value));
                }
            }
        }
        if let Some(name) = identifier(expr).filter(|s| !s.is_empty()) {
            return Some(Some(name));
        }
        self.error(
            expr.range(),
            "COLUMN NAME requires an identifier or a nonempty string literal",
        );
        None
    }

    pub(crate) fn parse_columns_default(&mut self, expr: &ast::Expr) -> Option<Vec<String>> {
        let ast::Expr::ArrayExpr(a) = expr else {
            self.error(
                expr.range(),
                "COLUMNS default must be a bracketed list of column names, such as DEFAULT []",
            );
            return None;
        };
        if a.array_kw().is_some() {
            self.error(
                expr.range(),
                "COLUMNS default must be a bracketed list of column names, such as DEFAULT []",
            );
            return None;
        }
        let mut names = Vec::new();
        for item in a.exprs() {
            let Some(col) = identifier(&item) else {
                self.error(
                    item.range(),
                    "COLUMNS default requires unqualified column names",
                );
                return None;
            };
            if names.iter().any(|n: &String| n.eq_ignore_ascii_case(&col)) {
                self.error(
                    item.range(),
                    format!("Duplicate default column {col} in COLUMNS"),
                );
                return None;
            }
            names.push(col);
        }
        Some(names)
    }

    pub(super) fn selector_type(
        &mut self,
        list: &ast::ParamList,
        parameter: &ast::Parameter,
        selector: &ast::SelectorType,
        generics: &mut Generics,
    ) -> Option<ParamTy> {
        let table = selector.name_ref()?;
        let name = table.text()?;
        let Some(source) = list.parameters().position(|p| {
            p.name()
                .and_then(|n| n.text())
                .is_some_and(|n| n.eq_ignore_ascii_case(&name))
                && matches!(p.param_type(), Some(ast::ParamType::AnyTable(_)))
        }) else {
            self.error(table.range(), format!("{name} must name a table parameter"));
            return None;
        };
        let many = selector.columns_kw().is_some();
        let ty = if let Some(ty) = selector.ty() {
            Some(generics.open_pattern(self, &ty)?)
        } else {
            None
        };
        let default = if let Some(expr) = parameter.expr() {
            if many {
                Some(SelectorDefault::Columns(self.parse_columns_default(&expr)?))
            } else {
                let Some(col) = identifier(&expr) else {
                    self.error(
                        expr.range(),
                        "COLUMN default must be an unqualified column name",
                    );
                    return None;
                };
                Some(SelectorDefault::Column(col))
            }
        } else {
            None
        };
        Some(ParamTy::Selector(Selector {
            source,
            many,
            ty,
            default,
        }))
    }

    fn formal(&mut self, params: &[Param], id: ast::NameRef) -> Option<usize> {
        let name = id.text()?;
        let index = params
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(&name));
        if index.is_none() {
            self.error(
                id.range(),
                format!("Unknown parameter {name} in RETURNS TABLE"),
            );
        }
        index
    }

    pub(super) fn return_table(
        &mut self,
        params: &[Param],
        table: ast::TableType,
        generics: &mut Generics,
    ) -> Option<ReturnTable> {
        let star = if let Some(star) = table.return_star() {
            let source = self.formal(params, star.name_ref()?)?;
            if !matches!(params[source].ty, ParamTy::Table) {
                self.error(star.range(), "A return star requires a table parameter");
                return None;
            }
            let mut except = Vec::new();
            for id in star.name_list().iter().flat_map(|list| list.name_refs()) {
                let index = self.formal(params, id.clone())?;
                if !matches!(&params[index].ty,ParamTy::Selector(s) if s.source==source)
                    || except.contains(&index)
                {
                    self.error(
                        id.range(),
                        "EXCEPT requires distinct selectors of the returned table",
                    );
                    return None;
                }
                except.push(index);
            }
            Some((source, except, star.range()))
        } else {
            None
        };
        let mut fields = Vec::new();
        for field in table.struct_fields() {
            let name = if let Some(alias) = field.column_alias() {
                let index = self.formal(params, alias.name_ref()?)?;
                if !matches!(
                    params[index].ty,
                    ParamTy::Selector(Selector { many: false, .. }) | ParamTy::OutputName(_)
                ) {
                    self.error(
                        alias.range(),
                        "COLUMN requires a single column or an output name",
                    );
                    return None;
                }
                FieldName::Parameter(index)
            } else {
                let name = field.name()?.text()?;
                if fields.iter().any(
                    |(n, _, _)| matches!(n,FieldName::Fixed(s) if s.eq_ignore_ascii_case(&name)),
                ) {
                    self.error(
                        field.range(),
                        format!("Duplicate column {name} in RETURNS TABLE"),
                    );
                    return None;
                }
                FieldName::Fixed(name)
            };
            fields.push((name, generics.pattern(self, &field.ty()?)?, field.range()));
        }
        Some(ReturnTable { star, fields })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn select_fields(
        &mut self,
        selector: &Selector,
        param_name: &str,
        table_name: &str,
        rows: &Rows,
        evidence: &mut Evidence,
        generics: &Generics,
        arg: Option<&ast::Expr>,
        call_at: TextRange,
    ) -> Option<Binding> {
        let members = match arg {
            Some(ast::Expr::ArrayExpr(a)) if selector.many && a.array_kw().is_none() => {
                a.exprs().collect()
            }
            Some(e) => vec![e.clone()],
            None => Vec::new(),
        };
        if let Some(expr) = arg.filter(|_| self.inline_depth == 0 && self.module_context.is_empty())
        {
            let choices = rows
                .columns
                .iter()
                .filter(|col| {
                    !col.selector_only()
                        && !col.name.is_empty()
                        && rows.columns.iter().filter(|c| c.named(&col.name)).count() == 1
                        && selector.ty.as_ref().is_none_or(|want| {
                            rows.sql_type(col)
                                .is_some_and(|found| generics.accepts_selector(want, &found))
                        })
                })
                .map(|c| {
                    let selected = members
                        .iter()
                        .find(|e| identifier(e).is_some_and(|n| n.eq_ignore_ascii_case(&c.name)))
                        .map(|e| e.range());
                    (Self::column_info(c, &rows.vars, rows.schema()), selected)
                })
                .collect();
            self.model.selector_scopes.push((expr.range(), choices));
        }
        // Nested calls can forward a selector. Resolving its caller spelling here
        // would let a literal argument capture an unrelated input field.
        let mut requested = Vec::new();
        let defaulted = arg.is_none();
        if defaulted {
            match &selector.default {
                Some(SelectorDefault::Column(name)) => {
                    requested.push((call_at, name.clone(), None, None));
                }
                Some(SelectorDefault::Columns(names)) => {
                    for name in names {
                        requested.push((call_at, name.clone(), None, None));
                    }
                }
                None => {}
            }
        }
        for member in members {
            let at = member.range();
            if let Some((
                Binding::Columns {
                    source,
                    many,
                    fields,
                },
                expected,
            )) = self.table_columns.read(&member)
            {
                if expected.is_some_and(|m| m != *many) || *many && !selector.many {
                    self.error(at, "Incompatible column selector cardinality");
                    return None;
                }
                for field in fields {
                    requested.push((
                        at,
                        field.name.clone(),
                        Some((self.bodies, *source, field.index)),
                        field.ty.clone(),
                    ));
                }
            } else if let Some(name) = identifier(&member) {
                requested.push((at, name, None, None));
            } else {
                self.error(at, "A selector requires an unqualified column name");
                return None;
            }
        }
        let mut fields = Vec::new();
        for (at, name, origin, forwarded) in requested {
            let mut matches = rows
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| match origin {
                    Some(id) => c.has_input(id),
                    None => c.named(&name),
                });
            let Some((index, col)) = matches.next() else {
                if defaulted {
                    let available: Vec<&str> = rows
                        .columns
                        .iter()
                        .filter(|c| !c.selector_only() && !c.name.is_empty())
                        .map(|c| c.name.as_str())
                        .collect();
                    let list = if available.is_empty() {
                        String::new()
                    } else {
                        format!(" (available columns: {})", available.join(", "))
                    };
                    self.error(
                        at,
                        format!(
                            "Default column {name} for selector {param_name} was not found in {table_name}{list}. Pass {param_name} => <column> explicitly"
                        ),
                    );
                } else {
                    self.error(at, format!("Unknown input column {name}"));
                }
                return None;
            };
            if matches.next().is_some() || fields.iter().any(|f: &Selected| f.index == index) {
                self.error(at, format!("Ambiguous or repeated input column {name}"));
                return None;
            }
            if !defaulted {
                let info = Self::column_info(col, &rows.vars, rows.schema());
                self.use_name(at, Definition::Column(info));
            }
            if let Some(want) = &selector.ty {
                let Some(found) = forwarded.clone().or_else(|| rows.sql_type(col)) else {
                    self.error(at, format!("Unsupported selector type for column {name}"));
                    return None;
                };
                if generic::symbolic(want) {
                    evidence.observe(self, want, &found, None, true, at)?;
                } else if coercion(&found, false, want).is_none() {
                    self.error(at, format!("Column {name} requires {want}, found {found}"));
                    return None;
                }
            }
            fields.push(Selected {
                ty: selector.ty.clone().or(forwarded),
                index,
                name: col.name.clone(),
            });
        }
        Some(Binding::Columns {
            source: selector.source,
            many: selector.many,
            fields,
        })
    }

    pub(super) fn specialize_table(
        &mut self,
        function: &mut TempFunction,
        columns: &mut Columns,
        tables: &[WithName],
        types: &generic::Types,
        at: TextRange,
    ) -> Option<()> {
        // Even an omitted COLUMNS selector must have a legal type after binding.
        for param in &function.params {
            if let ParamTy::Selector(Selector { ty: Some(t), .. }) = &param.ty {
                generic::concrete(self, t, types, at)?;
            }
        }
        if let Some(result) = &mut function.table_result {
            for (_, t, _) in &mut result.fields {
                *t = generic::concrete(self, t, types, at)?;
            }
        }
        for (_, _, binding) in &mut columns.0 {
            let Binding::Columns { source, fields, .. } = binding else {
                continue;
            };
            let table = tables
                .iter()
                .find(|t| t.name == function.params[*source].name)?;
            for field in fields {
                let Some(pattern) = &field.ty else { continue };
                if !generic::symbolic(pattern) {
                    continue;
                }
                let target = generic::concrete(self, pattern, types, at)?;
                let found = table.rows.sql_type(&table.rows.columns[field.index])?;
                if coercion(&found, false, &target).is_none() {
                    self.error(
                        at,
                        format!("Column {} requires {target}, found {found}", field.name),
                    );
                    return None;
                }
                field.ty = Some(target);
            }
        }
        Some(())
    }

    pub(super) fn expand_result(
        &mut self,
        result: &ReturnTable,
        params: &[Param],
        tables: &[WithName],
        bindings: &Columns,
        at: TextRange,
    ) -> Option<Vec<ResultField>> {
        let mut fields = Vec::new();
        if let Some((source, except, range)) = &result.star {
            let rows = &tables.iter().find(|t| t.name == params[*source].name)?.rows;
            let mut excluded = vec![false; rows.columns.len()];
            for &id in except {
                let Binding::Columns { fields, .. } = bindings.get(id)? else {
                    return None;
                };
                for f in fields {
                    excluded[f.index] = true;
                }
            }
            for (i, col) in rows.columns.iter().enumerate() {
                if excluded[i] {
                    continue;
                }
                if col.name.is_empty() {
                    self.error(*range, "A returned column must have a name");
                    return None;
                }
                fields.push(ResultField {
                    name: col.name.clone(),
                    ty: ResultType::Forward(
                        Box::new(col.clone()),
                        rows.ty(col)?,
                        rows.sql_type(col),
                    ),
                    range: *range,
                });
            }
        }
        for (ordinal, (field, ty, range)) in result.fields.iter().enumerate() {
            let name = match field {
                FieldName::Fixed(s) => s.clone(),
                FieldName::Parameter(index) => match bindings.name(*index) {
                    Some(s) => s.to_owned(),
                    None => continue,
                },
            };
            fields.push(ResultField {
                name,
                ty: ResultType::Declared(ty.clone(), ordinal),
                range: *range,
            });
        }
        let mut names = std::collections::HashSet::new();
        for f in &fields {
            if !names.insert(f.name.to_ascii_lowercase()) {
                self.error(
                    f.range,
                    format!("Duplicate column {} in RETURNS TABLE", f.name),
                );
                return None;
            }
        }
        if fields.is_empty() {
            self.error(at, "RETURNS TABLE must have at least one column");
            return None;
        }
        Some(fields)
    }
}

impl Columns {
    pub(crate) fn lookup(&self, name: &str) -> Option<&Binding> {
        self.0
            .iter()
            .find(|(_, n, _)| n.eq_ignore_ascii_case(name))
            .map(|b| &b.2)
    }
    pub(crate) fn presence(&self, is: &ast::IsExpr) -> Option<bool> {
        is.null_kw()?;
        let Binding::Name(name) = self.lookup(&identifier(&is.expr()?)?)? else {
            return None;
        };
        Some(name.is_some() == is.not_kw().is_some())
    }

    /// A bare formal, or its explicit COLUMN(k) / COLUMNS(ks) spelling.
    pub(crate) fn read(&self, e: &ast::Expr) -> Option<(&Binding, Option<bool>)> {
        if self.0.is_empty() {
            return None;
        }
        if let Some(name) = identifier(e) {
            return Some((self.lookup(&name)?, None));
        }
        let ast::Expr::CallExpr(call) = e else {
            return None;
        };
        let path = call.path()?.names()?;
        let [word] = path.as_slice() else { return None };
        let many = word.eq_ignore_ascii_case("columns");
        if !many && !word.eq_ignore_ascii_case("column") {
            return None;
        }
        let args = call.arg_list()?;
        let mut args = args.arguments();
        let ast::Argument::Arg(arg) = args.next()? else {
            return None;
        };
        if args.next().is_some() {
            return None;
        }
        Some((self.lookup(&identifier(&arg.expr()?)?)?, Some(many)))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedSelector {
    pub index: usize,
    pub col: Col,
    pub ty: Option<Ty>,
}

impl Pass<'_> {
    pub(crate) fn column_alias(&mut self, alias: &ast::ColumnAlias) -> Option<String> {
        let id = alias.name_ref()?;
        let name = id.text()?;
        if alias.columns_kw().is_some() {
            self.error(
                alias.range(),
                format!("COLUMN({name}) requires a bound output name or a single column"),
            );
            return None;
        }
        match self.table_columns.lookup(&name) {
            Some(Binding::Columns {
                many: false,
                fields,
                ..
            }) => fields.first().map(|field| field.name.clone()),
            Some(Binding::Name(Some(name))) => Some(name.clone()),
            _ => {
                self.error(
                    alias.range(),
                    format!("COLUMN({name}) requires a bound output name or a single column"),
                );
                None
            }
        }
    }

    pub(crate) fn read_selector(&self, e: &ast::Expr) -> bool {
        self.table_columns.read(e).is_some()
    }
    pub(crate) fn plural(&self, e: &ast::Expr) -> bool {
        matches!(
            self.table_columns.read(e),
            Some((
                Binding::Columns { many: true, .. } | Binding::GroupColumns { .. },
                _
            ))
        )
    }

    pub(crate) fn next_group_column_scope_id(&mut self) -> usize {
        let id = usize::MAX - self.group_column_scope_seq;
        self.group_column_scope_seq += 1;
        id
    }

    fn find_hidden_column(schema: Option<&DFSchema>, hidden_name: &str) -> Option<Column> {
        schema.and_then(|s| {
            s.iter()
                .filter(|(_, f)| f.name() == hidden_name)
                .last()
                .map(|(qual, f)| Column::new(qual.cloned(), f.name()))
        })
    }

    /// Resolves a single `GroupSelected` field inside `scope`, preferring a visible column
    /// carrying its origin id, falling back to the hidden `GROUP ROWS` column (or direct expr).
    pub(crate) fn resolve_group_selected(
        &mut self,
        field: &GroupSelected,
        scope: Scope,
        at: TextRange,
    ) -> Option<(Expr, Option<usize>, Option<Ty>)> {
        let mut candidates = scope.columns.iter().filter(|c| c.has_input(field.origin));
        if let Some(col) = candidates.next() {
            if candidates.next().is_some() {
                self.error(at, format!("Selected column {} is ambiguous", field.name));
                return None;
            }
            return Some((
                Expr::Column(col.column.clone()),
                col.record.or(field.record),
                col.open_bound.clone().or_else(|| field.open_bound.clone()),
            ));
        }
        match &field.source {
            GroupColumnSource::Hidden(hidden_name) => {
                let Some(col) = Self::find_hidden_column(scope.schema, hidden_name) else {
                    self.error(
                        at,
                        format!("Selected column {} is no longer available", field.name),
                    );
                    return None;
                };
                Some((Expr::Column(col), field.record, field.open_bound.clone()))
            }
            GroupColumnSource::Direct(expr) => {
                Some((expr.clone(), field.record, field.open_bound.clone()))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::analysis) fn bind_group_columns_param(
        &mut self,
        param_name: &str,
        param_index: usize,
        want: Option<&Ty>,
        default: Option<&[String]>,
        arg: Option<&ast::Expr>,
        arg_scope: Scope,
        evidence: &mut Evidence,
        capture_hidden: bool,
        call_at: TextRange,
    ) -> Option<(Binding, Vec<(String, Expr)>)> {
        enum Requested {
            Literal(String, Option<ast::Path>, TextRange),
            Resolved {
                at: TextRange,
                name: String,
                expr: Expr,
                record: Option<usize>,
                open_bound: Option<Ty>,
                actual_ty: Option<Ty>,
            },
        }
        let mut requested: Vec<Requested> = Vec::new();
        let defaulted = arg.is_none();
        if let Some(expr) = arg {
            let members: Vec<ast::Expr> = match super::super::expr::unparen(expr.clone()) {
                Some(ast::Expr::ArrayExpr(array)) if array.array_kw().is_none() => {
                    array.exprs().collect()
                }
                Some(ast::Expr::ArrayExpr(_)) => {
                    self.error(
                        expr.range(),
                        format!(
                            "`{param_name}` takes a column name or a bracketed list like `{param_name} => [a, b]`"
                        ),
                    );
                    return None;
                }
                Some(single) => vec![single],
                None => return None,
            };
            for member in members {
                let at = member.range();
                if let Some((binding, expected)) = self.table_columns.read(&member) {
                    match binding.clone() {
                        Binding::GroupColumns { fields } => {
                            if expected == Some(false) {
                                self.error(
                                    at,
                                    "COLUMN and COLUMNS must match the declared selector cardinality",
                                );
                                return None;
                            }
                            for f in fields {
                                let (expr, record, open_bound) =
                                    self.resolve_group_selected(&f, arg_scope, at)?;
                                let actual_ty = f
                                    .actual_ty
                                    .clone()
                                    .or_else(|| open_bound.clone())
                                    .or_else(|| self.observed_ty(&expr, arg_scope));
                                requested.push(Requested::Resolved {
                                    at,
                                    name: f.name,
                                    expr,
                                    record: record.or(f.record),
                                    open_bound,
                                    actual_ty,
                                });
                            }
                        }
                        Binding::Columns {
                            source,
                            many,
                            fields,
                        } => {
                            if expected.is_some_and(|m| m != many) {
                                self.error(at, "Incompatible column selector cardinality");
                                return None;
                            }
                            for f in fields {
                                let origin = (self.bodies, source, f.index);
                                let mut candidates =
                                    arg_scope.columns.iter().filter(|c| c.has_input(origin));
                                let Some(col) = candidates.next() else {
                                    self.error(
                                        at,
                                        format!(
                                            "Selected column {} is no longer available",
                                            f.name
                                        ),
                                    );
                                    return None;
                                };
                                if candidates.next().is_some() {
                                    self.error(
                                        at,
                                        format!("Selected column {} is ambiguous", f.name),
                                    );
                                    return None;
                                }
                                let expr = Expr::Column(col.column.clone());
                                let actual_ty = col
                                    .open_bound
                                    .clone()
                                    .or_else(|| f.ty.clone())
                                    .or_else(|| self.observed_ty(&expr, arg_scope));
                                requested.push(Requested::Resolved {
                                    at,
                                    name: col.name.clone(),
                                    expr,
                                    record: col.record,
                                    open_bound: col.open_bound.clone(),
                                    actual_ty,
                                });
                            }
                        }
                        Binding::Name(_) => {
                            self.error(at, "A COLUMN NAME parameter cannot be passed to COLUMNS");
                            return None;
                        }
                    }
                    continue;
                }
                let Some(ast::Expr::PathExpr(path_expr)) = super::super::expr::unparen(member)
                else {
                    self.error(
                        at,
                        format!(
                            "`{param_name}` requires unqualified column names (prepare computed values with `|> EXTEND`)"
                        ),
                    );
                    return None;
                };
                let Some(path) = path_expr.path() else {
                    return None;
                };
                let Some(names) = path.names() else {
                    return None;
                };
                if names.len() != 1 {
                    self.error(
                        at,
                        format!("`{param_name}` requires unqualified column names"),
                    );
                    return None;
                }
                requested.push(Requested::Literal(names[0].clone(), Some(path), at));
            }
        } else {
            let Some(names) = default else {
                return None;
            };
            for name in names {
                requested.push(Requested::Literal(name.clone(), None, call_at));
            }
        }
        let mut seen_names: Vec<String> = Vec::with_capacity(requested.len());
        let mut seen_exprs: Vec<Expr> = Vec::with_capacity(requested.len());
        let mut entries = Vec::with_capacity(requested.len());
        for req in requested {
            let (at, name, expr, record, open_bound, actual_ty) = match req {
                Requested::Resolved {
                    at,
                    name,
                    expr,
                    record,
                    open_bound,
                    actual_ty,
                } => (at, name, expr, record, open_bound, actual_ty),
                Requested::Literal(name, ast_path, at) => {
                    if seen_names
                        .iter()
                        .any(|prev| prev.eq_ignore_ascii_case(&name))
                    {
                        self.error(at, format!("Duplicate column `{name}` in `{param_name}`"));
                        return None;
                    }
                    let expr = if defaulted {
                        let mut matches = arg_scope
                            .columns
                            .iter()
                            .filter(|c| !c.selector_only() && c.named(&name));
                        let Some(col) = matches.next() else {
                            let available: Vec<&str> = arg_scope
                                .columns
                                .iter()
                                .filter(|c| !c.selector_only() && !c.name.is_empty())
                                .map(|c| c.name.as_str())
                                .collect();
                            let list = if available.is_empty() {
                                String::new()
                            } else {
                                format!(" (available columns: {})", available.join(", "))
                            };
                            self.error(
                                at,
                                format!(
                                    "Default column {name} for {param_name} was not found{list}. Pass {param_name} => [...] explicitly"
                                ),
                            );
                            return None;
                        };
                        if matches.next().is_some() {
                            self.error(at, format!("Ambiguous or repeated input column {name}"));
                            return None;
                        }
                        Expr::Column(col.column.clone())
                    } else {
                        let Some(path) = ast_path else {
                            return None;
                        };
                        let Some(expr) = self.path(&path, arg_scope) else {
                            return None;
                        };
                        expr
                    };
                    let Expr::Column(column) = &expr else {
                        self.error(
                            at,
                            format!(
                                "`{name}` in `{param_name}` must name a column of the input rows"
                            ),
                        );
                        return None;
                    };
                    let col = arg_scope
                        .columns
                        .iter()
                        .find(|c| c.column == *column || c.name.eq_ignore_ascii_case(&name));
                    let canonical = col
                        .map(|c| c.name.clone())
                        .unwrap_or_else(|| column.name.clone());
                    let record = col.and_then(|c| c.record);
                    let open_bound = col.and_then(|c| c.open_bound.clone());
                    let actual_ty = open_bound
                        .clone()
                        .or_else(|| self.observed_ty(&expr, arg_scope));
                    (at, canonical, expr, record, open_bound, actual_ty)
                }
            };
            if seen_names
                .iter()
                .any(|prev| prev.eq_ignore_ascii_case(&name))
                || seen_exprs.contains(&expr)
            {
                self.error(at, format!("Duplicate column `{name}` in `{param_name}`"));
                return None;
            }
            if let Some(want) = want {
                let Some(found) = actual_ty.clone() else {
                    self.error(at, format!("Unsupported column type for {name}"));
                    return None;
                };
                if generic::symbolic(want) {
                    evidence.observe(self, want, &found, None, true, at)?;
                } else if coercion(&found, false, want).is_none() {
                    self.error(at, format!("Column {name} requires {want}, found {found}"));
                    return None;
                }
            }
            seen_names.push(name.clone());
            seen_exprs.push(expr.clone());
            entries.push((name, expr, record, open_bound, actual_ty));
        }
        let scope_id = self.next_group_column_scope_id();
        let mut hidden_columns = Vec::new();
        let mut fields = Vec::with_capacity(entries.len());
        for (i, (name, expr, record, open_bound, actual_ty)) in entries.into_iter().enumerate() {
            let source = if capture_hidden {
                let hidden_name = format!("__cols_{param_index}_{i}");
                hidden_columns.push((hidden_name.clone(), expr));
                GroupColumnSource::Hidden(hidden_name)
            } else {
                GroupColumnSource::Direct(expr)
            };
            fields.push(GroupSelected {
                source,
                name,
                ty: want.cloned(),
                record,
                open_bound,
                actual_ty,
                origin: (scope_id, param_index, i),
            });
        }
        Some((Binding::GroupColumns { fields }, hidden_columns))
    }

    pub(in crate::analysis) fn specialize_group_columns(
        &mut self,
        columns: &mut Columns,
        types: &generic::Types,
        at: TextRange,
    ) -> Option<()> {
        for (_, _, binding) in &mut columns.0 {
            let Binding::GroupColumns { fields } = binding else {
                continue;
            };
            for field in fields {
                let Some(pattern) = &field.ty else { continue };
                if !generic::symbolic(pattern) {
                    continue;
                }
                let target = generic::concrete(self, pattern, types, at)?;
                let found = field.actual_ty.as_ref()?;
                if coercion(found, false, &target).is_none() {
                    self.error(
                        at,
                        format!("Column {} requires {target}, found {found}", field.name),
                    );
                    return None;
                }
                field.ty = Some(target);
            }
        }
        Some(())
    }

    pub(crate) fn selected_items(
        &mut self,
        e: &ast::Expr,
        scope: Scope,
    ) -> Option<Vec<SelectedItem>> {
        let (binding, expected) = self.table_columns.read(e)?;
        match binding.clone() {
            Binding::GroupColumns { fields } => {
                if expected == Some(false) {
                    self.error(
                        e.range(),
                        "COLUMN and COLUMNS must match the declared selector cardinality",
                    );
                    return None;
                }
                let mut items = Vec::with_capacity(fields.len());
                for field in fields {
                    let (mut expr, record, open_bound) =
                        self.resolve_group_selected(&field, scope, e.range())?;
                    if let Some(ty) = &field.ty {
                        if !ty.contains_open_struct() {
                            expr = self.value_of(expr, ty, e.range(), scope)?;
                        }
                    }
                    items.push(SelectedItem {
                        name: field.name,
                        expr,
                        record,
                        origin: Some(super::super::rows::InputColumn {
                            id: field.origin,
                            access: super::super::rows::Access::Selected,
                        }),
                        open_bound,
                    });
                }
                Some(items)
            }
            Binding::Columns {
                source,
                many,
                fields,
            } => {
                if expected.is_some_and(|x| x != many) {
                    self.error(
                        e.range(),
                        "COLUMN and COLUMNS must match the declared selector cardinality",
                    );
                    return None;
                }
                let mut items = Vec::with_capacity(fields.len());
                for field in fields {
                    let origin = (self.bodies, source, field.index);
                    let mut candidates = scope.columns.iter().filter(|c| c.has_input(origin));
                    let Some(col) = candidates.next() else {
                        self.error(
                            e.range(),
                            format!("Selected column {} is no longer available", field.name),
                        );
                        return None;
                    };
                    if candidates.next().is_some() {
                        self.error(
                            e.range(),
                            format!("Selected column {} is ambiguous", field.name),
                        );
                        return None;
                    }
                    let mut expr = Expr::Column(col.column.clone());
                    if let Some(ty) = &field.ty {
                        if !ty.contains_open_struct() {
                            expr = self.value_of(expr, ty, e.range(), scope)?;
                        }
                    }
                    items.push(SelectedItem {
                        name: field.name,
                        expr,
                        record: col.record,
                        origin: None,
                        open_bound: col.open_bound.clone(),
                    });
                }
                Some(items)
            }
            Binding::Name(_) => {
                self.error(
                    e.range(),
                    "A COLUMN NAME parameter is only valid as an output name or in a pipe IF null test",
                );
                None
            }
        }
    }

    /// Resolve a single-column selector by name, returning the column expression and its
    /// declared selector type (including any `Ty::OpenStruct` bound).
    pub(crate) fn selected_column_by_name(
        &mut self,
        name: &str,
        at: TextRange,
        scope: Scope,
    ) -> Option<(Expr, Option<Ty>)> {
        let binding = self.table_columns.lookup(name)?;
        let Binding::Columns {
            source,
            many,
            fields,
        } = binding
        else {
            self.error(
                at,
                "A COLUMN NAME parameter is only valid as an output name or in a pipe IF null test",
            );
            return None;
        };
        if *many {
            self.error(at, "COLUMNS requires a list of expressions");
            return None;
        }
        let source = *source;
        let field = fields.first()?.clone();
        let origin = (self.bodies, source, field.index);
        let mut candidates = scope.columns.iter().filter(|c| c.has_input(origin));
        let Some(col) = candidates.next() else {
            self.error(
                at,
                format!("Selected column {} is no longer available", field.name),
            );
            return None;
        };
        if candidates.next().is_some() {
            self.error(at, format!("Selected column {} is ambiguous", field.name));
            return None;
        }
        let mut expr = Expr::Column(col.column.clone());
        if let Some(ty) = &field.ty {
            if !ty.contains_open_struct() {
                expr = self.value_of(expr, ty, at, scope)?;
            }
        }
        Some((expr, field.ty))
    }

    /// Look up the open-struct bound of an expression (such as `pos`, `COLUMN(pos)`, `p`,
    /// `body`, `g.body`, `pos.sub`, `(pos)`, or `REPLACE_FIELDS(p, ...)`) if it is constrained
    /// by `Ty::OpenStruct` directly or through a nested field.
    pub(crate) fn expr_open_bound(&self, expr: &ast::Expr, scope: Scope) -> Option<Ty> {
        match expr {
            ast::Expr::ParenExpr(paren) => self.expr_open_bound(&paren.expr()?, scope),
            ast::Expr::FieldExpr(field) => {
                let parent = self.expr_open_bound(&field.expr()?, scope)?;
                let name = field.name_ref()?.text()?;
                let child = open_bound_child(&parent, &name)?;
                child.contains_open_struct().then(|| child.clone())
            }
            ast::Expr::CallExpr(call) => {
                if call.path().and_then(|p| p.names()).is_some_and(|names| {
                    names.len() == 1 && names[0].eq_ignore_ascii_case("replace_fields")
                }) {
                    let first = call.arg_list()?.arguments().next()?;
                    let ast::Argument::Arg(arg) = first else {
                        return None;
                    };
                    return self.expr_open_bound(&arg.expr()?, scope);
                }
                let (
                    Binding::Columns {
                        many: false,
                        fields,
                        ..
                    },
                    _,
                ) = self.table_columns.read(expr)?
                else {
                    return None;
                };
                let ty = fields.first()?.ty.as_ref()?;
                ty.contains_open_struct().then(|| ty.clone())
            }
            ast::Expr::PathExpr(path) => {
                let names = path.path()?.names()?;
                let first = names.first()?;
                let (base, rest) = if !self.group_rows_param(first) {
                    if let Some(bound) = self.param_bound(first) {
                        (bound, 1)
                    } else if let Some(Binding::Columns {
                        many: false,
                        fields,
                        ..
                    }) = self.table_columns.lookup(first)
                    {
                        let ty = fields.first()?.ty.as_ref()?;
                        if !ty.contains_open_struct() {
                            return None;
                        }
                        (ty.clone(), 1)
                    } else {
                        self.scope_column_open_bound(&names, scope)?
                    }
                } else {
                    self.scope_column_open_bound(&names, scope)?
                };
                let mut cur = &base;
                if !cur.contains_open_struct() {
                    return None;
                }
                for seg in &names[rest..] {
                    cur = open_bound_child(cur, seg)?;
                }
                cur.contains_open_struct().then(|| cur.clone())
            }
            _ => {
                let (
                    Binding::Columns {
                        many: false,
                        fields,
                        ..
                    },
                    _,
                ) = self.table_columns.read(expr)?
                else {
                    return None;
                };
                let ty = fields.first()?.ty.as_ref()?;
                ty.contains_open_struct().then(|| ty.clone())
            }
        }
    }

    fn scope_column_open_bound(&self, names: &[String], scope: Scope) -> Option<(Ty, usize)> {
        let first = names.first()?;
        let outers = self.outers.iter().rev();
        let levels = std::iter::once((scope.columns, scope.vars))
            .chain(outers.map(|outer| (outer.columns.as_slice(), outer.vars.as_slice())));
        for (columns, vars) in levels {
            if let Some(var) = vars
                .iter()
                .find(|var| !var.name.is_empty() && var.name.eq_ignore_ascii_case(first))
            {
                let second = names.get(1)?;
                let mut found = var.columns.iter().filter(|col| col.named(second));
                let col = found.next()?;
                if found.next().is_some() {
                    return None;
                }
                return Some((col.open_bound.clone()?, 2));
            }
            let named = |col: &&Col| !col.name.is_empty() && col.named(first);
            let mut found = columns.iter().filter(named);
            if let Some(col) = found.next() {
                if found.next().is_some() {
                    return None;
                }
                return Some((col.open_bound.clone()?, 1));
            }
            let mut value_found = vars
                .iter()
                .filter(|var| var.value.is_some())
                .flat_map(|var| var.columns.iter())
                .filter(named);
            if let Some(col) = value_found.next() {
                if value_found.next().is_some() {
                    return None;
                }
                return Some((col.open_bound.clone()?, 1));
            }
        }
        None
    }

    /// Check that `field` is declared in `bound` when `bound` is an open struct, returning
    /// the declared field type (if constrained). Stepping through a closed outer struct
    /// preserves any nested open-struct bound.
    pub(crate) fn check_open_bound_field(
        &mut self,
        bound: Option<&Ty>,
        field: &str,
        at: TextRange,
    ) -> Option<Option<Ty>> {
        match bound {
            Some(Ty::OpenStruct(fields)) => {
                if let Some((_, ty)) = fields.iter().find(|(n, _)| n.eq_ignore_ascii_case(field)) {
                    Some(Some(ty.clone()))
                } else {
                    self.error(
                        at,
                        format!(
                            "Field {field} is not declared in open struct bound {}",
                            bound.unwrap()
                        ),
                    );
                    None
                }
            }
            Some(Ty::Struct(fields)) => Some(
                fields
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(field))
                    .map(|(_, ty)| ty.clone()),
            ),
            _ => Some(None),
        }
    }

    pub(crate) fn resolve_column_alias(
        &mut self,
        alias: &ast::ColumnAlias,
        cols: &[&Col],
        allow_many: bool,
        using: bool,
    ) -> Option<Vec<ResolvedSelector>> {
        self.resolve_column_alias_in(alias, cols, None, allow_many, using)
    }

    pub(crate) fn resolve_column_alias_in(
        &mut self,
        alias: &ast::ColumnAlias,
        cols: &[&Col],
        schema: Option<&DFSchema>,
        allow_many: bool,
        using: bool,
    ) -> Option<Vec<ResolvedSelector>> {
        let name = alias.name_ref()?.text()?;
        match self.table_columns.lookup(&name).cloned() {
            Some(Binding::GroupColumns { fields }) => {
                if !alias.columns_kw().is_some() || !allow_many {
                    self.error(
                        alias.range(),
                        "COLUMN and COLUMNS must match the declared selector cardinality",
                    );
                    return None;
                }
                let mut resolved = Vec::with_capacity(fields.len());
                for f in fields {
                    let mut matches = cols
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.has_input(f.origin));
                    if let Some((index, first)) = matches.next() {
                        if matches.any(|(_, c)| !using || !c.name.eq_ignore_ascii_case(&first.name))
                        {
                            self.error(
                                alias.range(),
                                format!("Selected column {} is ambiguous", f.name),
                            );
                            return None;
                        }
                        resolved.push(ResolvedSelector {
                            index,
                            col: (*first).clone(),
                            ty: f.ty,
                        });
                        continue;
                    }
                    if !using {
                        if let GroupColumnSource::Hidden(hidden_name) = &f.source {
                            if let Some(column) = Self::find_hidden_column(schema, hidden_name) {
                                resolved.push(ResolvedSelector {
                                    index: usize::MAX,
                                    col: Col {
                                        origins: vec![super::super::rows::InputColumn {
                                            id: f.origin,
                                            access: super::super::rows::Access::Selected,
                                        }],
                                        name: f.name,
                                        column,
                                        definition: None,
                                        description: None,
                                        record: f.record,
                                        open_bound: f.open_bound,
                                    },
                                    ty: f.ty,
                                });
                                continue;
                            }
                        }
                    }
                    self.error(
                        alias.range(),
                        format!("Selected column {} is no longer available", f.name),
                    );
                    return None;
                }
                Some(resolved)
            }
            Some(Binding::Columns {
                fields,
                source,
                many,
            }) => {
                if many != alias.columns_kw().is_some() || (!allow_many && many) {
                    self.error(
                        alias.range(),
                        "COLUMN and COLUMNS must match the declared selector cardinality",
                    );
                    return None;
                }
                let mut resolved = Vec::with_capacity(fields.len());
                for f in fields {
                    let mut matches = cols
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| c.has_input((self.bodies, source, f.index)));
                    let Some((index, first)) = matches.next() else {
                        self.error(
                            alias.range(),
                            format!("Selected column {} is no longer available", f.name),
                        );
                        return None;
                    };
                    // USING matches a name across join inputs. Other clauses must identify
                    // one particular column even when both names are identical.
                    if matches.any(|(_, c)| !using || !c.name.eq_ignore_ascii_case(&first.name)) {
                        self.error(
                            alias.range(),
                            format!("Selected column {} is ambiguous", f.name),
                        );
                        return None;
                    }
                    if using
                        && cols.iter().any(|col| {
                            col.selector_only()
                                && col.name.eq_ignore_ascii_case(&first.name)
                                && !col.has_input((self.bodies, source, f.index))
                        })
                    {
                        self.error(
                            alias.range(),
                            "Join different table arguments with ON and a selector for each input",
                        );
                        return None;
                    }
                    resolved.push(ResolvedSelector {
                        index,
                        col: (*first).clone(),
                        ty: f.ty.clone(),
                    });
                }
                Some(resolved)
            }
            _ => {
                self.error(alias.range(), "Expected a column selector");
                None
            }
        }
    }

    pub(crate) fn resolve_single_column_alias(
        &mut self,
        alias: &ast::ColumnAlias,
        cols: &[&Col],
    ) -> Option<ResolvedSelector> {
        self.resolve_column_alias(alias, cols, false, false)?
            .into_iter()
            .next()
    }

    pub(crate) fn column_names(
        &mut self,
        list: ast::NameList,
        cols: &[&Col],
        using: bool,
    ) -> Option<Vec<(String, TextRange, Option<Column>)>> {
        let mut names = Vec::new();
        for node in list.syntax().children() {
            if let Some(id) = ast::NameRef::cast(node.clone()) {
                names.push((id.text()?, id.range(), None));
                continue;
            }
            let alias = ast::ColumnAlias::cast(node)?;
            for resolved in self.resolve_column_alias(&alias, cols, true, using)? {
                names.push((resolved.col.name, alias.range(), Some(resolved.col.column)));
            }
        }
        Some(names)
    }
}

use avenger_sql_external_functions::table as guest;
impl Pass<'_> {
    pub(super) fn table_signature(
        &mut self,
        f: &TempFunction,
        create: &ast::CreateFunctionStmt,
        at: TextRange,
        typed: bool,
    ) -> Option<guest::Signature> {
        let Some(result) = &f.table_result else {
            self.error(at, "An external table function requires RETURNS TABLE");
            return None;
        };
        let mut inputs = vec![];
        let mut outputs = vec![];
        for (param, node) in f.params.iter().zip(create.param_list()?.parameters()) {
            let range = node.syntax().text_range();
            let role = match &param.ty {
                ParamTy::OutputName(_) => continue,
                ParamTy::Table => guest::Input::Rows,
                ParamTy::Selector(s) => {
                    let ty = s.ty.as_ref().and_then(external_type);
                    if ty.is_none() && (s.ty.is_some() || typed) {
                        self.error(range, "Expected a typed external column selector");
                        return None;
                    }
                    if s.many {
                        guest::Input::Columns(ty)
                    } else {
                        guest::Input::Column(ty)
                    }
                }
                ParamTy::Value(t) if external_type(t).is_some() => {
                    guest::Input::Scalar(external_type(t)?)
                }
                _ => {
                    self.error(
                        range,
                        "Expected ANY TABLE, a selector or a supported scalar type",
                    );
                    return None;
                }
            };
            inputs.push((param.name.clone(), role));
        }
        for (name, t, range) in &result.fields {
            let name = match name {
                FieldName::Fixed(n) => n,
                FieldName::Parameter(i) => &f.params[*i].name,
            };
            let Some(ty) = external_type(t) else {
                self.error(*range, "Unsupported external table result type");
                return None;
            };
            outputs.push((name.clone(), ty));
        }
        let signature = guest::Signature {
            inputs,
            outputs,
            gather: result.star.is_some(),
            declaration: format!(
                "{} {}",
                create.param_list()?.syntax(),
                create.returns_clause()?.syntax()
            ),
        };
        signature
            .validate(typed)
            .map_err(|e| self.error(at, e.to_string()))
            .ok()?;
        Some(signature)
    }

    pub(super) fn external_table(
        &mut self,
        f: &TempFunction,
        def: &External,
        bindings: Vec<(String, Expr)>,
        tables: Vec<WithName>,
        columns: Columns,
        at: TextRange,
    ) -> Option<Rows> {
        use guest::{Output, Role};
        let (function, sig): (Arc<dyn guest::Function>, &guest::Signature) = match def {
            External::Wasm(d) => (Arc::new(d.call(false)), d.table.as_ref()?),
            External::Js(d) => (Arc::new(d.call(false)), d.table.as_ref()?),
        };
        let fields =
            self.expand_result(f.table_result.as_ref()?, &f.params, &tables, &columns, at)?;
        let mut roles = Vec::new();
        let mut args = Vec::new();
        let mut values = bindings.into_iter();
        for (i, p) in f.params.iter().enumerate() {
            match &p.ty {
                ParamTy::OutputName(_) => continue,
                ParamTy::Table => roles.push(Role::Rows),
                ParamTy::Value(t) => {
                    roles.push(Role::Scalar(external_type(t)?));
                    args.push(values.next()?.1);
                }
                ParamTy::Selector(_) => {
                    let Binding::Columns { fields, many, .. } = columns.get(i)? else {
                        return None;
                    };
                    let rows = &tables.first()?.rows;
                    let mut types = Vec::new();
                    for selected in fields {
                        let col = &rows.columns[selected.index];
                        let Some(ty) = selected.ty.clone().or_else(|| Ty::of_arrow(&rows.ty(col)?))
                        else {
                            self.error(at, "Unsupported external input field");
                            return None;
                        };
                        let Some(t) = external_type(&ty) else {
                            self.error(
                                at,
                                format!("Unsupported external input field {}", col.name),
                            );
                            return None;
                        };
                        let expr = Expr::Column(col.column.clone());
                        args.push(if selected.ty.is_some() {
                            self.coerce_to(expr, &ty, Scope::of(rows, "table selector"))?
                        } else {
                            expr
                        });
                        types.push(t);
                    }
                    roles.push(if *many {
                        Role::Columns(types)
                    } else {
                        if types.len() != 1 {
                            self.error(at, "Expected exactly one selected column");
                            return None;
                        }
                        Role::Column(types.pop()?)
                    })
                }
                ParamTy::Any | ParamTy::Measure(_) | ParamTy::GroupColumns { .. } => return None,
            }
        }
        let mut order = vec![];
        let input = if let Some(t) = tables.into_iter().next() {
            for key in t.rows.order {
                order.push((key.asc, key.nulls_first));
                args.push(key.expr);
            }
            Some(t.rows.plan?)
        } else {
            None
        };
        let mut output = vec![];
        let mut cols = vec![];
        for field in fields {
            let (projection, mut col) = match field.ty {
                ResultType::Forward(c, ..) => (Output::Forward(c.column.clone()), *c),
                ResultType::Declared(_, i) => (
                    Output::Added(i),
                    Col {
                        origins: vec![],
                        name: field.name.clone(),
                        column: datafusion::common::Column::from_name(&field.name),
                        definition: Some(field.range),
                        description: None,
                        record: None,
                        open_bound: None,
                    },
                ),
            };
            col.column = datafusion::common::Column::from_name(field.name.clone());
            cols.push(col);
            output.push((field.name, projection))
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let call = guest::Call {
            occurrence: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            layout: guest::Layout {
                inputs: roles,
                outputs: sig.outputs.clone(),
                gather: sig.gather,
            },
            output,
            order,
        };
        let node = guest::Node::try_new(function, call, input, args)
            .map_err(|e| self.error(at, e.to_string()))
            .ok()?;
        Some(Rows::new(
            LogicalPlan::Extension(datafusion::logical_expr::Extension {
                node: Arc::new(node),
            }),
            cols,
            vec![],
        ))
    }
}
