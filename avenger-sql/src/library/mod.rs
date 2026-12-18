//! The function library: GoogleSQL's functions, and avenger's own, mapped onto DataFusion.
//!
//! The pass resolves the name of each call against the [`Library`]. A [`Function`] documents
//! itself and each of its parameters, and declares its valid combinations of arguments as
//! [`Form`]s, typed as GoogleSQL types them, as in `SUBSTR(value: STRING, position: INT64[,
//! length: INT64]) -> STRING`. A call takes the form that its arguments fit at the least cost of
//! coercion, which [`form`] describes. The pass, the docs, and completion read the same forms.
//!
//! Each form has a mapping from its arguments, cast to the types of the form, to DataFusion:
//!
//! - a scalar function maps to an [`Expr`];
//! - an aggregate function maps to an [`AggregateUDF`] and its arguments, to which the pass adds
//!   the clauses of the call, such as `DISTINCT` and `ORDER BY`, or an `OVER` clause;
//! - a window function maps to a window function and its arguments, to which the pass adds the
//!   `OVER` clause.
//!
//! A parameter can take a date part, such as `MONTH` in `DATE_TRUNC(d, MONTH)`, which the pass
//! reads from the syntax as a [`DatePart`], not as an expression. A function that a call writes
//! as `SAFE.f(...)` returns `NULL` where `f` fails, when its mapping can tell.
//!
//! Each mapping follows GoogleSQL's result where DataFusion's function differs, as in `LOG(x, b)`,
//! the logarithm of `x` in the base `b`, and `WEEK`, whose weeks start on Sunday. Time zones
//! default to UTC, as in BigQuery. A function's notes name where avenger-sql differs from
//! GoogleSQL, as `SQRT(-1)` does, which returns `NaN` where GoogleSQL fails.

mod aggregate;
pub(crate) mod apply;
pub(crate) mod array;
pub(crate) mod avenger;

/// The item options that only make sense inside a flex or grid layout.
pub fn layout_only_option(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "flex_grow"
            | "flex_shrink"
            | "flex_basis"
            | "row"
            | "column"
            | "row_span"
            | "column_span"
            | "reserve"
    )
}
pub mod binding;
pub(crate) mod bitwise;
pub(crate) mod bucket;
mod bytes;
mod cast_string;
pub(crate) mod codec;
pub(crate) mod conditional;
pub mod context;
mod datetime;
mod datetime_format;
pub(crate) mod decimal;
mod encoding;
pub(crate) mod error;
pub mod form;
pub(crate) mod generate;
pub(crate) mod inference;
pub(crate) mod interval;
mod like;
pub(crate) mod match_recognize;
mod math;
pub(crate) mod nth;
mod numeric;
pub(crate) mod operator;
pub(crate) mod percentile;
pub(crate) mod random;
mod re2;
mod reference;
pub(crate) mod replace;
pub mod search;
pub mod standard;
mod statistics;
mod string;
mod string_format;
pub(crate) mod structure;
pub(crate) mod subquery;

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, OnceLock},
};

use datafusion::{
    arrow::datatypes::{DataType, FieldRef},
    common::{DFSchema, ScalarValue},
    logical_expr::{
        expr::NullTreatment, function::WindowUDFFieldArgs, AggregateUDF, Expr, ExprSchemable,
        WindowFunctionDefinition,
    },
};

pub use array::Subscript;
pub(crate) use cast_string::cast_to_string;
pub(crate) use datetime::extract;
pub use datetime::{DatePart, Weekday};
pub use form::{Accept, Arity, FormArg, Label, PartSet, Signature, Ty};
pub use reference::{constructor_entry, entry, examples, forms, reference};

use avenger_sql_syntax::FunctionRole;

use form::{Observed, Resolution};

/// What a call of a function computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FunctionKind {
    /// A value of each row.
    Scalar,
    /// A value of the rows of a group, or of a window with `OVER`.
    Aggregate,
    /// A value of each row over a window, with `OVER`.
    Window,
    /// The rows of a table, of a pipe `CALL` or of `FROM`.
    Table,
}

/// Where a function comes from: GoogleSQL, or avenger's marks, widgets, constructors, transforms,
/// and compositions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    GoogleSql,
    /// A mark of avenger-chart, an aggregate that builds a chart of the rows of its group.
    Mark,
    /// A constructor of avenger-chart, which returns a fragment of a chart's message and which only
    /// an argument of a chart function calls, by the name that the argument's parameter gives it,
    /// a channel function, which only the channel of its name calls, or `datum` or `value`.
    Constructor,
    /// A transform: `bin`, `timeunit`, `lump`, or `impute` of avenger-datafusion-transforms, or
    /// `stack` of the standard library.
    Transform,
    /// A composition of avenger-chart: an aggregate that composes the charts of a group, such as
    /// `facet_column`.
    Composition,
    /// A widget of avenger-chart, an aggregate that builds the chart of a widget over the rows of
    /// its group, such as `slider`.
    Widget,
    /// A component of the standard library, which draws in a cell or in `controls => [...]`.
    Component,
    /// A tool of the standard library, which draws over a plot through `tools => [...]`.
    Tool,
}

impl Family {
    /// Whether the functions of the family are chart functions, whose options the constructors
    /// build: marks, widgets, compositions, and constructors.
    pub fn is_chart(self) -> bool {
        matches!(
            self,
            Family::Mark
                | Family::Widget
                | Family::Composition
                | Family::Constructor
                | Family::Component
                | Family::Tool
        )
    }
}

impl FunctionKind {
    /// The role of a function of this kind, for highlighting.
    pub fn role(self) -> FunctionRole {
        match self {
            FunctionKind::Scalar => FunctionRole::Scalar,
            FunctionKind::Aggregate => FunctionRole::Aggregate,
            FunctionKind::Window => FunctionRole::Window,
            FunctionKind::Table => FunctionRole::Table,
        }
    }
}

/// A parameter of a function, which the forms of the function take by its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    /// What the parameter takes, what its values mean, and what omitting it does.
    pub doc: String,
    /// What a parameter of a chart function takes besides the type of its form: its constructors,
    /// which its form types as `BYTES` or `ANY`, and whether its strings are Typst markup. Empty
    /// for the other parameters.
    pub takes: Takes,
}

/// What a parameter of a chart function takes besides the type of its form: the strings of a
/// set, the types of its other values, and the constructors that build its option, by the names
/// that they take there.
///
/// A parameter takes a constructor named after itself, such as `scale => scale(...)`, the element
/// name of a repeated field for each element, such as `levels => [level(...)]`, and one level
/// down, a constructor named after a parameter of that constructor, such as `scale =>
/// pin(1000, position => 'low')`, which the analysis wraps in the parameter's own constructor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Takes {
    /// The strings of the set that the parameter takes, such as the types of a scale.
    pub strings: Vec<String>,
    /// The types of the other values that the parameter takes, such as `STRING` for the text of
    /// a title.
    pub values: Vec<Ty>,
    /// The constructors, each name once: the parameter's own, then those of the parameters of its
    /// own constructor, in their order.
    pub constructors: Vec<Builds>,
    /// The unique name of the parameter's own constructor, or of its elements', which wraps a
    /// constructor one level down.
    pub target: Option<String>,
    /// Whether a string of the parameter, or each string of its array, is Typst markup: it fills
    /// a field that the `markup` option of the chart format marks, by itself or as the shorthand
    /// of the parameter's message, as `subtitle => '...'` and `title => '...'` do. A title's
    /// markup reads as plain text when the title sets `syntax => 'plain'`.
    pub markup: bool,
    /// Whether a string of the parameter is a format pattern: it fills a field that the
    /// `format_pattern` option of the chart format marks, as `labels(format => ...)` does, or it is
    /// the format of a function such as `FORMAT_DATE`.
    pub format_pattern: bool,
    /// Whether a string of the parameter is a regular expression, as the pattern of
    /// `REGEXP_CONTAINS` is.
    pub regex: bool,
}

impl Takes {
    /// The constructor that the name `name` calls in the parameter.
    pub fn find(&self, name: &str) -> Option<&Builds> {
        (self.constructors.iter()).find(|builds| builds.name.eq_ignore_ascii_case(name))
    }
}

/// The parameter of a constructor that decides how the text engine reads the constructor's
/// strings of markup, and the string of its set that reads them as Typst: a constructor whose
/// `syntax` is anything but `'typst'`, such as `title('*A*', syntax => 'plain')` or
/// `syntax => 'plain_lines'`, holds plain text, and so do the strings of the constructors in its
/// call, such as the title's `subtitle(...)`. The analysis and the tools that find the strings of
/// markup by their syntax read this rule.
pub struct TextSyntax {
    pub param: &'static str,
    pub typst: &'static str,
}

/// The rule of [`TextSyntax`].
pub const TEXT_SYNTAX: TextSyntax = TextSyntax {
    param: "syntax",
    typst: "typst",
};

/// A constructor that a parameter takes: its name in the parameter, such as `log`, and its unique
/// name, such as `log_scale`, with the parameter of the parameter's own constructor that it fills
/// one level down, such as `pin` for `scale => pin(...)`, or `None` for the parameter's own
/// constructor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Builds {
    pub name: String,
    pub constructor: String,
    pub part: Option<String>,
    /// Whether the parameter takes an array of the constructor's fragments, as `tools` does.
    pub array: bool,
    /// The form of the constructor under its name in the parameter, without its result, such as
    /// `pin(value: ANY[, position => 'low' | 'mid' | 'high'])`.
    pub form: String,
}

/// The longest form of a function that a hover writes, in characters, and of a constructor in
/// the forms of a parameter. A longer form writes `name(...)`.
pub const FORM: usize = 100;

/// The forms of a parameter that takes constructors, from [`Param::forms`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forms {
    /// The lines of what the parameter takes, such as
    /// `pin => pin(value: ANY[, position => 'low' | 'mid' | 'high'])`: its strings, its other
    /// values, and its own constructor.
    pub lines: Vec<String>,
    /// The constructors one level down, which fill the parameters of its own constructor, as
    /// `("One level down", ["type(...)", ...])`.
    pub groups: Vec<(String, Vec<String>)>,
}

impl Forms {
    /// The forms as Markdown: the lines in a code block, then a list of the groups.
    pub fn markdown(&self) -> String {
        let lines = format!("```googlesql\n{}\n```", self.lines.join("\n"));
        match self.groups() {
            Some(groups) => format!("{lines}\n\n{groups}"),
            None => lines,
        }
    }

    /// The groups as a Markdown list, such as `- One level down: `type(...)`, ...`, or `None`
    /// without groups.
    pub fn groups(&self) -> Option<String> {
        let items: Vec<String> = (self.groups.iter())
            .map(|(label, constructors)| {
                let names: Vec<String> = constructors.iter().map(|c| format!("`{c}`")).collect();
                format!("- {label}: {}", names.join(", "))
            })
            .collect();
        (!items.is_empty()).then(|| items.join("\n"))
    }

    /// The forms in the words of an error, as ``` `scale => scale(...)`, or one level down
    /// `type(...)`, `domain(...)` ```.
    pub fn sentence(&self) -> String {
        let mut parts: Vec<String> = self.lines.iter().map(|line| format!("`{line}`")).collect();
        for (label, constructors) in &self.groups {
            let names: Vec<String> = constructors.iter().map(|c| format!("`{c}`")).collect();
            parts.push(format!("{} {}", label.to_lowercase(), names.join(", ")));
        }
        match parts.as_slice() {
            [rest @ .., last] if !rest.is_empty() => format!("{}, or {last}", rest.join(", ")),
            _ => parts.join(""),
        }
    }
}

impl Param {
    /// The forms of the parameter when it takes constructors: a line of its strings, at most
    /// `strings` of them and then `…` when `strings` is given, a line of its other values, and a
    /// line of its own constructor, with its full form when it is no longer than [`FORM`], else
    /// `name(...)`. The constructors one level down follow in a group, or as lines of their own
    /// when the parameter has no constructor of its own, as `tools` does.
    pub fn forms(&self, strings: Option<usize>) -> Option<Forms> {
        let takes = &self.takes;
        if takes.constructors.is_empty() {
            return None;
        }
        let name = &self.name;
        let mut lines = Vec::new();
        if !takes.strings.is_empty() {
            let shown = strings.unwrap_or(usize::MAX);
            let mut values: Vec<String> = (takes.strings.iter().take(shown))
                .map(|value| format!("'{value}'"))
                .collect();
            if takes.strings.len() > shown {
                values.push("…".to_string());
            }
            lines.push(format!("{name} => {}", values.join(" | ")));
        }
        if !takes.values.is_empty() {
            let values: Vec<String> = takes.values.iter().map(Ty::to_string).collect();
            lines.push(format!("{name} => {}", values.join(" | ")));
        }
        let own = takes
            .constructors
            .iter()
            .any(|builds| builds.part.is_none());
        let line = |builds: &Builds, full: bool| {
            let form = match full && builds.form.chars().count() <= FORM {
                true => builds.form.clone(),
                false => format!("{}(...)", builds.name),
            };
            match builds.array {
                true => format!("{name} => [{form}, ...]"),
                false => format!("{name} => {form}"),
            }
        };
        let mut down = Vec::new();
        for builds in &takes.constructors {
            match (&builds.part, own) {
                (None, _) => lines.push(line(builds, true)),
                (Some(_), false) => lines.push(line(builds, false)),
                (Some(_), true) => down.push(format!("{}(...)", builds.name)),
            }
        }
        let groups = match down.is_empty() {
            true => Vec::new(),
            false => vec![("One level down".to_string(), down)],
        };
        Some(Forms { lines, groups })
    }
}

/// An example of a call: a query or an expression, and its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Example {
    /// An expression, for a scalar function, or a pipe query.
    pub query: String,
    /// The result as GoogleSQL's literals write it, such as `'pple'` or `DATE '2024-05-17'`, or
    /// the rows of a query as a table.
    pub result: String,
}

/// Whether a clause of `OVER` is required, allowed, or forbidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Need {
    Required,
    Allowed,
    Forbidden,
}

/// The `OVER` clause that a call takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Over {
    /// No `OVER`: a scalar function, or an aggregate that only groups.
    Forbidden,
    /// An aggregate, which a call can also compute over a window, whose `OVER` takes an
    /// `ORDER BY` as `order_by` says, and a frame when `frame` holds.
    Optional { order_by: Need, frame: bool },
    /// A window function, whose `OVER` takes an `ORDER BY` as `order_by` says, and a frame when
    /// `frame` holds.
    Required { order_by: Need, frame: bool },
}

/// The clauses that a call of a function takes in its parentheses, and its `OVER`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Clauses {
    /// `*` in place of the arguments, as `COUNT(*)` takes.
    pub star: bool,
    pub distinct: bool,
    /// `IGNORE NULLS` and `RESPECT NULLS`.
    pub null_treatment: bool,
    pub order_by: bool,
    /// `HAVING MAX` and `HAVING MIN`, which compute an aggregate over the rows of the greatest or
    /// the least value of an expression.
    pub having: bool,
    /// `LIMIT n`, which keeps the first values of an aggregate in its order.
    pub limit: bool,
    /// The `WHERE` modifier, which selects the rows that an aggregate reads, with `OVER` too.
    pub where_modifier: bool,
    pub over: Over,
}

impl Clauses {
    const NONE: Clauses = Clauses {
        star: false,
        distinct: false,
        null_treatment: false,
        order_by: false,
        having: false,
        limit: false,
        where_modifier: false,
        over: Over::Forbidden,
    };
}

/// An argument of a call, which the pass plans by the kind of its parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Value(Expr),
    DatePart(DatePart),
}

/// Where an error of a call is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorAt {
    /// The call, or the function's name.
    Call,
    /// The argument at this index, in the order that the call writes its arguments.
    Arg(usize),
}

/// An error of a call of a function, at the call or at one of its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallError {
    pub at: ErrorAt,
    pub message: String,
    /// Whether the error is that no form of the function takes the types of the arguments.
    pub no_form: bool,
}

impl CallError {
    pub(crate) fn call(message: impl Into<String>) -> Self {
        Self {
            at: ErrorAt::Call,
            message: message.into(),
            no_form: false,
        }
    }

    fn arg(index: usize, message: impl Into<String>) -> Self {
        Self {
            at: ErrorAt::Arg(index),
            message: message.into(),
            no_form: false,
        }
    }
}

impl fmt::Display for CallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<datafusion::error::DataFusionError> for CallError {
    fn from(error: datafusion::error::DataFusionError) -> Self {
        CallError::call(error.to_string())
    }
}

pub(crate) fn is_by(name: &str) -> bool {
    name.eq_ignore_ascii_case("MIN_BY") || name.eq_ignore_ascii_case("MAX_BY")
}

/// The key that selects rows for an aggregate before it reads the payload.
#[derive(Clone, Debug)]
pub struct Having {
    pub max: bool,
    pub key: Expr,
}

/// What a mapping plans a call to.
#[derive(Clone, Debug)]
pub enum Planned {
    Scalar(Expr),
    Aggregate {
        func: Arc<AggregateUDF>,
        args: Vec<Expr>,
        /// An implicit `HAVING MIN` or `HAVING MAX` from the function signature.
        having: Option<Having>,
        /// The rows of the group that the aggregate reads, as `COUNTIF` reads the rows of its
        /// condition.
        filter: Option<Expr>,
        /// The type of the form's result, when it differs from the aggregate's, as `COUNT`
        /// returns an `INT64`. A mapping leaves it `None`, and [`Function::plan`] sets it from
        /// the form. The pass casts the aggregate's column to it after the aggregate.
        result: Option<DataType>,
    },
    Window {
        func: WindowFunctionDefinition,
        args: Vec<Expr>,
        /// The type of the form's result, when it differs from the function's, as `ROW_NUMBER`
        /// returns an `INT64`. A mapping leaves it `None`, and [`Function::plan`] sets it from
        /// the form. The pass casts the window's column to it after the window.
        result: Option<DataType>,
    },
}

impl From<Expr> for Planned {
    fn from(expr: Expr) -> Self {
        Planned::Scalar(expr)
    }
}

/// What a mapping knows of the place of its call.
#[derive(Clone, Copy, Debug)]
pub struct PlanContext<'a> {
    /// The schema of the input of the call, for the types of its arguments.
    pub schema: &'a DFSchema,
    /// The default time zone of the functions that take one.
    pub time_zone: &'a str,
    /// The default locale of the format and parse functions.
    pub locale: Option<&'a str>,
}

/// The arguments of a call, bound to the arguments of its form and cast to their types.
pub struct Call<'a> {
    /// The argument of each argument of the form, other than a repeated one, and the index at
    /// which the call writes it.
    slots: Vec<Option<(usize, Arg)>>,
    /// The arguments of the repeated argument of the form, with their indices.
    rest: Vec<(usize, Arg)>,
    resolution: Resolution,
    /// Whether the call writes `SAFE.` before the function's name.
    pub safe: bool,
    /// Whether the call's only argument is `*`, as in `COUNT(*)`.
    pub star: bool,
    /// `IGNORE NULLS` or `RESPECT NULLS`, when the call writes one.
    pub nulls: Option<NullTreatment>,
    pub context: PlanContext<'a>,
    /// The name of the function as the call writes it, which a constructor's errors give.
    pub name: String,
}

impl<'a> Call<'a> {
    /// The value of the form's argument at `index`, when the call gives one.
    pub(crate) fn value(&self, index: usize) -> Option<&Expr> {
        match self.slots.get(index)? {
            Some((_, Arg::Value(expr))) => Some(expr),
            _ => None,
        }
    }

    /// The value of the required argument at `index`, which binding guarantees.
    pub(crate) fn arg(&self, index: usize) -> Expr {
        self.value(index)
            .cloned()
            .expect("binding gives each required argument a value")
    }

    /// The date part of the form's argument at `index`.
    pub(crate) fn date_part(&self, index: usize) -> DatePart {
        match self.slots.get(index) {
            Some(Some((_, Arg::DatePart(part)))) => *part,
            _ => panic!("binding gives each date part argument a date part"),
        }
    }

    /// The date part of the optional argument at `index`, when the call gives it.
    pub(crate) fn optional_date_part(&self, index: usize) -> Option<DatePart> {
        match self.slots.get(index) {
            Some(Some((_, Arg::DatePart(part)))) => Some(*part),
            _ => None,
        }
    }

    /// The values of the repeated argument.
    pub(crate) fn rest(&self) -> Vec<Expr> {
        self.rest
            .iter()
            .filter_map(|(_, arg)| match arg {
                Arg::Value(expr) => Some(expr.clone()),
                Arg::DatePart(_) => None,
            })
            .collect()
    }

    /// An error at the value at `index` of the repeated argument.
    pub(crate) fn rest_error_at(&self, index: usize, message: impl Into<String>) -> CallError {
        match self.rest.get(index) {
            Some((at, _)) => CallError::arg(*at, message),
            None => CallError::call(message),
        }
    }

    /// The values of all the arguments of the form, in their order, with `None` for an omitted
    /// one.
    pub(crate) fn values(&self) -> Vec<Option<Expr>> {
        (0..self.slots.len())
            .map(|index| self.value(index).cloned())
            .collect()
    }

    /// The type that the form's type variable `var` takes for the call.
    pub(crate) fn key(&self, var: &str) -> Result<(), CallError> {
        self.var(var)
            .key(operator::text(&self.name))
            .map_err(CallError::call)
    }

    pub(crate) fn var(&self, var: &str) -> &Ty {
        self.resolution
            .vars
            .get(var)
            .expect("resolution gives each variable a type")
    }

    /// The type of `expr` in the call's input.
    pub(crate) fn type_of(&self, expr: &Expr) -> Result<DataType, CallError> {
        Ok(expr.get_type(self.context.schema)?)
    }

    /// An error at the argument at `index` of the form, or at the call when the call gives it no
    /// argument.
    pub(crate) fn error_at(&self, index: usize, message: impl Into<String>) -> CallError {
        match self.slots.get(index).and_then(|slot| slot.as_ref()) {
            Some((at, _)) => CallError::arg(*at, message),
            None => CallError::call(message),
        }
    }
}

type ValueMapping = Arc<dyn Fn(&Call) -> Result<Planned, CallError> + Send + Sync>;

/// The mapping of a form.
#[derive(Clone)]
enum Mapping {
    Values(ValueMapping),
    Lambda(array::lambda::Operation),
    Syntax,
    Zip,
    Fold,
    Apply,
}

/// A form of a function: its signature and its mapping.
#[derive(Clone)]
pub struct Form {
    pub signature: Signature,
    mapping: Mapping,
}

impl Form {
    pub(crate) fn lambda(&self) -> Option<array::lambda::Operation> {
        match self.mapping {
            Mapping::Lambda(op) => Some(op),
            Mapping::Syntax
            | Mapping::Values(_)
            | Mapping::Zip
            | Mapping::Fold
            | Mapping::Apply => None,
        }
    }
}

impl fmt::Debug for Form {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Form")
            .field("signature", &self.signature)
            .finish_non_exhaustive()
    }
}

/// A function of the library.
#[derive(Clone, Debug)]
pub struct Function {
    pub name: String,
    pub kind: FunctionKind,
    pub family: Family,
    /// One line, for completion lists.
    pub summary: String,
    /// What the function computes beyond what its parameters say: its result, its `NULL`s, and
    /// the edge cases of the whole call.
    pub description: String,
    /// Where avenger-sql differs from GoogleSQL.
    pub notes: Vec<String>,
    pub params: Vec<Param>,
    pub forms: Vec<Form>,
    pub clauses: Clauses,
    /// Whether a call can write `SAFE.` before the name.
    pub safe: bool,
    pub examples: Vec<Example>,
    /// In the channels of a mark call, the window of a call without `OVER`, or `None` for a
    /// function that needs one there too.
    pub default_window: Option<DefaultWindow>,
    /// Whether a mark's channel that holds a call takes the text of the call's first argument as
    /// the name of its column, as `bin(body_mass_g)` takes `body_mass_g`.
    pub titled_by_argument: bool,
    /// Whether a call gives a value on the scale of its first argument, as `MIN(y)` does, so the
    /// title and the options that the first argument carries from a call of a SQL function reach
    /// the channel of a mark that shows the call.
    pub keeps_scale: bool,
    /// The words that a call's title puts before the title of its first argument, as "Average
    /// of" for `AVG`, or `None` for a function whose calls are titled by their text.
    pub wording: Option<Wording>,
    /// The order of its window that a window function reads, which decides where the default
    /// orders of a mark call's windows apply.
    pub window_order: WindowOrder,
}

/// The words of the title of a call of a function that summarizes its first argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wording {
    /// Words before the argument's title, as "Average of".
    Words(&'static str),
    /// The words of a percentile, the second argument: "Median of" for 0.5, and the ordinal of
    /// the percentile otherwise, as "90th percentile of".
    Percentile,
}

/// The order of its window that a window function reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowOrder {
    /// No order: the function reads the rows of its frame as a set.
    #[default]
    None,
    /// Only the peers of the order, the rows that tie: `RANK` gives tied rows one rank.
    Peers,
    /// The order of the rows, as `ROW_NUMBER` and `LAG` do.
    Rows,
}

/// The window of a window function without `OVER` in the channels of a mark call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultWindow {
    /// `OVER ()`: the whole input of the `AGGREGATE`.
    Whole,
    /// `OVER position`: the groups and the position keys of the call.
    Position,
}

impl Function {
    /// Whether a call can supply its first argument before a dot.
    pub fn chainable(&self, receiver: Option<&DataType>) -> bool {
        if self.kind == FunctionKind::Table
            || matches!(
                self.name.as_str(),
                "REPLACE_FIELDS" | "GROUPING" | "selected"
            )
        {
            return false;
        }
        // Completion can rule out incompatible input types. Leave generic
        // inference, literal restrictions and the remaining slots to binding.
        let input = receiver.and_then(Ty::of_arrow);
        if self.name == "RANGE_BUCKET"
            && matches!(input, Some(Ty::Struct(_) | Ty::Array(_) | Ty::Chart))
        {
            return false;
        }
        self.forms.iter().any(|form| {
            let Some(arg) = form.signature.args.iter().find(|arg| !arg.named_only) else {
                return false;
            };
            if arg.writes {
                return false;
            }
            let target = match &arg.accept {
                Accept::Value(ty) | Accept::Const(ty) => ty,
                Accept::OneOf(_) => &Ty::String,
                _ => return false,
            };
            let Some(input) = &input else {
                return true;
            };
            match target {
                Ty::Var(name) => form
                    .signature
                    .vars
                    .iter()
                    .find(|(n, _)| n == name)
                    .is_none_or(|(_, choices)| {
                        choices.is_empty()
                            || choices
                                .iter()
                                .any(|t| form::coercion(input, true, t).is_some())
                    }),
                Ty::Array(_) => matches!(input, Ty::Array(_) | Ty::Null),
                Ty::Struct(_) => matches!(input, Ty::Struct(_) | Ty::Null),
                _ => form::coercion(input, true, target).is_some(),
            }
        })
    }

    fn new(name: &str, kind: FunctionKind, summary: &str, clauses: Clauses) -> Self {
        Self {
            name: name.to_string(),
            kind,
            family: Family::GoogleSql,
            summary: summary.to_string(),
            description: String::new(),
            notes: Vec::new(),
            params: Vec::new(),
            forms: Vec::new(),
            clauses,
            safe: false,
            examples: Vec::new(),
            default_window: None,
            titled_by_argument: false,
            keeps_scale: false,
            wording: None,
            window_order: WindowOrder::None,
        }
    }

    /// A scalar function, with its one-line summary.
    pub(crate) fn scalar(name: &str, summary: &str) -> Self {
        Self::new(name, FunctionKind::Scalar, summary, Clauses::NONE)
    }

    /// An aggregate function, which a call can also compute over a window.
    pub(crate) fn aggregate(name: &str, summary: &str) -> Self {
        let clauses = Clauses {
            having: true,
            where_modifier: true,
            over: Over::Optional {
                order_by: Need::Allowed,
                frame: true,
            },
            ..Clauses::NONE
        };
        Self::new(name, FunctionKind::Aggregate, summary, clauses)
    }

    /// A window function, whose `OVER` takes an `ORDER BY` as `order_by` says and a frame when
    /// `frame` holds.
    pub(crate) fn window(name: &str, summary: &str, order_by: Need, frame: bool) -> Self {
        let clauses = Clauses {
            over: Over::Required { order_by, frame },
            ..Clauses::NONE
        };
        Self::new(name, FunctionKind::Window, summary, clauses)
    }

    /// A table function, which a pipe `CALL` and `FROM` call.
    pub(crate) fn table(name: &str, summary: &str) -> Self {
        Self::new(name, FunctionKind::Table, summary, Clauses::NONE)
    }

    pub(crate) fn family(mut self, family: Family) -> Self {
        self.family = family;
        self
    }

    /// The window of a call without `OVER` in the channels of a mark call, and whether its
    /// channel's column takes the text of its first argument.
    pub(crate) fn in_marks(mut self, window: DefaultWindow, titled_by_argument: bool) -> Self {
        self.default_window = Some(window);
        self.titled_by_argument = titled_by_argument;
        self
    }

    /// Marks the function as one whose result is on the scale of its first argument.
    pub(crate) fn keeps_scale(mut self) -> Self {
        self.keeps_scale = true;
        self
    }

    /// The words of the title of a call, before the title of its first argument.
    pub(crate) fn worded(mut self, wording: Wording) -> Self {
        self.wording = Some(wording);
        self
    }

    /// The order of its window that the function reads.
    pub(crate) fn reads_order(mut self, order: WindowOrder) -> Self {
        self.window_order = order;
        self
    }

    /// What a call of the function computes, for highlighting: its family, or for a function of
    /// GoogleSQL, its kind.
    pub fn role(&self) -> FunctionRole {
        match self.family {
            Family::Mark => FunctionRole::Mark,
            Family::Constructor => FunctionRole::Constructor,
            Family::Transform => FunctionRole::Transform,
            Family::Composition => FunctionRole::Composition,
            Family::Widget => FunctionRole::Widget,
            Family::Component | Family::Tool => FunctionRole::Component,
            Family::GoogleSql => self.kind.role(),
        }
    }

    pub(crate) fn description(mut self, description: &str) -> Self {
        self.description = description.to_string();
        self
    }

    pub(crate) fn note(mut self, note: &str) -> Self {
        self.notes.push(note.to_string());
        self
    }

    pub(crate) fn param(mut self, name: &str, doc: &str) -> Self {
        self.params.push(Param {
            name: name.to_string(),
            doc: doc.to_string(),
            takes: Takes::default(),
        });
        self
    }

    /// A parameter whose string is a format pattern, as the format of `FORMAT_DATE` is.
    pub(crate) fn format_param(mut self, name: &str, doc: &str) -> Self {
        self = self.param(name, doc);
        self.params
            .last_mut()
            .expect("the parameter")
            .takes
            .format_pattern = true;
        self
    }

    /// A parameter whose string is a regular expression, as the pattern of `REGEXP_CONTAINS` is.
    pub(crate) fn regex_param(mut self, name: &str, doc: &str) -> Self {
        self = self.param(name, doc);
        self.params.last_mut().expect("the parameter").takes.regex = true;
        self
    }

    /// A parameter of a chart function, with what it takes besides the type of its form.
    pub(crate) fn chart_param(mut self, name: &str, doc: &str, takes: Takes) -> Self {
        self = self.param(name, doc);
        self.params.last_mut().expect("the parameter").takes = takes;
        self
    }

    /// An aggregate that takes no `WHERE` modifier.
    pub(crate) fn without_where(mut self) -> Self {
        self.clauses.where_modifier = false;
        self
    }

    /// An aggregate that takes no `OVER` clause and no `HAVING MAX` or `HAVING MIN`.
    pub(crate) fn without_window(mut self) -> Self {
        self.clauses.over = Over::Forbidden;
        self.clauses.having = false;
        self
    }

    /// An aggregate whose `OVER` takes only a `PARTITION BY`, and which takes no `HAVING MAX` or
    /// `HAVING MIN`, as GoogleSQL's `PERCENTILE_CONT`.
    pub(crate) fn whole_window(mut self) -> Self {
        self.clauses.over = Over::Optional {
            order_by: Need::Forbidden,
            frame: false,
        };
        self.clauses.having = false;
        self
    }

    /// Lets calls write `*` in place of the arguments, which fills the first argument.
    pub(crate) fn star(mut self) -> Self {
        self.clauses.star = true;
        self
    }

    pub(crate) fn distinct(mut self) -> Self {
        self.clauses.distinct = true;
        self
    }

    pub(crate) fn null_treatment(mut self) -> Self {
        self.clauses.null_treatment = true;
        self
    }

    pub(crate) fn order_by(mut self) -> Self {
        self.clauses.order_by = true;
        self
    }

    pub(crate) fn limit(mut self) -> Self {
        self.clauses.limit = true;
        self
    }

    /// Lets calls write `SAFE.` before the name.
    pub(crate) fn safe(mut self) -> Self {
        self.safe = true;
        self
    }

    pub(crate) fn example(mut self, query: &str, result: &str) -> Self {
        self.examples.push(Example {
            query: query.to_string(),
            result: result.to_string(),
        });
        self
    }

    /// Adds the form that `declaration` declares, as [`form`] describes, with its mapping.
    pub(crate) fn form<R: Into<Planned>>(
        self,
        declaration: &str,
        mapping: impl Fn(&Call) -> Result<R, CallError> + Send + Sync + 'static,
    ) -> Self {
        let signature =
            Signature::parse(declaration).unwrap_or_else(|error| panic!("{}: {error}", self.name));
        self.with_signature(signature, mapping)
    }

    /// A signature whose binder needs the original argument syntax.
    pub(crate) fn syntax_form(mut self, declaration: &str) -> Self {
        let signature =
            Signature::parse(declaration).unwrap_or_else(|error| panic!("{}: {error}", self.name));
        self.forms.push(Form {
            signature,
            mapping: Mapping::Syntax,
        });
        self
    }

    /// Adds the form of `signature`, with its mapping.
    pub(crate) fn with_signature<R: Into<Planned>>(
        mut self,
        signature: Signature,
        mapping: impl Fn(&Call) -> Result<R, CallError> + Send + Sync + 'static,
    ) -> Self {
        self.forms.push(Form {
            signature,
            mapping: Mapping::Values(Arc::new(move |call| mapping(call).map(Into::into))),
        });
        self
    }

    /// The forms as signature help shows them, each with the ranges of its arguments.
    pub fn signatures(&self) -> Vec<Label> {
        self.signatures_named(&self.name)
    }

    /// The forms under the name `name`, as a constructor's call writes it, each with the ranges of
    /// its arguments.
    pub fn signatures_named(&self, name: &str) -> Vec<Label> {
        if self.name == "REPLACE_FIELDS" {
            let input = "input: STRUCT";
            let value = "value AS field.path";
            let i = name.len() + 1;
            let j = i + input.len() + 2;
            return vec![Label {
                text: format!("{name}({input}, {value}, ...) -> STRUCT"),
                args: vec![i..i + input.len(), j..j + value.len()],
            }];
        }
        self.forms
            .iter()
            .map(|form| form.signature.label(name))
            .collect()
    }

    /// The parameter of the positional argument at `position` in the function's first form, or of
    /// its repeated argument past its positional ones.
    pub fn positional_param(&self, position: usize) -> Option<String> {
        let signature = &self.forms.first()?.signature;
        let index = (signature.positional().nth(position)).or_else(|| signature.repeated())?;
        Some(signature.args[index].param.clone())
    }

    /// Whether some form of the function binds arguments with the names `names`, `None` for a
    /// positional argument, in the order of a call, whatever their types.
    pub fn binds(&self, names: &[Option<String>]) -> bool {
        let args: Vec<(Option<String>, Arg)> = (names.iter())
            .map(|name| (name.clone(), Arg::Value(null())))
            .collect();
        self.check_names(&args).is_ok()
            && (self.forms.iter())
                .any(|form| bind(&self.name, &form.signature, &args, false).is_ok())
    }

    /// The parameter named `name`, without regard to case.
    pub fn param_named(&self, name: &str) -> Option<&Param> {
        self.params
            .iter()
            .find(|param| param.name.eq_ignore_ascii_case(name))
    }

    /// Whether the parameter `name` takes one value of a set in some form, as `null_category` of
    /// `lump` does.
    pub fn takes_one_of(&self, name: &str) -> bool {
        !self.values_of(name).is_empty()
    }

    /// The values of the sets that the parameter `name` takes in the forms, each once, in the
    /// order of the forms, and the strings of a parameter of a chart function that takes
    /// constructors.
    pub fn values_of(&self, name: &str) -> Vec<&str> {
        let mut values: Vec<&str> = (self.param_named(name).into_iter())
            .flat_map(|param| &param.takes.strings)
            .map(String::as_str)
            .collect();
        for arg in (self.forms.iter()).flat_map(|form| &form.signature.args) {
            if let (true, Accept::OneOf(set)) = (arg.param.eq_ignore_ascii_case(name), &arg.accept)
            {
                for value in set {
                    if !values.contains(&value.as_str()) {
                        values.push(value);
                    }
                }
            }
        }
        values
    }

    /// Whether the argument at `position`, or the one named `name`, takes a date part in some
    /// form, so the pass reads it as a date part, as `MONTH` in `DATE_TRUNC(d, MONTH)`.
    pub fn takes_date_part(&self, position: usize, name: Option<&str>) -> bool {
        self.forms.iter().any(|form| {
            let args = &form.signature.args;
            let arg = match name {
                Some(name) => args.iter().find(|arg| arg.param.eq_ignore_ascii_case(name)),
                None => (form.signature.positional().nth(position)).map(|index| &args[index]),
            };
            matches!(
                arg,
                Some(FormArg {
                    accept: Accept::Part(_),
                    ..
                })
            )
        })
    }

    /// Plans a call of the arguments `args`, in the order that the call writes them, each with
    /// its name when it is a named argument. `star` is a call of `*`, as in `COUNT(*)`, and
    /// `safe` a call of `SAFE.`.
    pub fn plan(
        &self,
        args: Vec<(Option<String>, Arg)>,
        star: bool,
        safe: bool,
        context: PlanContext,
    ) -> Result<Planned, CallError> {
        self.plan_resolved(args, star, safe, None, context)
            .map(|(planned, _)| planned)
    }

    /// Plans a call as [`Function::plan`] does, and returns the form that resolution picked,
    /// with the types to which it coerced the arguments. `nulls` is the call's `IGNORE NULLS` or
    /// `RESPECT NULLS`.
    pub fn plan_resolved(
        &self,
        args: Vec<(Option<String>, Arg)>,
        star: bool,
        safe: bool,
        nulls: Option<NullTreatment>,
        context: PlanContext,
    ) -> Result<(Planned, Resolved), CallError> {
        if safe && !self.safe {
            return Err(CallError::call(format!(
                "SAFE. doesn't apply to {}",
                self.name
            )));
        }
        if star && !self.clauses.star {
            return Err(CallError::call(format!("{} takes no `*`", self.name)));
        }
        self.check_names(&args)?;
        let observed = args
            .iter()
            .map(|(_, arg)| observe(arg, context.schema))
            .collect::<Result<Vec<_>, _>>()?;
        // The cheapest form that the arguments fit, or the reasons that none fits.
        let mut best: Option<(usize, Vec<usize>, Resolution)> = None;
        let mut failures = Vec::new();
        let mut unresolved = 0;
        for (index, form) in self.forms.iter().enumerate() {
            if !matches!(form.mapping, Mapping::Values(_)) {
                continue;
            }
            let binding = match bind(&self.name, &form.signature, &args, star) {
                Ok(binding) => binding,
                Err(error) => {
                    failures.push(error);
                    continue;
                }
            };
            let bound: Vec<(usize, Observed)> = (binding.iter().enumerate())
                .map(|(at, &arg)| (arg, observed[at].clone()))
                .collect();
            match form.signature.resolve(&bound) {
                Some(resolution) => {
                    if best
                        .as_ref()
                        .is_none_or(|(_, _, b)| resolution.cost < b.cost)
                    {
                        best = Some((index, binding, resolution));
                    }
                }
                None => unresolved += 1,
            }
        }
        let Some((index, binding, resolution)) = best else {
            return Err(self.no_form(failures, unresolved, &observed));
        };
        let form = &self.forms[index];
        let mut resolved = Resolved {
            form: index,
            args: (binding.iter().zip(&observed))
                .map(|(&slot, observed)| {
                    match (form.signature.arg_type(slot, &resolution), observed) {
                        (_, Observed::Part(part)) => part.name(),
                        (Some(Ty::Any), Observed::Value { ty: Ty::Null, .. }) => "INT64".into(),
                        (Some(Ty::Any), Observed::Value { ty, .. }) => ty.to_string(),
                        (Some(ty), _) => ty.to_string(),
                        (None, _) => "ANY".into(),
                    }
                })
                .collect(),
            result: form.signature.result_type(&resolution),
            enums: (binding.iter().enumerate())
                .filter_map(|(at, &slot)| {
                    let arg = &form.signature.args[slot];
                    matches!(arg.accept, Accept::OneOf(_)).then(|| (at, arg.param.clone()))
                })
                .collect(),
        };
        let mut call = self.call(form, args, &binding, resolution, star, safe, context)?;
        call.nulls = nulls;
        let Mapping::Values(mapping) = &form.mapping else {
            return Err(CallError::call("A lambda needs a body"));
        };
        let planned = mapping(&call)?;
        let planned = self.typed(form, &call, planned)?;
        if let Planned::Scalar(expr) = &planned {
            if resolved.result == Ty::Interval {
                resolved.result = Ty::of_arrow(&call.type_of(expr)?).unwrap_or(Ty::Interval);
            }
        }
        Ok((planned, resolved))
    }

    /// The error of an argument named `name`, which names no parameter. The error of `order` on a
    /// mark without the channel, such as a symbol, says that `ORDER BY` gives the draw order of its
    /// rows, and the error of an option of another kind of widget names the kinds that take it.
    pub(crate) fn unknown_parameter(&self, name: &str) -> String {
        let unknown = format!("{} has no parameter named `{name}`", self.name);
        if self.name == "layer" {
            let option = match name.to_ascii_lowercase().as_str() {
                "inset_x" => "coord => cartesian(inset_x => 7)",
                "inset_y" => "coord => cartesian(inset_y => 7)",
                "view_box" => "coord => canvas(view_box => [240, 120])",
                "coord" => "coord => cartesian(...) or coord => canvas(...)",
                _ => return unknown,
            };
            return format!("{unknown}. Set {option} on a mark inside the layer");
        }
        if self.family == Family::Mark
            && matches!(name.to_ascii_lowercase().as_str(), "inset_x" | "inset_y")
            && avenger_chart::functions::mark(&self.name)
                .is_some_and(|mark| mark.coord == avenger_chart::CoordKind::Cartesian)
        {
            return format!("{unknown}. Set coord => cartesian({name} => 7)");
        }
        if self.family == Family::Mark && name.eq_ignore_ascii_case("order") {
            return format!(
                "{unknown}: `order` orders the path of a line or an area, and the `ORDER BY` of \
                 the call gives the draw order of the rows, as in `{}(... ORDER BY k)`",
                self.name
            );
        }
        if self.family == Family::Widget {
            // An option of another kind of widget, such as the `comparison` of a slider.
            let takers: Vec<String> = (avenger_chart::functions::widgets().iter())
                .filter(|widget| {
                    (widget.params.iter()).any(|param| param.name.eq_ignore_ascii_case(name))
                })
                .map(|widget| format!("`{}`", widget.name))
                .collect();
            if let [rest @ .., last] = takers.as_slice() {
                let takers = match rest {
                    [] => last.clone(),
                    rest => format!("{} and {last}", rest.join(", ")),
                };
                return format!("{unknown}, which is an option of {takers}");
            }
        }
        unknown
    }

    /// Checks that every name of `args` names a parameter, and that the named arguments come
    /// after the positional ones.
    fn check_names(&self, args: &[(Option<String>, Arg)]) -> Result<(), CallError> {
        let mut named_seen = false;
        for (at, (name, _)) in args.iter().enumerate() {
            match name {
                None if named_seen => {
                    return Err(CallError::arg(
                        at,
                        "a positional argument comes before the named arguments",
                    ))
                }
                None => {}
                Some(name) => {
                    if matches!(self.name.as_str(), "BIT_AND" | "BIT_OR" | "BIT_XOR")
                        && name.eq_ignore_ascii_case("value")
                    {
                        return Err(CallError::arg(
                            at,
                            format!("{} takes its mask as a positional argument", self.name),
                        ));
                    }
                    if is_by(&self.name)
                        || matches!(
                            self.name.as_str(),
                            "CORR"
                                | "COVAR_POP"
                                | "COVAR_SAMP"
                                | "NTH_VALUE"
                                | "IEEE_DIVIDE"
                                | "IS_INF"
                                | "CBRT"
                                | "SAFE_ADD"
                                | "SAFE_SUBTRACT"
                                | "SAFE_MULTIPLY"
                                | "SAFE_NEGATE"
                                | "BIT_COUNT"
                        )
                    {
                        return Err(CallError::arg(
                            at,
                            format!("{} takes positional arguments only", self.name),
                        ));
                    }
                    named_seen = true;
                    if self.param_named(name).is_none() {
                        return Err(CallError::arg(at, self.unknown_parameter(name)));
                    }
                }
            }
        }
        Ok(())
    }

    /// The error of a call that fits no form: the error of binding, when every form fails at it
    /// the same way, or the forms and the types of the arguments. `failures` are the errors of
    /// binding, and `unresolved` the number of forms whose types the arguments don't fit.
    fn no_form(
        &self,
        failures: Vec<CallError>,
        unresolved: usize,
        observed: &[Observed],
    ) -> CallError {
        if let (0, Some(first)) = (unresolved, failures.first()) {
            if failures.iter().all(|error| error == first) || self.forms.len() == 1 {
                return first.clone();
            }
        }
        let types: Vec<String> = observed
            .iter()
            .map(|observed| match observed {
                Observed::Value { ty, .. } => ty.to_string(),
                Observed::Part(part) => part.name(),
            })
            .collect();
        CallError {
            no_form: true,
            ..CallError::call(format!(
                "no form of {} takes ({}); its forms are {}",
                self.name,
                types.join(", "),
                (self.signatures().into_iter())
                    .map(|label| label.text)
                    .collect::<Vec<_>>()
                    .join("; ")
            ))
        }
    }

    /// The call of `args` to `form`, with each value cast to its type in the form, after the
    /// checks of the arguments that take a literal, a set of strings, or a set of date parts.
    #[allow(clippy::too_many_arguments)]
    fn call<'a>(
        &self,
        form: &Form,
        args: Vec<(Option<String>, Arg)>,
        binding: &[usize],
        resolution: Resolution,
        star: bool,
        safe: bool,
        context: PlanContext<'a>,
    ) -> Result<Call<'a>, CallError> {
        let signature = &form.signature;
        let repeated = signature.repeated();
        let mut slots: Vec<Option<(usize, Arg)>> = vec![None; signature.args.len()];
        let mut rest = Vec::new();
        for (at, ((_, arg), slot)) in args.into_iter().zip(binding).enumerate() {
            let index = *slot;
            let form_arg = &signature.args[index];
            let arg = match arg {
                Arg::DatePart(part) => {
                    if let Accept::Part(set) = form_arg.accept {
                        if !set.contains(part) {
                            return Err(CallError::arg(
                                at,
                                format!(
                                    "{} takes {} as `{}`, not {}",
                                    self.name,
                                    set.names().join(", "),
                                    form_arg.param,
                                    part.name()
                                ),
                            ));
                        }
                    }
                    Arg::DatePart(part)
                }
                Arg::Value(expr) => {
                    match &form_arg.accept {
                        Accept::Const(_) if !matches!(expr, Expr::Literal(..)) => {
                            return Err(CallError::arg(
                                at,
                                format!("`{}` takes a literal", form_arg.param),
                            ))
                        }
                        // An explicit NULL must reach the array function.
                        Accept::OneOf(_)
                            if matches!(self.name.as_str(), "ARRAY_FIND" | "ARRAY_OFFSET")
                                && index == 2
                                && matches!(expr, Expr::Literal(ScalarValue::Null, _)) => {}
                        // A parameter's value is checked by the function that reads it, when
                        // the query runs.
                        Accept::OneOf(_) if is_parameter(&expr) => {}
                        Accept::OneOf(values) => {
                            let value = match &expr {
                                Expr::Literal(value, _) => value.try_as_str().flatten(),
                                _ => None,
                            };
                            if !value.is_some_and(|value| values.iter().any(|v| v == value)) {
                                let values: Vec<String> =
                                    values.iter().map(|v| format!("'{v}'")).collect();
                                return Err(CallError::arg(
                                    at,
                                    format!(
                                        "`{}` takes one of {}",
                                        form_arg.param,
                                        values.join(", ")
                                    ),
                                ));
                            }
                        }
                        _ => {}
                    }
                    let mut ty = signature.arg_type(index, &resolution);
                    // A concrete INTERVAL slot constrains the SQL type without
                    // erasing units. A shared T has already joined its inputs.
                    if let Accept::Value(want) = &signature.args[index].accept {
                        if want.has_general() {
                            if let Some(actual) = Ty::of_arrow(&expr.get_type(context.schema)?) {
                                ty = Some(want.join_intervals(&[&actual]));
                            }
                        }
                    }
                    Arg::Value(coerce(expr, ty, &context)?)
                }
            };
            match Some(index) == repeated {
                true => rest.push((at, arg)),
                false => slots[index] = Some((at, arg)),
            }
        }
        conform_layouts(
            &form.signature,
            &resolution,
            &mut slots,
            &mut rest,
            &context,
        )?;
        Ok(Call {
            slots,
            rest,
            resolution,
            safe,
            star,
            nulls: None,
            context,
            name: self.name.clone(),
        })
    }

    /// `planned` with the type of the form's result.
    fn typed(&self, form: &Form, call: &Call, planned: Planned) -> Result<Planned, CallError> {
        let want = form.signature.result_type(&call.resolution);
        // ARRAY_CONCAT_AGG collects a list of lists. Its finalizer restores
        // the exact input array type, including field metadata and duplicate
        // names. Casting the collection's result by name would lose both.
        if want == Ty::Any || self.name == "ARRAY_CONCAT_AGG" {
            return Ok(planned);
        }
        let differs = |ty: &DataType| {
            if form.signature.result == Ty::Interval
                && Ty::of_arrow(ty).is_some_and(|t| t.is_interval())
            {
                return false;
            }
            !exact(ty, &want)
        };
        let fields = |args: &[Expr]| -> Result<Vec<FieldRef>, CallError> {
            args.iter()
                .map(|arg| Ok(arg.to_field(call.context.schema)?.1))
                .collect()
        };
        Ok(match planned {
            Planned::Scalar(expr) => {
                let ty = call.type_of(&expr)?;
                match differs(&ty) {
                    true => Planned::Scalar(cast(expr, want.arrow())),
                    false => Planned::Scalar(expr),
                }
            }
            Planned::Aggregate {
                func,
                args,
                filter,
                having,
                ..
            } => {
                let ty = func.return_field(&fields(&args)?)?.data_type().clone();
                let result = differs(&ty).then(|| want.arrow());
                Planned::Aggregate {
                    func,
                    args,
                    filter,
                    having,
                    result,
                }
            }
            Planned::Window { func, args, .. } => {
                let inputs = fields(&args)?;
                let ty = match &func {
                    WindowFunctionDefinition::WindowUDF(udwf) => udwf
                        .field(WindowUDFFieldArgs::new(&inputs, &self.name))?
                        .data_type()
                        .clone(),
                    WindowFunctionDefinition::AggregateUDF(udaf) => {
                        udaf.return_field(&inputs)?.data_type().clone()
                    }
                };
                let result = differs(&ty).then(|| want.arrow());
                Planned::Window { func, args, result }
            }
        })
    }
}

/// What resolution knows of the argument `arg`.
fn observe(arg: &Arg, schema: &DFSchema) -> Result<Observed, CallError> {
    match arg {
        Arg::DatePart(part) => Ok(Observed::Part(*part)),
        Arg::Value(expr) => {
            let ty = expr.get_type(schema)?;
            let ty = observed_type(expr, &ty)
                .ok_or_else(|| CallError::call(format!("avenger-sql has no type for {ty}")))?;
            Ok(Observed::Value {
                ty,
                literal: matches!(expr, Expr::Literal(..)),
            })
        }
    }
}

/// The result `out` of an internal function of the arguments `args`: a scalar when every argument
/// is a scalar, and otherwise the array.
pub(crate) fn columnar(
    out: datafusion::arrow::array::ArrayRef,
    args: &[datafusion::logical_expr::ColumnarValue],
) -> datafusion::common::Result<datafusion::logical_expr::ColumnarValue> {
    use datafusion::logical_expr::ColumnarValue;
    match args
        .iter()
        .all(|arg| matches!(arg, ColumnarValue::Scalar(_)))
    {
        true if !out.is_empty() => Ok(ColumnarValue::Scalar(ScalarValue::try_from_array(&out, 0)?)),
        _ => Ok(ColumnarValue::Array(out)),
    }
}

/// The type of `expr`, of the Arrow type `ty`, as resolution sees it: the empty array literal `[]`
/// is an `ARRAY<NULL>`, which coerces to any array, as GoogleSQL's does, though its own type is
/// `ARRAY<INT64>`.
pub(crate) fn observed_type(expr: &Expr, ty: &DataType) -> Option<Ty> {
    // A struct constructor still has the argument expressions that
    // distinguish an empty array from an explicitly typed INT64 array.
    if let (Expr::ScalarFunction(f), DataType::Struct(fields)) = (expr, ty) {
        let stride = match f.name() {
            "named_struct" => 2,
            "struct" => 1,
            _ => return Ty::of_arrow(ty),
        };
        let mut result = Vec::new();
        for (i, field) in fields.iter().enumerate() {
            let child = f.args.get((i + 1) * stride - 1)?;
            let t = if crate::functions::composition::is_chart(field) {
                Ty::Chart
            } else {
                observed_type(child, field.data_type())?
            };
            result.push((field.name().clone(), t));
        }
        return Some(Ty::Struct(result));
    }
    if let Expr::Literal(ScalarValue::List(list), _) = expr {
        use datafusion::arrow::array::Array;
        if list.len() == 1 && list.value_length(0) == 0 && !list.is_null(0) {
            return Some(Ty::Array(Box::new(Ty::Null)));
        }
    }
    Ty::of_arrow(ty)
}

/// Give a bare [] the same representation as an explicitly typed empty
/// array. A list literal alone would be inferred as untyped again on inlining.
pub(crate) fn typed_empty(expr: &Expr, want: &Ty) -> Option<Expr> {
    if !matches!(want, Ty::Array(_)) {
        return None;
    }
    let Expr::Literal(ScalarValue::List(list), _) = expr else {
        return None;
    };
    use datafusion::arrow::array::Array;
    (list.len() == 1 && !list.is_null(0) && list.value_length(0) == 0).then(|| {
        cast(
            datafusion::functions_nested::expr_fn::make_array(Vec::new()),
            want.arrow(),
        )
    })
}

/// The empty array literal `[]`, an `ARRAY<INT64>`, which [`observed_type`] sees as an array of
/// any type.
pub(crate) fn empty_array() -> Expr {
    Expr::Literal(
        ScalarValue::List(ScalarValue::new_list_nullable(&[], &DataType::Int64)),
        None,
    )
}

/// The argument of `signature` that each argument of `args` binds to, or the error of binding.
fn bind(
    name: &str,
    signature: &Signature,
    args: &[(Option<String>, Arg)],
    star: bool,
) -> Result<Vec<usize>, CallError> {
    let form_args = &signature.args;
    let repeated = signature.repeated();
    let positional: Vec<usize> = signature.positional().collect();
    let mut filled = vec![false; form_args.len()];
    let mut binding = Vec::with_capacity(args.len());
    let mut next = 0;
    for (at, (arg_name, _)) in args.iter().enumerate() {
        let index = match arg_name {
            None => match (positional.get(next), repeated) {
                (Some(&index), _) => {
                    next += 1;
                    index
                }
                (None, Some(index)) => index,
                (None, None) => {
                    // The parameters that a call gives by name, as the parameters of a
                    // constructor after its first.
                    let named: Vec<String> = (form_args.iter())
                        .filter(|arg| arg.named_only)
                        .map(|arg| format!("`{} => ...`", arg.param))
                        .take(4)
                        .collect();
                    let count = match positional.len() {
                        0 => "no positional argument".to_string(),
                        1 => "1 positional argument".to_string(),
                        n => format!("{n} positional arguments"),
                    };
                    let others = match named.is_empty() {
                        true => String::new(),
                        false => format!(
                            ", and its other parameters by name, as {}",
                            named.join(", ")
                        ),
                    };
                    return Err(CallError::arg(at, format!("{name} takes {count}{others}")));
                }
            },
            Some(arg_name) => {
                let Some(index) = (0..form_args.len()).find(|&index| {
                    Some(index) != repeated && form_args[index].param.eq_ignore_ascii_case(arg_name)
                }) else {
                    return Err(CallError::arg(
                        at,
                        format!("this form of {name} takes no `{arg_name}`"),
                    ));
                };
                if filled[index] {
                    return Err(CallError::arg(
                        at,
                        format!(
                            "the parameter `{}` has two arguments",
                            form_args[index].param
                        ),
                    ));
                }
                index
            }
        };
        filled[index] = true;
        binding.push(index);
    }
    let star_fills = star && repeated != Some(0) && !form_args.is_empty();
    for (index, arg) in form_args.iter().enumerate() {
        if Some(index) != repeated
            && arg.arity == Arity::Required
            && !filled[index]
            && !(star_fills && index == 0)
        {
            return Err(CallError::call(format!(
                "{name} needs its argument `{}`",
                arg.param
            )));
        }
    }
    Ok(binding)
}

/// `expr` cast to the type `ty`, when its type is another.
fn coerce(expr: Expr, ty: Option<Ty>, context: &PlanContext) -> Result<Expr, CallError> {
    let Some(ty) = ty.filter(|ty| *ty != Ty::Any) else {
        return Ok(expr);
    };
    let current = expr.get_type(context.schema)?;
    if let Some(empty) = typed_empty(&expr, &ty) {
        return Ok(empty);
    }
    if exact(&current, &ty) {
        return Ok(expr);
    }
    if current.is_decimal() && ty == Ty::Float64 {
        return Ok(decimal::to_float(expr));
    }
    // A `NULL` of an array or a struct takes its type from the cast below.
    if ty.has_general() && current != DataType::Null {
        return Ok(structure::positional(expr, ty.arrow()));
    }
    Ok(cast(expr, ty.arrow()))
}

/// The values of `slots` and `rest`, the arguments of a call of `signature`, that take one type
/// variable, as `IF` takes its two results, cast to the Arrow type of its type in `resolution`
/// when they have two layouts of it, such as a host's `Utf8` and a literal's `Utf8View`: a plan
/// takes the layout of a `CASE` from its first result.
fn conform_layouts(
    signature: &Signature,
    resolution: &Resolution,
    slots: &mut [Option<(usize, Arg)>],
    rest: &mut [(usize, Arg)],
    context: &PlanContext,
) -> Result<(), CallError> {
    let repeated = signature.repeated();
    for (var, ty) in &resolution.vars {
        let takes = |index: usize| matches!(&signature.args[index].accept, Accept::Value(Ty::Var(name)) if name == var);
        let slotted = (slots.iter_mut().enumerate())
            .filter(|(index, _)| takes(*index))
            .filter_map(|(_, slot)| slot.as_mut().map(|(_, arg)| arg));
        let repeats = (rest.iter_mut())
            .filter(|_| repeated.is_some_and(takes))
            .map(|(_, arg)| arg);
        let mut values: Vec<&mut Expr> = (slotted.chain(repeats))
            .filter_map(|arg| match arg {
                Arg::Value(expr) => Some(expr),
                _ => None,
            })
            .collect();
        let arrows = (values.iter())
            .map(|value| value.get_type(context.schema))
            .collect::<Result<Vec<_>, _>>()?;
        if arrows.windows(2).all(|pair| pair[0] == pair[1]) {
            continue;
        }
        let arrow = ty.arrow();
        for (value, current) in values.iter_mut().zip(arrows) {
            if current != arrow {
                let taken = std::mem::replace(*value, Expr::Literal(ScalarValue::Null, None));
                **value = if ty.contains_struct() || ty.has_general() {
                    structure::positional(taken, arrow.clone())
                } else {
                    cast(taken, arrow.clone())
                };
            }
        }
    }
    Ok(())
}

/// Whether a value of the Arrow type `current` has the type `ty` as the library maps it to Arrow:
/// a scalar type exactly, as an `INT32` column isn't an `INT64` until a cast, bytes and strings of
/// any layout, and an array, a struct or an interval as its GoogleSQL type.
pub(crate) fn exact(current: &DataType, ty: &Ty) -> bool {
    match ty {
        // Bytes and strings of any layout are `BYTES` and `STRING` as they are: the charts and
        // fragments of avenger's functions keep their views and the extensions of their fields,
        // and a column keeps its layout, so an argument stays the column that an `ORDER BY` of
        // the call names, unless another argument of its type variable has another layout, as
        // `conform_layouts` casts them.
        Ty::Bytes | Ty::Chart => matches!(
            current,
            DataType::Binary | DataType::BinaryView | DataType::LargeBinary
        ),
        Ty::String => matches!(
            current,
            DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8
        ),
        Ty::Array(_) | Ty::Struct(_) | Ty::Interval | Ty::Any | Ty::Var(_) | Ty::Null => {
            Ty::of_arrow(current).as_ref() == Some(ty)
        }
        _ => *current == ty.arrow(),
    }
}

/// The form that resolution picked for a call: its index among the function's forms, the type to
/// which it coerced each argument, in the order of the call, and the type of its result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub form: usize,
    pub args: Vec<String>,
    pub result: Ty,
    /// The arguments that take one value of a set, as `offset => 'normalize'` of `stack`: their
    /// positions in the call and the names of their parameters.
    pub enums: Vec<(usize, String)>,
}

impl Resolved {
    /// The form as GoogleSQL's resolved tree writes it, such as `$add(DATE, INT64) -> DATE`.
    pub fn render(&self, name: &str) -> String {
        format!("{name}({}) -> {}", self.args.join(", "), self.result)
    }
}

/// GoogleSQL's functions and avenger's, by name, and the constructors of avenger's charts, which
/// only the arguments of a chart function take, by their unique names.
pub struct Library {
    functions: Vec<Function>,
    index: HashMap<String, usize>,
    /// The operators, by their names in GoogleSQL's resolved tree, such as `$add`.
    operators: HashMap<String, Function>,
    /// The Rust-implemented widget functions (`slider`, `range_slider`, `radio`, `checkboxes`,
    /// `checkbox`), exported by `avenger.controls` and reached only through an import, in
    /// declaration order.
    widgets: Vec<Function>,
    widget_index: HashMap<String, usize>,
    /// The constructors, by their unique names, such as `log_scale` and `scale.type`.
    constructors: HashMap<String, Function>,
    /// The places of each name of a constructor, such as ``pin => pin(...)` in `scale(...)``,
    /// the first places that a walk from the chart functions finds.
    places: HashMap<String, Vec<String>>,
    /// The constructors by the names that calls write, from [`Library::find_written`].
    written: std::collections::BTreeMap<String, Vec<(String, String)>>,
    /// The references of the standard modules other than the prelude, whose functions a call
    /// reaches only through an import, so [`Library::get`] does not find them.
    modules: Vec<standard::ModuleReference>,
    /// The owner of each argument of a call of a function outside the library.
    outside: Function,
    /// The owner of the options of a channel function in the `OPTIONS (...)` of a column.
    column_options: Function,
}

impl fmt::Debug for Library {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Library")
            .field("functions", &self.functions.len())
            .finish()
    }
}

impl Default for Library {
    fn default() -> Self {
        Self::new()
    }
}

impl Library {
    /// The library of every script, built once, which holds no state of a session.
    pub fn shared() -> &'static Library {
        static LIBRARY: OnceLock<Library> = OnceLock::new();
        LIBRARY.get_or_init(Library::new)
    }

    /// The library of GoogleSQL's functions and avenger's: the marks, widgets, compositions,
    /// `datum`, and `value` of avenger-chart, the transforms `bin`, `timeunit`, `lump`, and
    /// `impute`, and the entries of the prelude's functions, such as `stack`, with the
    /// constructors and the channel functions of avenger-chart apart from them.
    pub fn new() -> Self {
        let widgets = avenger::widget_functions();
        let widget_index = (widgets.iter().enumerate())
            .map(|(i, function)| (function.name.to_ascii_lowercase(), i))
            .collect();
        let mut library = Self {
            functions: Vec::new(),
            index: HashMap::new(),
            operators: (operator::operators().into_iter())
                .map(|function| (function.name.clone(), function))
                .collect(),
            widgets,
            widget_index,
            constructors: (avenger::constructors().into_iter())
                .map(|function| (function.name.clone(), function))
                .collect(),
            places: HashMap::new(),
            written: Default::default(),
            modules: Vec::new(),
            outside: avenger::outside(),
            column_options: avenger::column_options(),
        };
        for function in (aggregate::functions().into_iter())
            .chain(aggregate::window_functions())
            .chain([apply::function()])
            .chain(array::functions())
            .chain(conditional::functions())
            .chain(error::functions())
            .chain(datetime::functions())
            .chain(match_recognize::functions())
            .chain(math::functions())
            .chain([replace::function()])
            .chain(string::functions())
            .chain(avenger::functions())
            .chain(standard::functions())
        {
            library.add(function);
        }
        avenger::fill_forms(
            &mut library.functions,
            &mut library.widgets,
            &mut library.constructors,
        );
        library.modules = standard::module_references(&library.widgets, &library.constructors);
        library.places = library.find_places();
        library.written = library.find_written();
        library
    }

    /// The places of the names of the constructors: for each name, where a walk from the chart
    /// functions first finds a parameter that takes it, as ``pin => pin(...)` in `scale(...)``.
    /// The walk reaches the widgets after the other chart functions and their constructors, so
    /// an option that a widget shares with a scale, such as `pin`, names the scale first.
    fn find_places(&self) -> HashMap<String, Vec<String>> {
        let mut places: HashMap<String, Vec<String>> = HashMap::new();
        let mut seen = std::collections::HashSet::new();
        let mut queue: std::collections::VecDeque<(&Function, String)> = (self.functions.iter())
            .filter(|function| {
                function
                    .params
                    .iter()
                    .any(|p| !p.takes.constructors.is_empty())
            })
            .map(|function| (function, function.name.clone()))
            .collect();
        let mut widgets: Vec<(&Function, String)> = (self.widgets.iter())
            .filter(|function| {
                function
                    .params
                    .iter()
                    .any(|p| !p.takes.constructors.is_empty())
            })
            .map(|function| (function, function.name.clone()))
            .collect();
        loop {
            let Some((function, name)) = queue.pop_front() else {
                if widgets.is_empty() {
                    break;
                }
                queue.extend(widgets.drain(..));
                continue;
            };
            for param in &function.params {
                let own = param.takes.constructors.iter().any(|b| b.part.is_none());
                for builds in &param.takes.constructors {
                    if builds.part.is_some() && own {
                        continue;
                    }
                    let call = match builds.array {
                        true => format!("[{}(...)]", builds.name),
                        false => format!("{}(...)", builds.name),
                    };
                    let place = if param.name == "chart" {
                        format!("`{name}({call})`")
                    } else {
                        format!("`{} => {call}` in `{name}(...)`", param.name)
                    };
                    let list = places.entry(builds.name.to_ascii_lowercase()).or_default();
                    if list.len() < 3 && !list.contains(&place) {
                        list.push(place);
                    }
                    if seen.insert(builds.constructor.clone()) {
                        if let Some(constructor) = self.constructors.get(&builds.constructor) {
                            queue.push_back((constructor, builds.name.clone()));
                        }
                    }
                }
            }
        }
        places
    }

    /// The owner of each argument of a call of a function outside the library, such as a SQL
    /// function of the script, which takes the channel functions by the channels' names.
    pub fn outside(&self) -> &Function {
        &self.outside
    }

    /// The owner of the values of `title`, `scale`, `axis`, and `legend` in the `OPTIONS (...)` of
    /// a column, which take what the options of a channel function of their names take.
    pub fn column_options(&self) -> &Function {
        &self.column_options
    }

    /// Whether `function` is [`Library::outside`].
    pub fn is_outside(&self, function: &Function) -> bool {
        std::ptr::eq(function, &self.outside)
    }

    /// The Rust-implemented widget named `name`, without regard to case, exported by
    /// `avenger.controls`.
    pub fn widget(&self, name: &str) -> Option<&Function> {
        self.widget_index
            .get(&name.to_ascii_lowercase())
            .map(|&i| &self.widgets[i])
    }

    /// The Rust-implemented widget functions (`slider`, `range_slider`, `radio`, `checkboxes`,
    /// `checkbox`), in declaration order.
    pub fn widgets(&self) -> impl Iterator<Item = &Function> {
        self.widgets.iter()
    }

    /// The Rust-implemented built-in exported by the standard module `module` under `name`: a
    /// widget of `avenger.controls` or a tool constructor of `avenger.tools`.
    pub fn standard_builtin(&self, module: &[String], name: &str) -> Option<&Function> {
        let builtin = standard::builtin_in_module(module, name)?;
        self.widget(builtin.name)
            .or_else(|| self.constructor(builtin.name))
    }

    /// The constructors of avenger's charts, by their unique names, in no order.
    pub fn constructors(&self) -> impl Iterator<Item = &Function> {
        self.constructors.values()
    }

    /// The constructor with the unique name `name`, such as `log_scale` or `scale.type`, which
    /// an argument of a chart function calls by the name that its parameter gives it.
    pub fn constructor(&self, name: &str) -> Option<&Function> {
        self.constructors.get(name)
    }

    /// The places where a parameter of a chart function takes a constructor named `name`, such as
    /// ``pin => pin(...)` in `scale(...)``, or none when no constructor has the name.
    pub fn constructor_places(&self, name: &str) -> &[String] {
        (self.places.get(&name.to_ascii_lowercase())).map_or(&[], Vec::as_slice)
    }

    fn add(&mut self, function: Function) {
        let key = function.name.to_ascii_uppercase();
        assert!(
            !self.index.contains_key(&key),
            "the library has two functions named {}",
            function.name
        );
        self.index.insert(key, self.functions.len());
        self.functions.push(function);
    }

    /// The function named `name`, without regard to case.
    pub fn get(&self, name: &str) -> Option<&Function> {
        self.index
            .get(&name.to_ascii_uppercase())
            .map(|&index| &self.functions[index])
    }

    /// The operator named `name` in GoogleSQL's resolved tree, such as `$add` for `+`.
    pub fn operator(&self, name: &str) -> Option<&Function> {
        self.operators.get(name)
    }

    /// The functions of the library, in the order of their groups.
    pub fn functions(&self) -> impl Iterator<Item = &Function> {
        self.functions.iter()
    }

    /// The references of the standard modules other than the prelude, in the order of their
    /// paths in [`standard::MODULES`].
    pub fn modules(&self) -> &[standard::ModuleReference] {
        &self.modules
    }

    /// The reference of the standard module at the dotted path `path`, without case.
    pub fn module(&self, path: &str) -> Option<&standard::ModuleReference> {
        (self.modules.iter()).find(|module| module.path.eq_ignore_ascii_case(path))
    }

    /// The entries of the functions of the standard modules that a script reaches only through an
    /// import, each with its module, under their paths, as `avenger.distribution.mark_boxplot`.
    pub fn module_functions(
        &self,
    ) -> impl Iterator<Item = (&standard::ModuleReference, &Function)> {
        (self.modules.iter()).flat_map(|module| {
            module
                .functions
                .iter()
                .map(move |function| (module, function))
        })
    }
}

// --- Helpers of the mappings ---

pub(crate) fn lit_str(value: &str) -> Expr {
    Expr::Literal(ScalarValue::Utf8(Some(value.to_string())), None)
}

pub(crate) fn lit_i64(value: i64) -> Expr {
    Expr::Literal(ScalarValue::Int64(Some(value)), None)
}

pub(crate) fn lit_f64(value: f64) -> Expr {
    Expr::Literal(ScalarValue::Float64(Some(value)), None)
}

pub(crate) fn null() -> Expr {
    Expr::Literal(ScalarValue::Null, None)
}

pub(crate) use datafusion::logical_expr::cast;

/// `value`, or `NULL` when any of `args` is `NULL`, as GoogleSQL's functions return.
pub(crate) fn null_if_any_null(args: &[Expr], value: Expr) -> Expr {
    let any_null = (args.iter())
        .map(|arg| arg.clone().is_null())
        .reduce(|a, b| a.or(b));
    match any_null {
        Some(condition) => null_when(condition, value),
        None => value,
    }
}

/// `value`, or `NULL` when `condition` holds, for the `SAFE.` form of a function.
pub(crate) fn null_when(condition: Expr, value: Expr) -> Expr {
    datafusion::logical_expr::when(condition, null())
        .otherwise(value)
        .expect("a CASE of one branch")
}

/// Whether `expr` is a parameter of the plan: a placeholder, such as a script variable or a
/// query parameter, which the plan binds before it runs, or a cast of one, as the coercion of
/// an `INT64` variable to a `FLOAT64` option writes it.
pub(crate) fn is_parameter(expr: &Expr) -> bool {
    match expr {
        Expr::Placeholder(_) => true,
        Expr::Cast(cast) => is_parameter(&cast.expr),
        _ => false,
    }
}

#[cfg(test)]
fn check_empty_batch(
    udf: &datafusion::logical_expr::ScalarUDF,
    values: Vec<datafusion::common::ScalarValue>,
) {
    use datafusion::{
        arrow::datatypes::Field,
        logical_expr::{ColumnarValue, ScalarFunctionArgs},
    };
    let types = values.iter().map(|v| v.data_type()).collect::<Vec<_>>();
    let expected = udf.return_type(&types).unwrap();
    let result = udf
        .invoke_with_args(ScalarFunctionArgs {
            args: values.into_iter().map(ColumnarValue::Scalar).collect(),
            arg_fields: types
                .into_iter()
                .map(|ty| Arc::new(Field::new("", ty, true)))
                .collect(),
            number_rows: 0,
            return_field: Arc::new(Field::new("", expected.clone(), true)),
            config_options: Default::default(),
        })
        .unwrap();
    let ColumnarValue::Array(output) = result else {
        panic!("expected an empty array")
    };
    assert_eq!(output.data_type(), &expected);
    assert!(output.is_empty());
}
