//! The records of the arguments of the calls of SQL functions: the title and the options of a
//! channel that an argument carries to the marks of the function's body.
//!
//! Each argument of a call of a SQL function takes a record. An argument that is a channel
//! function, as `y => y(miles_per_gallon, title => 'Miles per gallon')`, binds its parameter to
//! the function's value, and its record holds the function's `title` and its options `scale`,
//! `axis`, and `legend`. Another argument's record holds the title that the value gives as a
//! mark's channel: a column's name, or the text of the value. An argument whose value already
//! carries a record, as a parameter that the body passes on to another function, keeps that
//! record. A `NULL` argument, and a parameter that a call leaves out with a `NULL` default, make a
//! record that leaves unset each mark channel that shows the value, as a mark leaves its own `NULL`
//! channel unset.
//!
//! A value carries the record of a parameter, of a column that carries one, of a parenthesized
//! value that carries one, and of the first argument of a call of a function of the library that
//! keeps its scale, as `MIN(y)`. A column of a set operation or a pipe `CASE` carries the record that
//! every input agrees on. Outside the body of a SQL function, a call of a function with a wording,
//! as `AVG(y)`, wraps the title of its argument, as "Average of y", and passes the options on when
//! it keeps its scale. A channel whose value has no record takes the wrapped title of a worded
//! call of a column alone. A mark's channel whose channel function takes a `title` is a destination: its value's
//! record gives the channel the title and the options that the mark leaves unset. A channel whose
//! value is a call that a mark titles by an argument, as `stack(y)`, takes only the title of the
//! argument's record.

use std::sync::Arc;

use avenger_chart::functions::ChannelFunction;
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use datafusion::{
    common::{tree_node::TreeNode, DFSchema},
    logical_expr::{expr::ScalarFunction, Expr, ScalarUDF},
    scalar::ScalarValue,
};

use super::{expr::Scope, lifting, rows::Col, Pass};
use crate::library::Wording;
use crate::{catalog::ColumnOptions, functions::kind};

/// The options of a channel function that only a mark's channel takes, as they place a value in
/// its band or name its field in a selection.
const MARK_ONLY: [&str; 3] = ["band_position", "band_level", "selection_field"];

/// The title and the options of a channel that an argument of a call of a SQL function carries.
#[derive(Clone, Debug)]
pub(crate) struct Record {
    /// The name of the function of the call.
    function: String,
    title: Title,
    options: Vec<RecordOption>,
    /// The field of the argument's value in a selection: the column's name, or the text of
    /// another value, which a mark's channel or a widget over the parameter in the body names as
    /// its `selection_field`, so a select tool in the body tests the caller's column.
    /// `None` for a constant, and for a record of a column's options.
    field: Option<String>,
    /// The range of the argument.
    range: TextRange,
    /// Whether a mark's channel took the options.
    taken: bool,
    /// Whether the argument is `NULL`, which leaves unset each mark channel that shows it.
    pub(super) null: bool,
    /// The errors of the options that a mark's channel does not take, with their helps, which
    /// the call reports at the argument after its body.
    misfits: Vec<(String, String)>,
    /// The records that this one stands for, which a mark's channel takes with it: the records
    /// that the inputs of a set operation agree on, or the record of the argument of a worded
    /// call that keeps its scale. None for a record of its own.
    parents: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
enum Title {
    /// A column with no title option takes its name at the call site.
    Inherit,
    /// A literal has no label. Suppress the automatic label on a mark.
    Absent,
    /// Includes an explicitly empty string.
    Value(Expr),
}

impl Record {
    pub(super) fn field(&self) -> Option<&str> {
        self.field.as_deref()
    }

    pub(super) fn title_value(&self) -> Option<Expr> {
        match &self.title {
            Title::Value(title) => Some(title.clone()),
            Title::Inherit | Title::Absent => None,
        }
    }

    pub(super) fn argument_title(&self) -> Option<Expr> {
        // Marks also use Arrow Utf8 for inferred labels. SQL strings use Utf8View.
        Some(match self.title_value()? {
            Expr::Literal(ScalarValue::Utf8(value), _) => {
                Expr::Literal(ScalarValue::Utf8View(value), None)
            }
            title => title,
        })
    }

    /// The options that the record carries from the `OPTIONS (...)` of a column.
    fn column_options(&self) -> impl Iterator<Item = &RecordOption> {
        (self.options.iter()).filter(|option| option.origin == Origin::Column)
    }
}

/// An option of a channel function that a record carries.
#[derive(Clone, Debug)]
struct RecordOption {
    name: &'static str,
    value: Expr,
    range: TextRange,
    origin: Origin,
}

/// Where an option of a record comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// The channel function of an argument of a call of a SQL function, which reports an option
    /// that a mark's channel does not take, and options that no mark's channel takes.
    Argument,
    /// The `OPTIONS (...)` of a column of a table, written for every chart that shows the column,
    /// so a mark's channel that does not take an option skips it.
    Column,
}

impl Pass<'_> {
    /// The value and the record of the argument `node`, planned as `planned`, of a call of the SQL
    /// function `function`: the value inside the argument's channel function, and the record of
    /// the value, which the call makes unless the value carries one. `None` after an error.
    pub(super) fn argument_record(
        &mut self,
        function: &str,
        node: &ast::Expr,
        planned: Expr,
        scope: Scope,
    ) -> Option<(Expr, usize)> {
        let range = node.syntax().text_range();
        let wrapped = kind::unwrap(&planned);
        if let Some(marker) = wrapped.kind {
            let name = match marker {
                avenger_chart::functions::Kind::Scaled => "datum",
                avenger_chart::functions::Kind::Direct => "value",
            };
            self.report(
                range,
                format!("An argument of {function} takes no `{name}(...)`, which only a mark's channel holds"),
            )
            .help("the marks of the function's body decide how their channels draw a value, so write `datum` or `value` in the body");
            return None;
        }
        let Some((channel, options)) = wrapped.function else {
            let index = self.record_of(node, scope);
            if let Some(index) = index.filter(|&i| self.records[i].field.is_some()) {
                return Some((planned, index));
            }
            // A column's OPTIONS carry no selection field. Attach the caller's
            // field while keeping the column's title and options.
            let carried = index.map(|i| &self.records[i]);
            let title = self.inherited_title(carried, node, "", &planned, scope);
            let options = carried
                .into_iter()
                .flat_map(Record::column_options)
                .cloned()
                .collect();
            let null = carried.map_or_else(|| null_value(&planned), |record| record.null);
            let record = self.new_record(function, title, options, range, null);
            self.records[record].field = field_of(&planned);
            return Some((planned, record));
        };
        let value = wrapped.value.clone();
        let ranges = option_ranges(node, channel);
        let mut title = None;
        let mut carried = Vec::new();
        // The range of each option that the argument sets.
        let mut set = Vec::new();
        let mut ok = true;
        for (option, given) in channel.options.iter().zip(options) {
            if is_null(given) {
                continue;
            }
            let at = (ranges.iter())
                .find(|(name, _)| name.eq_ignore_ascii_case(option.name))
                .map_or(range, |(_, at)| *at);
            set.push(at);
            if MARK_ONLY.contains(&option.name) {
                self.report(
                    at,
                    format!(
                        "An argument of {function} takes no `{}` in `{}(...)`, which only a mark's channel takes",
                        option.name, channel.name
                    ),
                )
                .help("set it on the channel of the mark in the function's body");
                ok = false;
            } else if option.name == "title" {
                if given.any_column_refs() || given.contains_outer() {
                    self.report(at, "An argument title cannot depend on individual rows")
                        .help("Use a string literal or an expression over a scalar variable, such as title => UPPER(heading).");
                    ok = false;
                    continue;
                }
                title = Some(given.clone());
            } else {
                carried.push(RecordOption {
                    name: option.name,
                    value: given.clone(),
                    range: at,
                    origin: Origin::Argument,
                });
            }
        }
        if !ok {
            return None;
        }
        let null = null_value(&value);
        if let (true, Some(first), Some(last)) = (null, set.first(), set.last()) {
            self.report(
                first.cover(*last),
                format!("A `NULL` argument of {function} leaves unset each channel that shows it, so it takes no option in `{}(...)`", channel.name),
            )
            .help("give the argument a value, or leave out its options");
            return None;
        }
        // The record that the value carries, as a column's: the argument's title and options win
        // over its own, and it gives the rest of its title and of a column's options.
        let carried_record = (self.record_of(&lifting::channel_node(node, channel.name), scope))
            .map(|index| self.records[index].clone());
        let title = title.map_or_else(
            || self.inherited_title(carried_record.as_ref(), node, channel.name, &value, scope),
            Title::Value,
        );
        let under: Vec<_> = (carried_record.iter())
            .flat_map(Record::column_options)
            .filter(|option| !carried.iter().any(|own| own.name == option.name))
            .cloned()
            .collect();
        carried.extend(under);
        let field = carried_record
            .as_ref()
            .and_then(|carried| carried.field.clone())
            .or_else(|| field_of(&value));
        let record = self.new_record(function, title, carried, range, null);
        self.records[record].field = field;
        Some((value, record))
    }

    /// The wording of the title of `call`. Inside the body of a SQL function, no call wraps a
    /// title, since an argument's title is fixed at its call.
    fn wording(&self, call: &ast::CallExpr) -> Worded {
        let wording = (call.path().and_then(|path| path.names()))
            .filter(|names| names.len() == 1 && self.temp_function(names).is_none())
            .and_then(|names| self.library.get(&names[0]))
            .and_then(|function| function.wording);
        let (Some(wording), 0) = (wording, self.bodies) else {
            return Worded::Plain;
        };
        // A call whose clauses change what it summarizes, a window included, and `COUNT(*)`
        // are titled by their text.
        let Some(list) = call.arg_list() else {
            return Worded::Unclear;
        };
        let clauses = call.over_clause().is_some()
            || list.star_arg().is_some()
            || list.distinct_kw().is_some()
            || list.null_treatment().is_some()
            || list.order_by().is_some()
            || list.having_clause().is_some()
            || list.call_group_by().is_some()
            || list.call_limit().is_some()
            || list.call_where().is_some();
        if clauses {
            return Worded::Unclear;
        }
        match wording {
            Wording::Words(words) => Worded::Words(words.to_string()),
            Wording::Percentile => {
                let percentile = match list.arguments().nth(1) {
                    Some(ast::Argument::Arg(arg)) => arg.expr(),
                    _ => None,
                };
                let percentile = (percentile.as_ref())
                    .filter(|expr| matches!(expr, ast::Expr::Literal(_)))
                    .and_then(|expr| expr.syntax().text().to_string().trim().parse::<f64>().ok())
                    .filter(|p| (0.0..=1.0).contains(p));
                match percentile {
                    Some(p) => Worded::Words(percentile_words(p)),
                    None => Worded::Unclear,
                }
            }
        }
    }

    /// The title of the value `node` that a worded call wraps, when it is clear: a column by its
    /// name, and a worded call by its wording and its argument's title. `None` for another value,
    /// as arithmetic, whose call is titled by its text.
    fn text_title(&self, node: &ast::Expr) -> Option<String> {
        match node {
            ast::Expr::PathExpr(path) => path.path()?.names()?.last().cloned(),
            ast::Expr::ParenExpr(paren) => self.text_title(&paren.expr()?),
            _ => self.worded_title(node),
        }
    }

    /// The title of `node` when it is a worded call whose argument's title is clear, as "Average
    /// of weight" for `AVG(weight)`.
    pub(super) fn worded_title(&self, node: &ast::Expr) -> Option<String> {
        let ast::Expr::CallExpr(call) = node else {
            return None;
        };
        let Worded::Words(words) = self.wording(call) else {
            return None;
        };
        Some(format!(
            "{words} {}",
            self.text_title(&first_argument(call)?)?
        ))
    }

    fn inherited_title(
        &self,
        carried: Option<&Record>,
        node: &ast::Expr,
        channel: &str,
        value: &Expr,
        scope: Scope,
    ) -> Title {
        match carried.map(|record| &record.title) {
            None | Some(Title::Inherit) => {
                let is_nested_path = matches!(
                    super::selection_set::unparen(lifting::channel_node(node, channel)),
                    Some(ast::Expr::TupleExpr(_) | ast::Expr::StructExpr(_))
                ) && self.type_of(value, scope).is_some_and(|ty| {
                    matches!(ty, datafusion::arrow::datatypes::DataType::Struct(_))
                        && !avenger_chart::span::is_span(&ty)
                        && !avenger_chart::lump::is_lump(&ty)
                });
                if is_nested_path {
                    return Title::Inherit;
                }
                self.default_title(node, channel, value)
                    .map_or(Title::Absent, Title::Value)
            }
            Some(title) => title.clone(),
        }
    }

    /// The title of a channel that shows the value `value` of the syntax `node`, inside the
    /// channel function `channel` when it has one, as the lifting names a channel's column: a
    /// column by its name, another expression by its text, and no title for a literal.
    fn default_title(&self, node: &ast::Expr, channel: &str, value: &Expr) -> Option<Expr> {
        // A worded call, and a worded call in the argument that titles a call, as
        // `stack(SUM(v))`.
        let mut titled = lifting::channel_node(node, channel);
        // A constant or target can also be forwarded to a row parameter.
        if self.bodies == 0 && !matches!(value, Expr::Column(_)) {
            if let (Some(instance), Some((name, _))) = (
                self.instance,
                super::selection::single_name(&super::selection_set::unparen(titled.clone())?),
            ) {
                let component = self.instances[instance].definition.as_ref()?;
                if let Some(i) = component
                    .params
                    .iter()
                    .position(|p| !p.row && p.name.eq_ignore_ascii_case(&name))
                {
                    return self.bindings[instance].as_ref()?.titles[i].clone();
                }
            }
        }
        loop {
            if let Some(title) = self.worded_title(&titled) {
                return Some(Expr::Literal(ScalarValue::from(title), None));
            }
            match &titled {
                ast::Expr::CallExpr(call) => match self.titling_argument(call) {
                    Some(argument) => titled = argument,
                    None => break,
                },
                _ => break,
            }
        }
        let mut literal = value;
        while let Expr::Cast(cast) = literal {
            literal = &cast.expr;
        }
        let title = match value {
            _ if matches!(literal, Expr::Literal(..)) => return None,
            Expr::Column(column) => column.name.clone(),
            _ => lifting::channel_title(node, channel, &|call| self.titling_argument(call)),
        };
        Some(Expr::Literal(ScalarValue::from(title), None))
    }

    fn new_record(
        &mut self,
        function: &str,
        title: Title,
        options: Vec<RecordOption>,
        range: TextRange,
        null: bool,
    ) -> usize {
        self.records.push(Record {
            function: function.to_string(),
            title,
            options,
            field: None,
            range,
            taken: false,
            null,
            misfits: Vec::new(),
            parents: Vec::new(),
        });
        self.records.len() - 1
    }

    /// The record that every one of `records` agrees on, the records of a column in the inputs
    /// of a set operation or the branches of a pipe `CASE`: a record with the same title and the
    /// same options, which stands for them, or `None` when an input carries none or another.
    pub(super) fn agreed_record(&mut self, records: &[Option<usize>]) -> Option<usize> {
        let records: Option<Vec<usize>> = records.iter().copied().collect();
        let mut records = records?;
        records.dedup();
        let (&first, rest) = records.split_first()?;
        if rest.is_empty() {
            return Some(first);
        }
        let same = |a: &Record, b: &Record| {
            a.title == b.title
                && a.field == b.field
                && a.null == b.null
                && a.options.len() == b.options.len()
                && (a.options.iter().zip(&b.options))
                    .all(|(a, b)| a.name == b.name && a.value == b.value && a.origin == b.origin)
        };
        let agreed = &self.records[first];
        if !rest.iter().all(|&other| same(agreed, &self.records[other])) {
            return None;
        }
        let mut record = agreed.clone();
        record.taken = false;
        record.misfits = Vec::new();
        record.parents = records;
        self.records.push(record);
        Some(self.records.len() - 1)
    }

    /// The records of their own that `index` stands for: itself, or the roots of its parents.
    fn roots(&self, index: usize) -> Vec<usize> {
        match self.records[index].parents.as_slice() {
            [] => vec![index],
            parents => parents
                .iter()
                .flat_map(|&parent| self.roots(parent))
                .collect(),
        }
    }

    /// The record of a parameter that a call of `function` at `range` leaves out with a `NULL`
    /// default, which leaves unset each mark channel that shows the parameter.
    pub(super) fn null_record(&mut self, function: &str, range: TextRange) -> usize {
        self.new_record(function, Title::Absent, Vec::new(), range, true)
    }

    /// The options of the column `name`, planned from `description` and `channel`, the syntax of
    /// the options of a channel function that its `OPTIONS (...)` sets, as `column_option` plans
    /// each.
    pub(super) fn column_options(
        &mut self,
        name: &str,
        description: Option<String>,
        channel: &[(&'static str, ast::Expr)],
    ) -> ColumnOptions {
        let mut title = None;
        let mut options = Vec::new();
        for (option, value) in channel {
            match (*option, self.column_option(option, value)) {
                (_, None) => {}
                ("title", planned) => title = planned,
                (_, Some(planned)) => options.push((*option, planned)),
            }
        }
        ColumnOptions {
            name: name.to_string(),
            description,
            title,
            options,
        }
    }

    /// The value `value` of the option `option` in the `OPTIONS (...)` of a column, planned: a
    /// constant that the option of a channel function of its name takes. Another value is an
    /// error at the value, and `None`, which leaves the option unset.
    pub(super) fn column_option(&mut self, option: &str, value: &ast::Expr) -> Option<Expr> {
        let param = self.library.column_options().param_named(option);
        if let Some(message) = param.and_then(|param| self.unaccepted(param, value)) {
            self.error(value.syntax().text_range(), message);
            return None;
        }
        let empty = DFSchema::empty();
        let planned = self.expr(value, Scope::constant(&empty, "the OPTIONS of a column"))?;
        if planned
            .exists(|expr| Ok(matches!(expr, Expr::Placeholder(_))))
            .unwrap_or(false)
        {
            self.report(
                value.syntax().text_range(),
                format!("The option `{option}` of a column takes a constant, and a variable or a query parameter can change"),
            )
            .help("write the value in the channel function of a mark, which takes a variable");
            return None;
        }
        Some(planned)
    }

    /// The record of the column of `options`, read at `range`, when its options set a title or
    /// an option of a channel function.
    pub(super) fn column_record(
        &mut self,
        options: Option<&ColumnOptions>,
        range: TextRange,
    ) -> Option<usize> {
        let options =
            options.filter(|options| options.title.is_some() || !options.options.is_empty())?;
        let carried = (options.options.iter())
            .map(|(name, value)| RecordOption {
                name,
                value: value.clone(),
                range,
                origin: Origin::Column,
            })
            .collect();
        Some(self.new_record(
            &options.name,
            options.title.clone().map_or(Title::Inherit, Title::Value),
            carried,
            range,
            false,
        ))
    }

    /// The record of a column whose own options are `own`, read at `range`, over `carried`, the
    /// record of the value that it holds: its own title and options win, and the carried record
    /// gives the rest of a column's title and options.
    pub(super) fn merged_record(
        &mut self,
        own: &ColumnOptions,
        carried: Option<usize>,
        range: TextRange,
    ) -> Option<usize> {
        if own.title.is_none() && own.options.is_empty() {
            return carried;
        }
        let merged = own.clone().over(self.carried_options(carried));
        let index = self.column_record(Some(&merged), range)?;
        if own.title.is_none() && carried.is_some_and(|i| self.records[i].title == Title::Absent) {
            self.records[index].title = Title::Absent;
        }
        Some(index)
    }

    /// The options that a definition stores for `col`, a column of the query of a view or a
    /// table: its description, and the title and the options of a column that its record holds.
    /// The options of an argument, which a data script has none of, are not a column's.
    pub(super) fn stored_options(&self, col: &Col) -> ColumnOptions {
        ColumnOptions {
            name: col.name.clone(),
            description: col.description.as_deref().map(String::from),
            ..self.carried_options(col.record)
        }
    }

    /// The title and the options of a column that `record` holds, without a name or a
    /// description.
    fn carried_options(&self, record: Option<usize>) -> ColumnOptions {
        let record = record.map(|index| &self.records[index]);
        ColumnOptions {
            title: record.and_then(Record::title_value),
            options: (record.iter())
                .flat_map(|record| record.column_options())
                .map(|option| (option.name, option.value.clone()))
                .collect(),
            ..ColumnOptions::default()
        }
    }

    /// The record of the parameter `name` of the body that the pass plans.
    pub(super) fn param_record(&self, name: &str) -> Option<usize> {
        (self.param_records.iter())
            .find(|(param, _)| param.eq_ignore_ascii_case(name))
            .map(|(_, record)| *record)
    }

    /// The value of option `name` (such as `"scale"`) carried by `record`, if any.
    pub(super) fn record_option(&self, record: usize, name: &str) -> Option<&Expr> {
        self.records.get(record).and_then(|r| {
            r.options
                .iter()
                .find(|opt| opt.name.eq_ignore_ascii_case(name))
                .map(|opt| &opt.value)
        })
    }

    /// Marks `record` and its roots as consumed so `check_records` does not report unused options.
    pub(super) fn mark_record_taken(&mut self, record: usize) {
        for root in self.roots(record) {
            self.records[root].taken = true;
        }
    }

    /// Captures the carried `(x, y)` axis records of a `rasterize(...)` call so later
    /// `r.x_domain` / `r.y_domain` references inherit the same title and scale options.
    pub(super) fn raster_axes_of(
        &mut self,
        node: &ast::Expr,
        scope: Scope,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let ast::Expr::CallExpr(call) = node else {
            return None;
        };
        let names = call.path()?.names()?;
        let is_geo =
            matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case("geo_rasterize"));
        if (!is_geo
            && !matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case("rasterize")))
            || self.temp_function(&names).is_some()
        {
            return None;
        }
        let (x_key, y_key) = if is_geo {
            ("longitude", "latitude")
        } else {
            ("x", "y")
        };
        let mut x_rec = None;
        let mut y_rec = None;
        for arg in call.arg_list()?.arguments() {
            if let ast::Argument::NamedArg(named) = arg {
                let Some(arg_name) = named.name_ref().and_then(|n| n.text()) else {
                    continue;
                };
                let Some(expr) = named.expr() else {
                    continue;
                };
                if arg_name.eq_ignore_ascii_case(x_key) {
                    x_rec = self.record_of(&expr, scope);
                } else if arg_name.eq_ignore_ascii_case(y_key) {
                    y_rec = self.record_of(&expr, scope);
                }
            }
        }
        (x_rec.is_some() || y_rec.is_some()).then_some((x_rec, y_rec))
    }

    fn raster_axis_record(&self, col_name: &str, field_name: &str, scope: Scope) -> Option<usize> {
        let is_x = field_name.eq_ignore_ascii_case("x_domain")
            || field_name.eq_ignore_ascii_case("longitude_domain");
        let is_y = field_name.eq_ignore_ascii_case("y_domain")
            || field_name.eq_ignore_ascii_case("latitude_domain");
        if !is_x && !is_y {
            return None;
        }
        let col = scope.columns.iter().find(|col| col.named(col_name))?;
        let &(x_rec, y_rec) = self.raster_axis_records.get(&col.column)?;
        if is_x {
            x_rec
        } else {
            y_rec
        }
    }

    /// The record that the value `node` carries in `scope`, as the module describes.
    pub(super) fn record_of(&mut self, node: &ast::Expr, scope: Scope) -> Option<usize> {
        match node {
            ast::Expr::ParenExpr(paren) => self.record_of(&paren.expr()?, scope),
            ast::Expr::CastExpr(cast) => self.record_of(&cast.expr()?, scope),
            ast::Expr::FieldExpr(field) => {
                let field_name = field.name_ref()?.text()?;
                let ast::Expr::PathExpr(base) = field.expr()? else {
                    return None;
                };
                let names = base.path()?.names()?;
                let [col_name] = names.as_slice() else {
                    return None;
                };
                self.raster_axis_record(col_name, &field_name, scope)
            }
            ast::Expr::PathExpr(path) => {
                let names = path.path()?.names()?;
                // A parameter, before a column, as `path` resolves a name.
                if !self.group_rows_param(&names[0]) && self.param_arg(&names[0]).is_some() {
                    return match names.as_slice() {
                        [name] => self.param_record(name),
                        _ => None,
                    };
                }
                let column = match names.as_slice() {
                    [name] => (scope.columns.iter()).find(|col| col.named(name)),
                    [var, name] => (scope.vars.iter())
                        .find(|range_var| range_var.name.eq_ignore_ascii_case(var))
                        .and_then(|range_var| {
                            (range_var.columns.iter()).find(|col| col.named(name))
                        }),
                    _ => None,
                };
                if let Some(col) = column {
                    return col.record;
                }
                if let [col_name, field_name] = names.as_slice() {
                    if let Some(rec) = self.raster_axis_record(col_name, field_name, scope) {
                        return Some(rec);
                    }
                }
                if names.len() == 1 && self.measure_param(&names[0]).is_some() {
                    return self.param_record(&names[0]);
                }
                None
            }
            ast::Expr::CallExpr(call) => {
                let names = call.path()?.names()?;
                let [name] = names.as_slice() else {
                    return None;
                };
                if self.temp_function(&names).is_some() {
                    return None;
                }
                let keeps_scale = self.library.get(name)?.keeps_scale;
                let wording = self.wording(call);
                if !keeps_scale && !matches!(wording, Worded::Words(_)) {
                    return None;
                }
                let argument = first_argument(call)?;
                let inner = self.record_of(&argument, scope)?;
                let record = self.records[inner].clone();
                // The wrapped title of a worded call whose argument's title is clear, and no title
                // of another worded call, with the options of a call that keeps its scale.
                let title = match wording {
                    Worded::Plain => return Some(inner),
                    Worded::Unclear => None,
                    Worded::Words(words) => {
                        let title = match &record.title {
                            Title::Value(title) => title_text(title),
                            Title::Inherit => self.text_title(&argument),
                            Title::Absent => None,
                        };
                        title.map(|title| format!("{words} {title}"))
                    }
                };
                if title.is_none() && !keeps_scale {
                    return None;
                }
                let (options, parents) = match keeps_scale {
                    true => (record.options, vec![inner]),
                    false => (Vec::new(), Vec::new()),
                };
                self.records.push(Record {
                    title: title.map_or(Title::Inherit, |title| {
                        Title::Value(Expr::Literal(ScalarValue::from(title), None))
                    }),
                    options,
                    taken: false,
                    misfits: Vec::new(),
                    parents,
                    ..record
                });
                Some(self.records.len() - 1)
            }
            _ => None,
        }
    }

    /// The planned argument `planned` of the channel `channel` of a mark, whose syntax is `value`,
    /// with the title and the options of its value's record in its channel function, when the
    /// channel takes a title and its value carries a record, or with the title of a worded call
    /// without a record, which it also gives when the mark sets no title of its own.
    pub(super) fn with_record(
        &mut self,
        value: &ast::Expr,
        channel: &str,
        planned: Expr,
        mark: &str,
        scope: Scope,
    ) -> (Expr, Option<String>) {
        let function = avenger_chart::functions::channel_function(channel);
        let is_direct = match function {
            None => true,
            Some(function) => avenger_chart::functions::mark(mark)
                .is_some_and(|m| m.coord.direct_position(function.channel)),
        };
        if is_direct {
            let node = lifting::channel_node(value, channel);
            let fielded = self.fielded(&node);
            if let Some(index) = self.record_of(&node, scope) {
                if self.records[index].null {
                    return (Expr::Literal(ScalarValue::Null, None), None);
                }
                if let (Some(name), Some(field)) = (fielded, self.records[index].field.clone()) {
                    if !name.eq_ignore_ascii_case(&field) {
                        return (kind::wrap_selection_field(planned, field), None);
                    }
                }
            }
            return (planned, None);
        }
        let Some(function) = function else {
            return (planned, None);
        };
        let Some(title_at) = (function.options.iter()).position(|option| option.name == "title")
        else {
            return (planned, None);
        };
        // The record of the value, or the title of the record of the argument that titles a call
        // of the value, as `stack(y)` is titled by `y`.
        // A value without a record that a worded call titles, as `AVG(weight)`, takes the
        // worded title alone.
        let mut node = lifting::channel_node(value, channel);
        let fielded = self.fielded(&node);
        let mut title_only = false;
        let found = loop {
            if let Some(record) = self.record_of(&node, scope) {
                break Ok(record);
            }
            if let Some(title) = self.worded_title(&node) {
                break Err(title);
            }
            let ast::Expr::CallExpr(call) = &node else {
                return (planned, None);
            };
            let Some(argument) = self.titling_argument(call) else {
                return (planned, None);
            };
            node = argument;
            title_only = true;
        };
        // Direct coordinates have no axis to title. Preserve an omitted argument,
        // but leave explicit scale options for check_records to diagnose if unused.
        if avenger_chart::functions::mark(mark)
            .is_some_and(|m| m.coord.direct_position(function.channel))
        {
            if !title_only && found.is_ok_and(|index| self.records[index].null) {
                return (Expr::Literal(ScalarValue::Null, None), None);
            }
            return (planned, None);
        }
        let (inner, mut options) = match (kind::channel_function(&planned), &planned) {
            (Some(own), Expr::ScalarFunction(call)) if own.name == function.name => {
                let mut options: Vec<Option<Expr>> = (call.args[1..].iter())
                    .map(|option| (!is_null(option)).then(|| option.clone()))
                    .collect();
                options.resize(function.options.len(), None);
                (call.args[0].clone(), options)
            }
            _ => (planned, vec![None; function.options.len()]),
        };
        let index = match found {
            Ok(record) => record,
            Err(title) => {
                let given = options[title_at].is_none();
                options[title_at]
                    .get_or_insert(Expr::Literal(ScalarValue::from(title.clone()), None));
                return (
                    channel_call(function, inner, options),
                    given.then_some(title),
                );
            }
        };
        let record = self.records[index].clone();
        // A `NULL` argument leaves the channel unset, as a mark's own `NULL` channel is.
        if record.null && !title_only {
            return (Expr::Literal(ScalarValue::Null, None), None);
        }
        match record.title {
            Title::Inherit => {}
            Title::Absent => {
                options[title_at].get_or_insert_with(|| Expr::Literal(ScalarValue::from(""), None));
            }
            Title::Value(title) => {
                options[title_at].get_or_insert(title);
            }
        }
        // A select tool in the body tests the caller's column, which the rows of the body name
        // by the parameter.
        let field_at =
            (function.options.iter()).position(|option| option.name == "selection_field");
        if let (Some(name), Some(at), Some(field)) = (fielded, field_at, &record.field) {
            if !name.eq_ignore_ascii_case(field) {
                options[at].get_or_insert(Expr::Literal(ScalarValue::from(field.clone()), None));
            }
        }
        if !title_only {
            for option in &record.options {
                match (function.options.iter()).position(|own| own.name == option.name) {
                    Some(at) => {
                        if option.origin == Origin::Argument
                            && matches!(option.name, "scale" | "axis" | "legend")
                        {
                            match options[at].take() {
                                Some(default_expr) => {
                                    options[at] = Some(merge_option_call(
                                        option.name,
                                        default_expr,
                                        option.value.clone(),
                                    ));
                                }
                                None => options[at] = Some(option.value.clone()),
                            }
                        } else {
                            options[at].get_or_insert_with(|| option.value.clone());
                        }
                    }
                    // A mark's channel skips a column's option that it does not take.
                    None if option.origin == Origin::Column => {}
                    None => {
                        let misfit = (
                            format!(
                                "The argument of {} sets `{}`, which the channel `{channel}` of `{mark}(...)` in its body does not take",
                                record.function, option.name
                            ),
                            format!("`{}(...)` takes {}", function.name, option_list(function)),
                        );
                        for root in self.roots(index) {
                            let misfits = &mut self.records[root].misfits;
                            if !misfits.contains(&misfit) {
                                misfits.push(misfit.clone());
                            }
                        }
                    }
                }
            }
        }
        for root in self.roots(index) {
            self.records[root].taken |= !title_only;
        }
        (channel_call(function, inner, options), None)
    }

    /// The name that a selection through a channel whose value is `node` tests in place of the
    /// field of the value's record, when it tests that field: the value is a bare name, or a
    /// transform of the library that its first argument titles, as `bin(v)`, over one, and the
    /// rows of the mark name the column by it.
    fn fielded(&self, node: &ast::Expr) -> Option<String> {
        match node {
            ast::Expr::PathExpr(path) => path.path()?.names()?.pop(),
            ast::Expr::ParenExpr(paren) => self.fielded(&paren.expr()?),
            ast::Expr::CallExpr(call) => {
                let names = call.path()?.names()?;
                if self.temp_function(&names).is_some() {
                    return None;
                }
                self.fielded(&self.titling_argument(call)?)
            }
            _ => None,
        }
    }

    /// Reports the errors of `records`, the records that the arguments of a call made, after the
    /// call's body: each option that a mark's channel does not take, at its argument, and the
    /// options that no mark's channel took, at the options.
    pub(super) fn check_records(&mut self, records: &[usize]) {
        let records: Vec<Record> = (records.iter())
            .map(|&index| self.records[index].clone())
            .collect();
        for record in &records {
            for (message, help) in &record.misfits {
                self.report(record.range, message.clone())
                    .help(help.clone());
            }
        }
        for record in records.into_iter().filter(|record| !record.taken) {
            let own: Vec<&RecordOption> = (record.options.iter())
                .filter(|option| option.origin == Origin::Argument)
                .collect();
            let (Some(first), Some(last)) = (own.first(), own.last()) else {
                continue;
            };
            let names: Vec<String> = (own.iter())
                .map(|option| format!("`{}`", option.name))
                .collect();
            let (first, last) = (first.range, last.range);
            self.report(
                first.cover(last),
                format!(
                    "No mark's channel in the body of {} shows the argument, so it takes no {}",
                    record.function,
                    names.join(" or ")
                ),
            )
            .help("the options of an argument reach a mark's channel whose value is the parameter, a column of it, or a call that keeps its scale, as MIN(y)");
        }
    }
}

/// The field of `value` in a selection, as an argument of a call of a SQL function gives it: the
/// column's name, or the text of another value, and `None` for a constant.
fn field_of(value: &Expr) -> Option<String> {
    let reads = value
        .exists(|expr| Ok(matches!(expr, Expr::Column(_))))
        .unwrap_or(false);
    reads.then(|| crate::functions::declaration::column_name(value))
}

/// The `selection_field` of the planned channel `planned` of a mark, when its channel function
/// sets one to a string.
pub(super) fn planned_selection_field(planned: &Expr) -> Option<String> {
    if let (_, Some(field)) = kind::unwrap_selection_field(planned) {
        return Some(field.to_string());
    }
    let function = kind::channel_function(planned)?;
    let Expr::ScalarFunction(call) = planned else {
        return None;
    };
    let at = (function.options.iter()).position(|option| option.name == "selection_field")?;
    match call.args.get(at + 1)? {
        Expr::Literal(ScalarValue::Utf8(Some(field)), _) => Some(field.clone()),
        _ => None,
    }
}

fn merge_option_call(name: &str, default: Expr, over: Expr) -> Expr {
    let spec = avenger_chart::functions::constructor(name)
        .expect("scale, axis, and legend are constructors");
    Expr::ScalarFunction(ScalarFunction {
        func: Arc::new(ScalarUDF::new_from_impl(
            crate::functions::constructor::MergeOptionFunction::new(spec),
        )),
        args: vec![default, over],
    })
}

/// The channel function `function` of `value` with `options`, in the order of its options, up to
/// the last that it sets.
fn channel_call(
    function: &'static ChannelFunction,
    value: Expr,
    options: Vec<Option<Expr>>,
) -> Expr {
    let given = options
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |last| last + 1);
    let args = std::iter::once(value)
        .chain(
            options
                .into_iter()
                .take(given)
                .map(|option| option.unwrap_or(Expr::Literal(ScalarValue::Null, None))),
        )
        .collect();
    Expr::ScalarFunction(ScalarFunction {
        func: Arc::new(ScalarUDF::new_from_impl(kind::ChannelUdf::new(function))),
        args,
    })
}

/// The options of `function` in words.
fn option_list(function: &ChannelFunction) -> String {
    let names: Vec<String> = (function.options.iter())
        .map(|option| format!("`{}`", option.name))
        .collect();
    match names.as_slice() {
        [only] => only.clone(),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
        [] => "no option".to_string(),
    }
}

/// Whether `expr` is the `NULL` of an option that a call leaves unset.
fn is_null(expr: &Expr) -> bool {
    matches!(expr, Expr::Literal(ScalarValue::Null, _))
}

/// Whether `expr` is a `NULL` literal, of any type, or a cast of one.
pub(super) fn null_value(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(value, _) => value.is_null(),
        Expr::Cast(cast) => null_value(&cast.expr),
        Expr::TryCast(cast) => null_value(&cast.expr),
        _ => false,
    }
}

/// The range of each named argument of the call of the channel function `function` that `node`
/// is, inside its parentheses.
fn option_ranges(node: &ast::Expr, function: &ChannelFunction) -> Vec<(String, TextRange)> {
    let mut node = node.clone();
    while let ast::Expr::ParenExpr(paren) = &node {
        match paren.expr() {
            Some(inner) => node = inner,
            None => return Vec::new(),
        }
    }
    let ast::Expr::CallExpr(call) = &node else {
        return Vec::new();
    };
    let named = (call.path().and_then(|path| path.names())).is_some_and(
        |names| matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case(function.name)),
    );
    if !named {
        return Vec::new();
    }
    (call.arg_list().iter())
        .flat_map(|list| list.arguments())
        .filter_map(|argument| match argument {
            ast::Argument::NamedArg(arg) => {
                Some((arg.name_ref()?.text()?, arg.syntax().text_range()))
            }
            _ => None,
        })
        .collect()
}

/// The wording of the title of a call.
enum Worded {
    /// The call is titled by its text, and passes its argument's record on when it keeps its
    /// scale.
    Plain,
    /// The call wraps its argument's title in these words.
    Words(String),
    /// A worded call whose clauses change what it summarizes, which is titled by its text and
    /// passes no title on.
    Unclear,
}

/// The first argument of `call`, by place.
fn first_argument(call: &ast::CallExpr) -> Option<ast::Expr> {
    match call.arg_list()?.arguments().next()? {
        ast::Argument::Arg(arg) => arg.expr(),
        _ => None,
    }
}

/// The text of the string title `title`, or `None` for another value.
pub(super) fn title_text(title: &Expr) -> Option<String> {
    match title {
        Expr::Literal(value, _) => value.try_as_str().flatten().map(str::to_string),
        _ => None,
    }
}

/// The words of the percentile `p`, a fraction: "Median of" for 0.5, and its ordinal otherwise,
/// as "90th percentile of" for 0.9.
fn percentile_words(p: f64) -> String {
    // Rounded, as 0.07 * 100.0 is not 7.0.
    let percent = (p * 1e8).round() / 1e6;
    if percent == 50.0 {
        return "Median of".to_string();
    }
    let ordinal = match percent.fract() == 0.0 {
        true => {
            let n = percent as u64;
            let suffix = match (n % 10, n % 100) {
                (_, 11..=13) => "th",
                (1, _) => "st",
                (2, _) => "nd",
                (3, _) => "rd",
                _ => "th",
            };
            format!("{n}{suffix}")
        }
        false => format!("{percent}th"),
    };
    format!("{ordinal} percentile of")
}
