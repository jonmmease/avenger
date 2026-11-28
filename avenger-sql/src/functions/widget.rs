//! The widget functions in DataFusion: an aggregate function for each widget function of
//! `avenger_chart::functions`, `slider`, `range_slider`, `radio`, `checkboxes`, and `checkbox`,
//! which builds the chart of one widget over the rows of its group.
//!
//! ```sql
//! DECLARE f SELECTION;
//!
//! FROM cars
//! |> AGGREGATE vconcat(range_slider(f, year), checkboxes(f, origin)) AS controls
//! ```
//!
//! A widget writes a clause of the selection of its target over its column. Without `domain`, it
//! fits its domain to its column in the rows of its group: the least and the greatest value for
//! a slider or a range slider, and the distinct values for a radio group or a check box list.
//!
//! The registered function of a widget is a declaration, as the registered function of a mark
//! is: DataFusion's expression simplifier binds each call to an aggregate of its own, which
//! takes only the column of the call, so the errors of a call are planning errors. The analysis
//! passes the name of the selection of the target as a string, and the script's selections
//! after the function's parameters.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use datafusion::{
    arrow::datatypes::{DataType, Field, FieldRef},
    common::{internal_err, plan_datafusion_err, plan_err, Result, ScalarValue},
    logical_expr::{
        expr::AggregateFunction,
        function::{AccumulatorArgs, AggregateFunctionSimplification},
        simplify::SimplifyContext,
        Accumulator, AggregateUDF, AggregateUDFImpl, DocSection, Documentation,
        DocumentationBuilder, Expr, ExprSchemable, Signature, Volatility,
    },
};

use avenger_chart::{
    chart_field,
    functions::{ArgError, WidgetFunction},
};
use avenger_chart_datafusion::functions::{WidgetInstance, FORMAT_SYNTAXES};

use super::declaration::{column_name, constants, declared_selections};

/// The documentation section of the widget functions.
const SECTION: DocSection = DocSection {
    include: true,
    label: "Chart Widgets",
    description: Some("Functions that build the widgets of avenger charts."),
};

/// The name of the first parameter of a widget function, which names what the widget writes.
pub(crate) const TARGET: &str = "target";

/// The name of the second parameter of a widget function, whose values the widget's clause
/// tests.
pub(crate) const COLUMN: &str = "column";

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
        let names: Vec<&str> = ([TARGET, COLUMN].into_iter())
            .chain(spec.params.iter().map(|param| param.name))
            .collect();
        let signature = Signature::user_defined(Volatility::Immutable)
            .with_parameter_names(names.clone())
            .expect("the parameter names of a widget are distinct");
        let options: Vec<String> = (spec.params.iter())
            .map(|param| format!("{} => value", param.name))
            .collect();
        let mut documentation = DocumentationBuilder::new_with_details(
            SECTION,
            spec.doc,
            format!("{}({TARGET}, {COLUMN}, {})", spec.name, options.join(", ")),
        )
        .with_argument(TARGET, "The selection that the widget writes.")
        .with_argument(COLUMN, "The column whose values the widget's clause tests.");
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
        let (name, count) = (self.spec.name, self.spec.params.len() + 3);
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
/// column.
fn bind(
    spec: &'static WidgetFunction,
    call: AggregateFunction,
    context: &SimplifyContext,
) -> Result<Expr> {
    let name = spec.name;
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
    let column = args.next();
    let options: Vec<Expr> = args.by_ref().take(spec.params.len()).collect();
    let mut widget = spec.call();
    if let Some(selections) = args.next() {
        widget.selections(declared_selections(&selections)?);
    }
    // The analysis writes the selection of the target as its name.
    let selection = match &target {
        Some(Expr::Literal(
            ScalarValue::Utf8(Some(name))
            | ScalarValue::Utf8View(Some(name))
            | ScalarValue::LargeUtf8(Some(name)),
            _,
        )) => name.clone(),
        _ => {
            return plan_err!(
                "{name}() takes a selection as its target, as `{name}(f, ...)` after `DECLARE f \
                 SELECTION`"
            )
        }
    };
    let column =
        column.filter(|column| !matches!(column, Expr::Literal(value, _) if value.is_null()));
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
    let options = constants(name, "an option", options)?;
    widget.options(&options).map_err(failed)?;
    let template = widget.bind(FORMAT_SYNTAXES).map_err(failed)?;
    let field = Field::new(
        column_name(&column),
        field.data_type().clone(),
        field.is_nullable(),
    );
    let instance = WidgetInstance::new(template, Arc::new(field));
    Ok(Expr::AggregateFunction(AggregateFunction::new_udf(
        Arc::new(AggregateUDF::new_from_impl(instance)),
        vec![column],
        false,
        params.filter,
        Vec::new(),
        None,
    )))
}
