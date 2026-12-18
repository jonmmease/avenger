//! Resolve column roles against the visible schema of a particular table argument.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Selector {
    pub source: usize,
    pub many: bool,
    pub ty: Option<Ty>,
    pub optional: bool,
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
    pub name: String,
}

#[derive(Clone, Debug)]
pub(crate) enum Binding {
    Columns { fields: Vec<Selected> },
    Name(Option<String>),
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
            Binding::Name(name) => name.as_deref(),
        }
    }
}

impl Param {
    pub(super) fn optional(&self) -> bool {
        self.default.is_some()
            || matches!(
                &self.ty,
                ParamTy::Selector(Selector { optional: true, .. }) | ParamTy::OutputName(Some(_))
            )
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

    pub(super) fn selector_type(
        &mut self,
        list: &ast::ParamList,
        parameter: &ast::Parameter,
        selector: &ast::SelectorType,
    ) -> Option<ParamTy> {
        let table = selector.name_ref()?;
        let name = table.text()?;
        let Some(source) = list.parameters().position(|p| {
            p.name()
                .and_then(|n| n.text())
                .is_some_and(|n| n.eq_ignore_ascii_case(&name))
                && matches!(
                    p.param_type(),
                    Some(ast::ParamType::AnyTable(_) | ast::ParamType::TableType(_))
                )
        }) else {
            self.error(table.range(), format!("{name} must name a table parameter"));
            return None;
        };
        let many = selector.columns_kw().is_some();
        let ty = if let Some(ty) = selector.ty() {
            let data = types::arrow_type(&ty)
                .map_err(|e| self.error(e.range, e.message))
                .ok()?;
            Some(Ty::of_arrow(&data)?)
        } else {
            None
        };
        let optional = parameter.expr().is_some();
        if let Some(expr) = parameter.expr() {
            if !many
                || !matches!(&expr,ast::Expr::ArrayExpr(a) if a.array_kw().is_none() && a.exprs().next().is_none())
            {
                self.error(
                    expr.range(),
                    "Only COLUMNS accepts a selector default, DEFAULT []",
                );
                return None;
            }
        }
        Some(ParamTy::Selector(Selector {
            source,
            many,
            ty,
            optional,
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
    ) -> Option<ReturnTable> {
        let star = if let Some(star) = table.return_star() {
            let source = self.formal(params, star.name_ref()?)?;
            if !matches!(params[source].ty, ParamTy::Table(_)) {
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
            let data = types::arrow_type(&field.ty()?)
                .map_err(|e| self.error(e.range, e.message))
                .ok()?;
            fields.push((name, Ty::of_arrow(&data)?, field.range()));
        }
        Some(ReturnTable { star, fields })
    }

    pub(super) fn select_fields(
        &mut self,
        selector: &Selector,
        rows: &Rows,
        arg: Option<&ast::Expr>,
    ) -> Option<Binding> {
        let members = match arg {
            Some(ast::Expr::ArrayExpr(a)) if selector.many && a.array_kw().is_none() => {
                a.exprs().collect()
            }
            Some(e) => vec![e.clone()],
            None => Vec::new(),
        };
        let mut fields = Vec::new();
        for member in members {
            let at = member.range();
            let Some(name) = identifier(&member) else {
                self.error(at, "A selector requires an unqualified column name");
                return None;
            };
            let mut matches = rows
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| c.name.eq_ignore_ascii_case(&name));
            let Some((index, col)) = matches.next() else {
                self.error(at, format!("Unknown input column {name}"));
                return None;
            };
            if matches.next().is_some() || fields.iter().any(|f: &Selected| f.index == index) {
                self.error(at, format!("Ambiguous or repeated input column {name}"));
                return None;
            }
            if let Some(want) = &selector.ty {
                let Some(found) = rows.ty(col).as_ref().and_then(Ty::of_arrow) else {
                    self.error(at, format!("Unsupported selector type for column {name}"));
                    return None;
                };
                if coercion(&found, false, want).is_none() {
                    self.error(at, format!("Column {name} requires {want}, found {found}"));
                    return None;
                }
            }
            fields.push(Selected {
                index,
                name: col.name.clone(),
            });
        }
        Some(Binding::Columns { fields })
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
                    ty: ResultType::Forward(col.clone(), rows.ty(col)?),
                    range: *range,
                });
            }
        }
        for (field, ty, range) in &result.fields {
            let name = match field {
                FieldName::Fixed(s) => s.clone(),
                FieldName::Parameter(index) => match bindings.name(*index) {
                    Some(s) => s.to_owned(),
                    None => continue,
                },
            };
            fields.push(ResultField {
                name,
                ty: ResultType::Declared(ty.clone()),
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
