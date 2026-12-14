//! The widget functions in DataFusion: an aggregate function for each widget function of
//! `avenger_chart::functions`, `slider`, `range_slider`, `radio`, `checkboxes`, and `checkbox`,
//! which builds the chart of one widget over the rows of its group.
//!
//! ```sql
//! DECLARE f SELECTION;
//!
//! FROM cars
//! |> AGGREGATE vconcat(range_slider(&f, year), checkboxes(&f, origin)) AS controls
//! ```
//!
//! A widget writes a clause of the selection of its target over its column, or sets the variable
//! of its target. Without `domain`, it fits its domain to its column in the rows of its group:
//! the least and the greatest value for a slider or a range slider, and the distinct values for a
//! radio group or a check box list.
//!
//! ```sql
//! DECLARE bins INT64 DEFAULT 20;
//!
//! FROM cars
//! |> AGGREGATE slider(&bins, domain => [5, 50], step => 5) AS controls
//! ```
//!
//! The registered function of a widget is a declaration, as the registered function of a mark
//! is: DataFusion's expression simplifier binds each call to an aggregate of its own, which
//! takes only the column of the call, so the errors of a call are planning errors. The analysis
//! passes the selection of the target as its name, a string, and the variable of the target as
//! [`variable_target`] writes it, with the placeholder of the variable.
//! A call whose arguments hold the placeholder of a variable stays a declaration until a run
//! binds the variable, as [`unbound`](super::unbound) tells, so the chart of the call declares the
//! variable with the value of the run, in the session that planned the call and where a plan
//! that bakes runs. The analysis passes the script's selections after the function's parameters.

use std::{
    collections::HashSet,
    hash::{Hash, Hasher},
    sync::Arc,
};

use datafusion::{
    arrow::{
        array::Array,
        datatypes::{DataType, Field, FieldRef},
    },
    common::{
        internal_err, plan_datafusion_err, plan_err,
        tree_node::{TreeNode, TreeNodeRecursion},
        Result, ScalarValue,
    },
    logical_expr::{
        expr::{AggregateFunction, ScalarFunction},
        function::{AccumulatorArgs, AggregateFunctionSimplification},
        simplify::SimplifyContext,
        Accumulator, AggregateUDF, AggregateUDFImpl, DocSection, Documentation,
        DocumentationBuilder, Expr, ExprSchemable, LogicalPlan, Signature, Volatility,
    },
};

use avenger_chart::{
    chart_field,
    functions::{ArgError, WidgetFunction},
};
use avenger_chart_datafusion::functions::{WidgetInstance, FORMAT_SYNTAXES};

use super::declaration::{column_name, constants, declared_selections};
use crate::library::Ty;

/// The documentation section of the widget functions.
const SECTION: DocSection = DocSection {
    include: true,
    label: "Chart Widgets",
    description: Some("Functions that build the widgets of avenger charts."),
};

/// The name of the first parameter of a widget function, which names what the widget writes.
pub(crate) const TARGET: &str = "target";

/// The name of the second parameter of a widget function, whose values the widget's clause
/// tests, and to whose values the widget fits its domain.
pub(crate) const COLUMN: &str = "column";

/// The target of a widget call: what its first argument names.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Target {
    /// The selection of the name.
    Selection(String),
    /// The variable `name`, with its value: its placeholder in the plan of the analysis, and a
    /// literal after a run binds it.
    Variable { name: String, value: Expr },
}

/// The target argument of a widget of the variable `name`, whose value `value` reads, the
/// placeholder of the variable: a struct of one field, whose name is the name of the variable and
/// whose value is its value. A run binds the placeholder, and the simplifier folds the struct to
/// a literal before it binds the call, so the chart of the call declares the variable with the
/// value of the run.
pub(crate) fn variable_target(name: &str, value: Expr) -> Expr {
    let name = Expr::Literal(ScalarValue::from(name), None);
    datafusion::functions::core::expr_fn::named_struct(vec![name, value])
}

/// The target that `expr`, the first argument of a widget call, names: the selection of a string,
/// or the variable of a struct of one field, as [`variable_target`] writes it and as the
/// simplifier folds it. `None` for another expression.
pub(crate) fn target_of(expr: &Expr) -> Option<Target> {
    match expr {
        Expr::Literal(
            ScalarValue::Utf8(Some(name))
            | ScalarValue::Utf8View(Some(name))
            | ScalarValue::LargeUtf8(Some(name)),
            _,
        ) => Some(Target::Selection(name.clone())),
        Expr::Literal(ScalarValue::Struct(fields), _) if fields.num_columns() == 1 => {
            let value = ScalarValue::try_from_array(fields.column(0), 0).ok()?;
            Some(Target::Variable {
                name: fields.fields()[0].name().clone(),
                value: Expr::Literal(value, None),
            })
        }
        Expr::ScalarFunction(ScalarFunction { func, args }) if func.name() == "named_struct" => {
            match &args[..] {
                [Expr::Literal(name, _), value] => Some(Target::Variable {
                    name: name.try_as_str().flatten()?.to_string(),
                    value: value.clone(),
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The ids of the placeholders whose values the rows of `plan` read, in its subqueries too. The
/// target of a widget call is not such a read: it names the variable that the widget sets, and
/// gives the chart of the widget the first value of the variable, so the rows of the charts
/// beside it stay the same when the variable changes.
pub(crate) fn placeholders(plan: &LogicalPlan) -> HashSet<String> {
    fn collect(expr: &Expr, ids: &mut HashSet<String>) {
        expr.apply(|expr| {
            match expr {
                Expr::Placeholder(placeholder) => {
                    ids.insert(placeholder.id.clone());
                }
                Expr::AggregateFunction(call) => {
                    let params = &call.params;
                    let inner: &dyn std::any::Any = call.func.inner().as_ref();
                    let Some(widget) = inner.downcast_ref::<WidgetDeclaration>() else {
                        return Ok(TreeNodeRecursion::Continue);
                    };
                    let spec = widget.spec;
                    let read = (params.args.iter().skip(1 + spec.outputs().len()))
                        .chain(params.filter.as_deref());
                    read.for_each(|expr| collect(expr, ids));
                    return Ok(TreeNodeRecursion::Jump);
                }
                _ => {}
            }
            Ok(TreeNodeRecursion::Continue)
        })
        .expect("the walk does not fail");
    }
    let mut ids = HashSet::new();
    plan.apply_with_subqueries(|plan| {
        plan.apply_expressions(|expr| {
            collect(expr, &mut ids);
            Ok(TreeNodeRecursion::Continue)
        })
    })
    .expect("the walk does not fail");
    ids
}

/// The registered function of a widget: its signature, its parameter names, and its
/// documentation. Its `simplify` hook binds each call to a [`WidgetInstance`], so the declaration
/// itself never runs.
pub(crate) struct WidgetDeclaration {
    spec: &'static WidgetFunction,
    signature: Signature,
    documentation: Documentation,
}

impl WidgetDeclaration {
    pub(crate) fn new(spec: &'static WidgetFunction) -> Self {
        let names: Vec<&str> = std::iter::once(TARGET)
            .chain(spec.outputs().iter().map(|o| o.name))
            .chain(spec.has_column().then_some(COLUMN))
            .chain(spec.params.iter().map(|param| param.name))
            .collect();
        let signature = Signature::user_defined(Volatility::Immutable)
            .with_parameter_names(names.clone())
            .expect("the parameter names of a widget are distinct");
        let mut options: Vec<String> = (spec.params.iter())
            .map(|param| format!("{} => value", param.name))
            .collect();
        if spec.has_column() {
            options.insert(0, COLUMN.into());
        }
        for output in spec.outputs().iter().rev() {
            options.insert(0, format!("{} => &variable", output.name));
        }
        let mut documentation = DocumentationBuilder::new_with_details(
            SECTION,
            spec.doc,
            format!("{}(&{TARGET}, {})", spec.name, options.join(", ")),
        )
        .with_argument(
            TARGET,
            if spec.kind == avenger_chart::functions::WidgetKind::TextInput {
                "A STRING variable with a non-null single-line DEFAULT."
            } else {
                "The selection that the widget writes, or the variable that it sets."
            },
        );
        for output in spec.outputs() {
            documentation = documentation.with_argument(output.name, output.doc);
        }
        if spec.has_column() {
            documentation = documentation.with_argument(
                COLUMN,
                "The column whose values the widget's clause tests, and to whose values the widget fits its domain.",
            );
        }
        for param in spec.params {
            documentation = documentation.with_argument(param.name, param.doc);
        }
        Self {
            spec,
            signature,
            documentation: documentation.build(),
        }
    }
}

impl std::fmt::Debug for WidgetDeclaration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidgetDeclaration")
            .field("name", &self.spec.name)
            .finish_non_exhaustive()
    }
}

impl PartialEq for WidgetDeclaration {
    fn eq(&self, other: &Self) -> bool {
        self.spec.name == other.spec.name
    }
}

impl Eq for WidgetDeclaration {}

impl Hash for WidgetDeclaration {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.spec.name.hash(state);
    }
}

impl AggregateUDFImpl for WidgetDeclaration {
    fn name(&self) -> &str {
        self.spec.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        // The target, the column, the options, and the script's selections after them, which the
        // pass appends.
        let (name, count) = (
            self.spec.name,
            self.spec.params.len() + self.spec.options_start() + 1,
        );
        if arg_types.len() > count {
            return plan_err!(
                "{name}() takes {count} arguments at most, not {}",
                arg_types.len()
            );
        }
        Ok(arg_types.to_vec())
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }

    fn return_field(&self, _arg_fields: &[FieldRef]) -> Result<FieldRef> {
        Ok(Arc::new(chart_field(self.spec.name, true)))
    }

    fn accumulator(&self, _acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        internal_err!(
            "{}() runs only after the simplifier binds its call, which a session that skips \
             failed optimizer rules can leave unbound",
            self.spec.name
        )
    }

    fn simplify(&self) -> Option<AggregateFunctionSimplification> {
        let spec = self.spec;
        Some(Box::new(move |call, context| bind(spec, call, context)))
    }

    fn documentation(&self) -> Option<&Documentation> {
        Some(&self.documentation)
    }
}

/// The call `call` of the widget function `spec`, bound to an instance that takes only its
/// column, or the call as it is while it holds a variable that no run bound.
fn bind(
    spec: &'static WidgetFunction,
    call: AggregateFunction,
    context: &SimplifyContext,
) -> Result<Expr> {
    let name = spec.name;
    if super::unbound(&call.params) {
        return Ok(Expr::AggregateFunction(call));
    }
    let params = call.params;
    if params.distinct {
        return plan_err!("{name}() takes no DISTINCT");
    }
    if params.null_treatment.is_some() {
        return plan_err!("{name}() takes no IGNORE NULLS or RESPECT NULLS");
    }
    if !params.order_by.is_empty() {
        return plan_err!("{name}() takes no ORDER BY: a widget summarizes its column");
    }
    let schema = context.schema();
    // The error of a call names its function once.
    let failed = |error: ArgError| {
        let text = error.to_string();
        match text.starts_with(&format!("{name}()")) {
            true => plan_datafusion_err!("{text}"),
            false => plan_datafusion_err!("{name}(): {text}"),
        }
    };
    let mut args = params.args.into_iter();
    let target = args.next();
    let mut widget = spec.call();
    for output in spec.outputs() {
        match args.next() {
            None => {}
            Some(Expr::Literal(value, _)) if value.is_null() => {}
            Some(expr) => {
                let Some(Target::Variable {
                    name: variable,
                    value: Expr::Literal(initial, _),
                }) = target_of(&expr)
                else {
                    return plan_err!("{name}() requires a bound variable for {}", output.name);
                };
                widget
                    .output(output.name, &variable, initial.to_array()?)
                    .map_err(failed)?;
            }
        }
    }
    let column = if spec.has_column() { args.next() } else { None };
    let options: Vec<Expr> = args.by_ref().take(spec.params.len()).collect();
    if let Some(selections) = args.next() {
        widget.selections(declared_selections(&selections)?);
    }
    let column =
        column.filter(|column| !matches!(column, Expr::Literal(value, _) if value.is_null()));
    // The analysis writes the selection of the target as its name, and the variable of the
    // target with its value.
    let (field, args) = match target.as_ref().and_then(target_of) {
        Some(Target::Selection(selection)) => {
            let Some(column) = column else {
                return plan_err!(
                    "{name}() takes the column that its clause tests after its selection, as \
                     `{name}({selection}, year)`"
                );
            };
            let (_, field) = column.to_field(schema)?;
            let bare = match &column {
                Expr::Column(column) => Some(column.name.as_str()),
                _ => None,
            };
            widget.selection(&selection, bare, field.data_type());
            let field = Field::new(
                column_name(&column),
                field.data_type().clone(),
                field.is_nullable(),
            );
            (field, vec![column])
        }
        Some(Target::Variable {
            name: variable,
            value,
        }) => {
            let Expr::Literal(initial, _) = value else {
                return plan_err!(
                    "{name}() declares the variable `{variable}` in its chart with the value \
                     of the run, which binds the variable before it plans the call, and this \
                     plan holds the variable unbound"
                );
            };
            let initial = initial.to_array()?;
            widget.variable(&variable, initial.clone(), column.is_some());
            // The summary of the column has the type of the values of the widget's domain, as
            // the type of the variable gives it. A type that gives none is an error of the
            // bound call.
            let domain = spec.kind.domain_type(initial.data_type());
            let domain = domain.unwrap_or_else(|| initial.data_type().clone());
            match column {
                Some(column) => {
                    let (_, field) = column.to_field(schema)?;
                    if Ty::of_arrow(field.data_type()) != Ty::of_arrow(&domain) {
                        return plan_err!(
                            "{name}() fits the domain of the variable `{variable}` to its \
                             column, which holds {}, and the variable takes values of type \
                             {domain}",
                            field.data_type()
                        );
                    }
                    let field = Field::new(column_name(&column), domain, field.is_nullable());
                    (field, vec![column])
                }
                // An aggregate takes an argument, so a call without a column gives a null of
                // the type of its domain's values in its place.
                None => {
                    let null = Expr::Literal(ScalarValue::try_from(&domain)?, None);
                    (Field::new(variable, domain, true), vec![null])
                }
            }
        }
        None => {
            return plan_err!(
                "{name}() takes a selection or a variable as its target, as `{name}(f, ...)` \
                 after `DECLARE f SELECTION`"
            )
        }
    };
    // positional() fills omitted arguments with untyped NULL. A supplied
    // STRING expression can fold to a typed null after variable binding.
    for (param, expr) in spec.params.iter().zip(&options) {
        if param.name == "initial_text" {
            if let Expr::Literal(value, _) = expr {
                if !matches!(value, ScalarValue::Null)
                    && value
                        .try_as_str()
                        .flatten()
                        .is_none_or(|s| s.contains(['\r', '\n']))
                {
                    return plan_err!(
                        "{name}(): initial_text must be a non-null single-line STRING"
                    );
                }
            }
        }
    }
    let options = constants(name, "an option", options)?;
    widget.options(&options).map_err(failed)?;
    let template = widget.bind(FORMAT_SYNTAXES).map_err(failed)?;
    let instance = WidgetInstance::new(template, Arc::new(field));
    Ok(Expr::AggregateFunction(AggregateFunction::new_udf(
        Arc::new(AggregateUDF::new_from_impl(instance)),
        args,
        false,
        params.filter,
        Vec::new(),
        None,
    )))
}
