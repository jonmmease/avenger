//! avenger's own functions: the marks, widgets, compositions, `datum`, and `value` of
//! avenger-chart, the window transforms `bin`, `timeunit`, and `lump`, and the table function
//! `impute`, and the constructors and the channel functions of avenger-chart, which the
//! library holds apart from its functions.
//!
//! A mark is an aggregate that builds a chart of the rows of its group, as in
//! `|> AGGREGATE mark_bar(x => species, y => n) AS chart`, and takes each channel as a parameter. A
//! widget is an aggregate that builds the chart of a widget, as in `slider(&f, year, step => 1)`,
//! which writes the selection `f`, and `slider(&bins, domain => [5, 50])`, which sets the variable
//! `bins`:
//! its target, its column, and its options by name. A
//! composition aggregate composes the charts of a group, as in `facet_column(chart, island)`. A
//! constructor returns the fragment of its message, and only an argument of a chart function
//! calls it, by the name that the argument's parameter gives it, as [`context`](super::context)
//! describes. Each parameter records what it takes in its [`Takes`]: its own constructor, named
//! after the parameter, and the constructors one level down, named after the parameters of its
//! own constructor. The transforms take their options as named
//! arguments, as in `bin(x, maxbins => 30)`: literals or script variables, which stay
//! expressions of the plan until it binds the variables. The form of each checks the literals of
//! its call, so an error of one is at its argument, and the transform checks the value of a
//! variable when the query runs. The
//! docs of the marks and the constructors are avenger-chart's, and the forms of the transforms
//! declare their options, with their docs. The pass plans the calls of `lump` and `impute` itself,
//! since their arguments read other scopes than a row: the library holds their docs and forms.
//!
//! A function or a parameter keeps its name when the name is a reserved word of GoogleSQL, as the
//! constructor `select` and the parameter `range` of `scale` do: avenger-sql's parser reads a
//! word that `=>` follows as an argument's name, and `SELECT (` as a call.

use std::sync::Arc;

use avenger_chart::{
    functions::{
        channel_function, channel_functions, compositions, constructor as chart_constructor,
        constructors as constructors_of_chart, marks, widgets, Accept as ChartAccept,
        ChannelFunction, Class, Composition, Kind, Param as ChartParam, Shape, WidgetFunction,
        WidgetKind, COORD,
    },
    CoordKind,
};
use avenger_datafusion_transforms::{
    bin::{self, BinOptions},
    table_function::constant,
    timeunit::{self, TimeUnitOptions, Unit, UnitCalendar, WeekStart},
    OptionError, Reads,
};
use datafusion::{
    arrow::{
        array::{Array, AsArray},
        datatypes::{DataType, Float64Type},
    },
    common::{DataFusionError, ScalarValue},
    logical_expr::{AggregateUDF, Expr, ScalarUDF, WindowFunctionDefinition, WindowUDF},
};

use super::{
    form::{coercion, Accept, Arity, FormArg, Signature, Ty},
    null, Builds, DefaultWindow, Family, Function, Need, Planned, Takes,
};
use crate::functions::{
    combine::CombineFunction,
    composition::{aggregate_name, CompositionDeclaration},
    constructor::ConstructorFunction,
    declaration::MarkDeclaration,
    kind::{ChannelUdf, KindFunction},
    widget::{target_of, Target, WidgetDeclaration, COLUMN, TARGET},
};

/// The doc of the argument of the charts of a composition aggregate.
const CHART_DOC: &str = "A column of charts, one for each row of the group.";

/// The doc of the key of a facet.
const KEY_DOC: &str =
    "The key of each chart, whose values the facet lays out and labels, and whose \
     column names the facet.";

/// The note of a layer or a concat on the order of its charts.
const ORDER_NOTE: &str = "The `ORDER BY` of the call orders the charts, as in \
     `layer_agg(chart ORDER BY k)`. Without it, their order is unspecified.";

/// The doc of the parameter `coord` of a mark.
const COORD_DOC: &str =
    "The options of the plot's coordinate system, such as `polar(inner_radius => 0.5)`.";

/// The names and doc of the `tools` and `controls` parameters on marks and `layer`.
pub(crate) const TOOLS: &str = "tools";
pub(crate) const CONTROLS: &str = "controls";
const CONTROLS_DOC: &str =
    "An array of widgets, components, `layout(...)` or `text_box(...)` calls. Wrap a control in `item(..., position => 'absolute', top => 8, right => 8)` to float it over the host. Use `layout(mark_symbol(...), ...)` for a separate plot. Widgets and components accept `orient`.";

/// Wraps `base` and `overlays` in a scalar `layer` call with all plot options left unset so
/// `base`'s own plot options apply.
pub(crate) fn layer_call(base: Expr, overlays: Vec<Expr>) -> Expr {
    let spec = avenger_chart::functions::composition("layer").expect("layer composition");
    let udf = ScalarUDF::new_from_impl(CombineFunction::new(spec));
    let mut args: Vec<Expr> = (0..spec.params.len()).map(|_| null()).collect();
    args.push(base);
    args.extend(overlays);
    udf.call(args)
}

pub(super) fn functions() -> Vec<Function> {
    let mut functions = Vec::new();
    for mark in marks() {
        let udaf = Arc::new(AggregateUDF::new_from_impl(MarkDeclaration::new(mark)));
        let mut function = Function::aggregate(mark.name, summary(mark.doc))
            .description(mark.doc)
            .order_by()
            .family(Family::Mark);
        function.clauses.over = super::Over::Forbidden;
        function.clauses.having = false;
        let mut args = Vec::new();
        // A channel with a scale takes its channel function, named after the channel.
        for channel in mark.channels {
            function = match channel_function(channel.name)
                .filter(|_| !mark.coord.direct_position(channel.channel))
            {
                Some(own) => function.chart_param(channel.name, channel.doc, channel_takes(own)),
                None => function.param(channel.name, channel.doc),
            };
            args.push(any(channel.name, channel.required));
        }
        // The properties, then the options of the mark's plot and layer, such as `tools`.
        for param in mark.properties.iter().chain(mark.options) {
            function = function.chart_param(param.name, param.doc, takes(param));
            args.push(arg(param.name, ty_of(param.accepts), param.required));
        }
        function = function.chart_param(COORD, COORD_DOC, coord_takes(mark.coord));
        args.push(any(COORD, false));
        function = controls(function);
        args.push(FormArg {
            named_only: true,
            ..arg(CONTROLS, Accept::Value(Ty::Any), false)
        });
        let mark_params = args.len() - 1;
        let signature = Signature {
            args,
            result: Ty::Chart,
            vars: Vec::new(),
        };
        functions.push(function.with_signature(signature, move |call| {
            let mut values = call.values();
            values.truncate(mark_params);
            Ok(Planned::Aggregate {
                having: None,
                func: udaf.clone(),
                args: positional(values),
                filter: None,
                result: None,
            })
        }));
    }
    functions.push(text_box());
    for composition in compositions() {
        functions.push(aggregate_composition(composition));
        if !composition.kind.takes_key() {
            functions.push(scalar_composition(composition));
        }
    }
    for marker in [datum(), value()] {
        functions.push(marker.family(Family::Constructor));
    }
    for transform in [bin(), timeunit(), lump(), impute()] {
        functions.push(transform.family(Family::Transform));
    }
    functions.push(selected());
    functions
}

/// The Rust-implemented widget functions (`slider`, `range_slider`, `radio`, `checkboxes`,
/// `checkbox`), exported by `avenger.controls` and kept out of the unimported global namespace.
pub(super) fn widget_functions() -> Vec<Function> {
    widgets().iter().map(widget).collect()
}

/// The constructors of avenger-chart, by their unique names, which the arguments of the chart
/// functions call by the names that their parameters give them. Each takes its first parameter
/// by position when its message has shorthands, and every other parameter by name.
pub(super) fn constructors() -> Vec<Function> {
    let mut functions = Vec::new();
    for constructor in constructors_of_chart() {
        let doc = match constructor.doc {
            "" => format!("Builds the option `{}`.", constructor.message),
            doc => doc.to_string(),
        };
        let mut function = Function::scalar(constructor.name, summary(&doc))
            .description(&doc)
            .family(Family::Constructor);
        let mut args = Vec::new();
        for param in constructor.params {
            function = function.chart_param(param.name, param.doc, takes(param));
            // A parameter that the first parameter fills is required of the constructor, which
            // checks it, and not of the call.
            let required = param.required && !constructor.fills.contains(&param.name);
            args.push(FormArg {
                named_only: !param.positional,
                // The selection of a select tool, which the tool writes.
                writes: constructor.name == "select" && param.name == "selection",
                ..arg(param.name, ty_of(param.accepts), required)
            });
        }
        let signature = Signature {
            args,
            result: Ty::Bytes,
            vars: Vec::new(),
        };
        functions.push(function.with_signature(signature, move |call| {
            // The function of each call gives its errors under the name that the call writes.
            let udf = ScalarUDF::new_from_impl(ConstructorFunction::new(constructor, &call.name));
            Ok(udf.call(positional(call.values())))
        }));
    }
    functions.push(item());
    functions.extend(channel_functions().iter().map(channel));
    functions
}

/// The name of [`outside`], which no call writes.
pub(super) const OUTSIDE: &str = "an argument of a SQL function";

/// The function that owns each argument of a call of a function outside the library, such as a
/// SQL function of the script: its one parameter takes the channel function of each channel by
/// the channel's name, as a mark's channel does, so the argument can carry a channel's title and
/// options to the marks of the body.
pub(super) fn outside() -> Function {
    let takes = Takes {
        values: vec![Ty::Any],
        constructors: (channel_functions().iter())
            .map(|function| own_builds(function.name, &channel_key(function), false))
            .collect(),
        ..Takes::default()
    };
    Function::scalar(OUTSIDE, "").chart_param(
        "value",
        "An argument of a call of a function outside the library",
        takes,
    )
}

/// The name of [`column_options`], which no call writes.
pub(super) const COLUMN_OPTIONS: &str = "OPTIONS";

/// The function that owns the values of the options of a channel function in the `OPTIONS (...)`
/// of a column: a parameter for each of `title`, `scale`, `axis`, and `legend`, which takes what
/// the option of its name takes in a channel function.
pub(super) fn column_options() -> Function {
    let mut function = Function::scalar(COLUMN_OPTIONS, "");
    for name in ["title", "scale", "axis", "legend"] {
        let option = (channel_functions().iter())
            .flat_map(|function| function.options.iter())
            .find(|option| option.name == name)
            .expect("an option of a channel function");
        function = function.chart_param(option.name, option.doc, takes(option));
    }
    function
}

/// The unique name of the channel function `function` among the constructors, which a channel
/// argument of a mark calls by the channel's name.
fn channel_key(function: &ChannelFunction) -> String {
    format!("{}_channel", function.name)
}

/// What a channel with a scale takes: any value of the rows, and its channel function, named
/// after the channel. A channel function is no constructor of an option, so no constructor is one
/// level down from it.
fn channel_takes(function: &ChannelFunction) -> Takes {
    Takes {
        values: vec![Ty::Any],
        constructors: vec![own_builds(function.name, &channel_key(function), false)],
        ..Takes::default()
    }
}

/// The channel function `function`, under its unique name: the channel's value, of any type,
/// which it returns, then the options of the channel's encoding by name.
fn channel(function: &'static ChannelFunction) -> Function {
    let udf = Arc::new(ScalarUDF::new_from_impl(ChannelUdf::new(function)));
    let name = function.name;
    let mut doc = format!(
        "Sets the channel `{name}` of a mark to its value, with the options of the channel's \
         encoding."
    );
    let options: Vec<String> = (function.options.iter())
        .map(|option| format!("`{}`", option.name))
        .collect();
    doc.push_str(&format!(
        " Use it as the value of the channel, as in `{name} => {name}(value, ...)`. It keeps the \
         kind of its value: a bare value passes through the channel's scale when it reads the \
         rows or when the channel is a position, and is drawn as it is otherwise, \
         `datum(...)` passes a constant through the scale, and `value(...)` draws a constant or \
         a column as it is. Its options are {}.",
        match options.as_slice() {
            [only] => only.clone(),
            [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
            [] => "none".to_string(),
        }
    ));
    let mut built = Function::scalar(&channel_key(function), summary(&doc))
        .description(&doc)
        .family(Family::Constructor)
        .param(
            "value",
            &format!(
                "The value of the channel, an expression of the rows or a constant, alone or in \
                 `datum(...)` or `value(...)`. {}",
                function.doc
            ),
        );
    let mut args = vec![arg("value", Accept::Value(Ty::Var("T".to_string())), true)];
    for option in &function.options {
        built = built.chart_param(option.name, option.doc, takes(option));
        args.push(FormArg {
            named_only: true,
            ..arg(option.name, ty_of(option.accepts), false)
        });
    }
    let signature = Signature {
        args,
        result: Ty::Var("T".to_string()),
        vars: vec![("T".to_string(), Vec::new())],
    };
    built.with_signature(signature, move |call| {
        Ok(udf.call(positional(call.values())))
    })
}

/// The forms of the constructors that the parameters of `functions` and `constructors` take, from
/// the signatures of the constructors under the names that the parameters give them, without their
/// results.
pub(super) fn fill_forms(
    functions: &mut [Function],
    widgets: &mut [Function],
    constructors: &mut std::collections::HashMap<String, Function>,
) {
    let signatures: std::collections::HashMap<String, Signature> = (constructors.iter())
        .filter_map(|(name, function)| {
            Some((name.clone(), function.forms.first()?.signature.clone()))
        })
        .collect();
    let builds = functions
        .iter_mut()
        .chain(widgets.iter_mut())
        .chain(constructors.values_mut())
        .flat_map(|function| &mut function.params)
        .flat_map(|param| &mut param.takes.constructors);
    for builds in builds {
        let Some(signature) = signatures.get(&builds.constructor) else {
            continue;
        };
        let label = signature.label(&builds.name);
        builds.form = match label.text.rsplit_once(" -> ") {
            Some((form, _)) => form.to_string(),
            None => label.text,
        };
    }
}

/// The first sentence of `doc`, for a summary.
fn summary(doc: &str) -> &str {
    match doc.find(". ") {
        Some(end) => &doc[..=end],
        None => doc.trim_end(),
    }
}

/// The argument of a form for the parameter `name`.
fn arg(name: &str, accept: Accept, required: bool) -> FormArg {
    FormArg {
        param: name.to_string(),
        accept,
        arity: match required {
            true => Arity::Required,
            false => Arity::Optional,
        },
        named_only: false,
        writes: false,
    }
}

/// The argument of a channel, which takes a column, an expression of the rows, or a value.
fn any(name: &str, required: bool) -> FormArg {
    arg(name, Accept::Value(Ty::Any), required)
}

/// What a parameter of avenger-chart takes: the type of its one shape, the names of its one enum,
/// or any value when it takes several shapes, as a oneof does.
fn ty_of(accepts: &[ChartAccept]) -> Accept {
    match accepts {
        [accept] => match &accept.shape {
            Shape::Enum { values, .. } | Shape::Names(values) => {
                Accept::OneOf(values.iter().map(|value| value.name.to_string()).collect())
            }
            shape => Accept::Value(shape_ty(shape)),
        },
        _ => Accept::Value(Ty::Any),
    }
}

/// What a parameter of avenger-chart takes besides the type of its form: when it takes a
/// constructor, the strings of its sets, the types of its other values, and its constructors by
/// the names that they take in the parameter, and whether its strings are Typst markup.
///
/// A parameter takes its own constructor, named after the parameter or its elements, and one level
/// down, the constructors of the parameters of its own constructor, named after those parameters,
/// as `pin` belongs to `scale` and fills its `pin`. A parameter whose elements hold only a choice,
/// as `tools` does, takes only the choice's members.
fn takes(param: &ChartParam) -> Takes {
    let markup = (param.accepts.iter()).any(|accept| {
        matches!(
            (accept.class, accept.shape),
            (Class::Str, Shape::Markup) | (Class::Array, Shape::Array(Shape::Markup))
        )
    });
    let format_pattern = (param.accepts.iter()).any(|accept| {
        matches!(
            (accept.class, accept.shape),
            (Class::Str, Shape::FormatPattern)
        )
    });
    let mut takes = Takes {
        markup,
        format_pattern,
        ..Takes::default()
    };
    let mut own: Option<(&'static str, bool)> = None;
    for accept in param.accepts {
        let (shape, array) = match accept.shape {
            Shape::Array(element) => (*element, true),
            shape => (shape, false),
        };
        match (accept.class, shape) {
            (Class::Fragment | Class::Array, Shape::Message { constructor, .. }) => {
                own = Some((constructor, array));
            }
            (Class::Str, Shape::Enum { values, .. } | Shape::Names(values)) if !array => {
                for value in values {
                    if !takes.strings.iter().any(|other| other == value.name) {
                        takes.strings.push(value.name.to_string());
                    }
                }
            }
            (class, _) => {
                let ty = match class {
                    Class::Bool => Ty::Bool,
                    Class::Int => Ty::Int64,
                    Class::Float => Ty::Float64,
                    Class::Str => Ty::String,
                    Class::Array => shape_ty(&accept.shape),
                    Class::Bytes => Ty::Bytes,
                    // A struct of any fields, which the analysis has no type of.
                    Class::Struct | Class::Other | Class::Fragment => Ty::Any,
                };
                if !takes.values.contains(&ty) {
                    takes.values.push(ty);
                }
            }
        }
    }
    // A parameter that takes any constant takes it as the one type of its other values.
    if takes.values.contains(&Ty::Any) {
        takes.values = vec![Ty::Any];
    }
    // A message without fields has no constructor, and a string names it.
    let Some((target, array)) = own.filter(|(target, _)| chart_constructor(target).is_some())
    else {
        return Takes {
            markup,
            format_pattern,
            ..Takes::default()
        };
    };
    if let Some(name) = param.constructor {
        takes.constructors.push(own_builds(name, target, array));
    }
    down(&mut takes, target, array);
    match takes.constructors.is_empty() {
        true => Takes {
            markup,
            format_pattern,
            ..Takes::default()
        },
        false => takes,
    }
}

/// The constructor that a parameter takes under `name`, which builds the parameter itself.
fn own_builds(name: &str, constructor: &str, array: bool) -> Builds {
    Builds {
        name: name.to_string(),
        constructor: constructor.to_string(),
        part: None,
        array,
        form: String::new(),
    }
}

/// Adds to `takes` the constructors one level down from the constructor `target`: those of its
/// parameters, each under the name that its parameter gives it, which `target` wraps, and sets
/// `target` as the constructor that wraps them.
fn down(takes: &mut Takes, target: &str, array: bool) {
    takes.target = Some(target.to_string());
    let Some(target) = chart_constructor(target) else {
        return;
    };
    for param in target.params {
        let Some(name) = param.constructor.filter(|_| !param.positional) else {
            continue;
        };
        let own = param.accepts.iter().find_map(|accept| match accept {
            ChartAccept {
                class: Class::Fragment,
                shape: Shape::Message { constructor, .. },
                ..
            } => Some(*constructor),
            _ => None,
        });
        // A member without fields has no constructor, and a string names it.
        let Some(constructor) = own.filter(|own| chart_constructor(own).is_some()) else {
            continue;
        };
        if takes.find(name).is_some() {
            continue;
        }
        takes.constructors.push(Builds {
            name: name.to_string(),
            constructor: constructor.to_string(),
            part: Some(param.name.to_string()),
            array,
            form: String::new(),
        });
    }
}

/// What `coord` of a mark of the coordinate system `kind` takes: the constructor of the options of
/// the coordinate system, named after it, such as `polar(...)`, and the constructors one level
/// down.
fn coord_takes(kind: CoordKind) -> Takes {
    let name = match kind {
        CoordKind::Canvas => "canvas",
        CoordKind::Cartesian => "cartesian",
        CoordKind::Polar => "polar",
        CoordKind::Geo => "geo",
    };
    let mut takes = Takes {
        constructors: vec![own_builds(name, name, false)],
        ..Takes::default()
    };
    down(&mut takes, name, false);
    takes
}

fn shape_ty(shape: &Shape) -> Ty {
    match shape {
        Shape::Bool => Ty::Bool,
        Shape::Int => Ty::Int64,
        Shape::Float => Ty::Float64,
        Shape::Str | Shape::Markup | Shape::FormatPattern => Ty::String,
        Shape::Bytes | Shape::Message { .. } => Ty::Bytes,
        Shape::Array(element) => Ty::Array(Box::new(shape_ty(element))),
        Shape::Enum { .. } | Shape::Names(_) => Ty::String,
        // A struct of any fields, which the analysis has no type of.
        Shape::Value | Shape::Options => Ty::Any,
    }
}

/// The values of the parameters in their order, with `NULL` for an omitted one before the last
/// that the call gives, as the functions of avenger-chart take them.
fn positional(values: Vec<Option<Expr>>) -> Vec<Expr> {
    let given = values
        .iter()
        .rposition(|value| value.is_some())
        .map_or(0, |last| last + 1);
    values
        .into_iter()
        .take(given)
        .map(|value| value.unwrap_or_else(null))
        .collect()
}

/// The doc of the target of a widget.
const TARGET_DOC: &str = "What the widget writes: a selection or a variable of the script, by \
     the name of its `DECLARE`. A widget of a selection writes a clause of the selection, as a \
     select tool of a mark does. A widget of a variable sets the variable, which starts from \
     its `DEFAULT`, and each query that reads the variable follows the widget. The type of the \
     variable is the type of the widget's value.";

/// The doc of the column of a widget.
const COLUMN_DOC: &str = "The column whose values the widget's clause tests, an expression of \
     the rows. A column of the rows gives the clause its name, and another expression takes a \
     `selection_field`. Without `domain`, the widget fits its domain to the values of the column \
     in the rows of its group. A widget of a variable takes a column, to whose values it fits \
     its domain, or a `domain`, and not both, and a `checkbox` of a variable takes neither.";

/// The note of a widget on its id.
const WIDGET_ID_NOTE: &str = "A widget without an `id` takes one that names its function and \
     the call's number among the calls of the script that take a generated id, the widgets and \
     the marks with select tools, such as `slider_1`. `selected(f, exclude => 'slider_1')` skips \
     the clauses of the widget, as it skips those of a mark. Declare each widget ID once. Several charts \
     can read the same variable or selection.";

/// The aggregate of a widget, which builds the chart of the widget over the rows of a group: its
/// target and its column by position, then its options by name. The form reports the errors of
/// a call that the text of its arguments shows, each at its argument, and the bound call checks
/// the rest when the plan folds its constants.
fn widget(spec: &'static WidgetFunction) -> Function {
    let udaf = Arc::new(AggregateUDF::new_from_impl(WidgetDeclaration::new(spec)));
    let name = spec.name;
    let mut function = Function::aggregate(name, summary(spec.doc))
        .description(spec.doc)
        .note(WIDGET_ID_NOTE)
        .family(Family::Widget)
        .param(
            TARGET,
            if spec.kind == WidgetKind::TextInput {
                "An INOUT STRING variable with a non-null single-line DEFAULT."
            } else {
                TARGET_DOC
            },
        );
    function.clauses.over = super::Over::Forbidden;
    // A widget reads every row of its group, which gives its items and its extent.
    function = function.without_where();
    function.clauses.having = false;
    let target = FormArg {
        writes: true,
        ..any(TARGET, true)
    };
    let mut args = vec![target];
    for output in spec.outputs() {
        function = function.param(output.name, output.doc);
        args.push(FormArg {
            writes: true,
            named_only: true,
            ..any(output.name, false)
        });
    }
    if spec.has_column() {
        function = function.param(COLUMN, COLUMN_DOC);
        args.push(any(COLUMN, false));
    }
    for param in spec.params {
        function = function.chart_param(param.name, param.doc, takes(param));
        args.push(FormArg {
            named_only: true,
            ..arg(param.name, ty_of(param.accepts), false)
        });
    }
    let signature = Signature {
        args,
        result: Ty::Chart,
        vars: Vec::new(),
    };
    let option = move |param: &str| {
        (spec.params.iter())
            .position(|known| known.name == param)
            .map(|index| index + spec.options_start())
    };
    let interval = matches!(spec.kind, WidgetKind::Slider | WidgetKind::RangeSlider);
    let function = function.with_signature(signature, move |call| {
        let column = spec
            .has_column()
            .then(|| call.value(1 + spec.outputs().len()))
            .flatten()
            .filter(|column| !matches!(column, Expr::Literal(value, _) if value.is_null()));
        // The variable that the call sets, with its type, or `None` for a call of a selection.
        let variable = match call.value(0).and_then(target_of) {
            Some(Target::Variable { name, value }) => Some((name, call.type_of(&value)?)),
            _ => None,
        };
        // An option is a constant, which the rows don't give.
        for (index, param) in spec.params.iter().enumerate() {
            let reads = (call.value(index + spec.options_start()))
                .is_some_and(|value| value.any_column_refs());
            if reads {
                if !spec.has_column() {
                    return Err(call.error_at(
                        index + spec.options_start(),
                        format!(
                            "`{}` of {name} takes a constant and cannot read the rows",
                            param.name
                        ),
                    ));
                }
                return Err(call.error_at(
                    index + spec.options_start(),
                    format!(
                        "`{}` of {name} takes a constant, and its value reads the rows: only \
                         the column of {name}, its second argument, reads them",
                        param.name
                    ),
                ));
            }
        }
        let given = |param: &str| option(param).and_then(|index| call.value(index));
        let at = |param: &str| option(param).expect("an option that the call gives");
        let described =
            |ty: &DataType| Ty::of_arrow(ty).map_or_else(|| ty.to_string(), |ty| ty.to_string());
        for (index, output) in spec.outputs().iter().enumerate() {
            if let Some(expr) = call.value(index + 1) {
                let Some(Target::Variable { .. }) = target_of(expr) else {
                    return Err(call.error_at(
                        index + 1,
                        format!(
                            "`{}` requires a variable, as `{} => &attempts`",
                            output.name, output.name
                        ),
                    ));
                };
            }
        }
        if spec.kind == WidgetKind::TextInput {
            if variable
                .as_ref()
                .is_none_or(|(_, ty)| spec.kind.domain_type(ty).is_none())
            {
                return Err(
                    call.error_at(0, "text_input requires a STRING variable with a DEFAULT")
                );
            }
            let mode = match given("update") {
                None => Some("input"),
                Some(Expr::Literal(value, _)) => {
                    Some(value.try_as_str().flatten().unwrap_or_default())
                }
                Some(_) => None,
            };
            if mode.is_some_and(|m| !matches!(m, "input" | "submit")) {
                return Err(call.error_at(at("update"), "update must be 'input' or 'submit'"));
            }
            if given("initial_text").is_some() && mode == Some("input") {
                return Err(call.error_at(
                    at("initial_text"),
                    "initial_text requires update => 'submit'",
                ));
            }
            if mode == Some("input")
                && matches!(
                    given("clear_on_submit"),
                    Some(Expr::Literal(ScalarValue::Boolean(Some(true)), _))
                )
            {
                return Err(call.error_at(
                    at("clear_on_submit"),
                    "clear_on_submit requires update => 'submit'",
                ));
            }
            return Ok(Planned::Aggregate {
                having: None,
                func: udaf.clone(),
                args: positional(call.values()),
                filter: None,
                result: None,
            });
        }
        let listed = given("domain")
            .and_then(|domain| call.type_of(domain).ok())
            .and_then(|ty| match ty {
                DataType::List(item) => Some(item.data_type().clone()),
                _ => None,
            });
        // The type of the values of the widget's domain: the type of the column of a selection,
        // and the type that the variable gives.
        let ty = match &variable {
            None => {
                let Some(column) = column else {
                    return Err(call.error_at(
                        1,
                        format!(
                            "{name} takes the column that its clause tests after its \
                             selection, as `{name}(&f, year)`"
                        ),
                    ));
                };
                if !matches!(column, Expr::Column(_)) && given("selection_field").is_none() {
                    return Err(call.error_at(
                        1,
                        format!(
                            "the clause of {name} tests a column by its name, and this column \
                             is an expression: name the column that the rows of the \
                             selection's reads hold with `selection_field`, as \
                             `selection_field => 'year'`"
                        ),
                    ));
                }
                call.type_of(column)?
            }
            Some((variable, declared)) => {
                // A widget of a variable writes no clause, so it takes no option of one.
                let clause = [
                    (
                        "comparison",
                        "compares the rows of a clause with the thumb's value",
                    ),
                    ("selection_field", "names the column that a clause tests"),
                    (
                        "value",
                        "is the value of a column that a checked box selects",
                    ),
                ];
                let clause = clause.into_iter().find(|(param, _)| given(param).is_some());
                if let Some((param, does)) = clause {
                    return Err(call.error_at(
                        at(param),
                        format!(
                            "`{param}` {does}, and {name} sets the variable `{variable}` and \
                             writes no clause: leave out `{param}`"
                        ),
                    ));
                }
                let column_type = column.map(|column| call.type_of(column)).transpose()?;
                // The type of the values that the call fits or lists, when its text gives one.
                let values = column_type.as_ref().or(listed.as_ref());
                let Some(ty) = spec.kind.domain_type(declared) else {
                    let item = values.map_or_else(|| "T".to_string(), described);
                    let (sets, expected) = match spec.kind {
                        WidgetKind::RangeSlider => (
                            "a `STRUCT<low T, high T>` of the values at its two thumbs",
                            format!("STRUCT<low {item}, high {item}>"),
                        ),
                        WidgetKind::Checkboxes => (
                            "an `ARRAY<T>` of its checked items",
                            format!("ARRAY<{item}>"),
                        ),
                        _ => ("a `BOOL`, whether its box is checked", "BOOL".to_string()),
                    };
                    return Err(call.error_at(
                        0,
                        format!(
                            "{name} sets its variable to {sets}, and `{variable}` is of type \
                             {}: declare it as `DECLARE {variable} {expected}`",
                            described(declared)
                        ),
                    ));
                };
                if spec.kind == WidgetKind::Checkbox {
                    if column.is_some() {
                        return Err(call.error_at(
                            1,
                            format!(
                                "checkbox sets the variable `{variable}` to whether its box is \
                                 checked, so it takes its target alone, as \
                                 `checkbox(&{variable})`: leave out the column"
                            ),
                        ));
                    }
                    return Ok(Planned::Aggregate {
                        having: None,
                        func: udaf.clone(),
                        args: positional(call.values()),
                        filter: None,
                        result: None,
                    });
                }
                let example = match interval {
                    true => "[0, 10]",
                    false => "['a', 'b']",
                };
                match (column, given("domain")) {
                    (Some(_), Some(_)) => {
                        return Err(call.error_at(
                            at("domain"),
                            format!(
                                "`domain` gives {name} a domain, and {name} fits the domain of \
                                 the variable `{variable}` to its column: leave out the \
                                 column, or leave out `domain`"
                            ),
                        ))
                    }
                    (None, None) => {
                        return Err(super::CallError::call(format!(
                            "{name} of the variable `{variable}` takes a column, to whose \
                             values it fits its domain, as `{name}(&{variable}, year)`, or a \
                             `domain`, as `{name}(&{variable}, domain => {example})`"
                        )))
                    }
                    _ => {}
                }
                if interval && !runs(&ty) {
                    return Err(call.error_at(
                        0,
                        format!(
                            "{name} runs over numbers, dates, or timestamps, and it sets \
                             `{variable}` to values of type {}: a radio group or a check box \
                             list takes such values as its items",
                            described(&ty)
                        ),
                    ));
                }
                // The values of the column, and the constants of the domain, are of the type
                // of the values that the widget sets, to which a constant coerces as a literal
                // does.
                let want = Ty::of_arrow(&ty);
                let fault = match (&column_type, &listed) {
                    (Some(found), _) if Ty::of_arrow(found) != want => {
                        Some((0, found, "a column", "cast the column"))
                    }
                    (None, Some(found))
                        if (Ty::of_arrow(found).zip(want.as_ref()))
                            .is_none_or(|(found, want)| coercion(&found, true, want).is_none()) =>
                    {
                        Some((
                            at("domain"),
                            found,
                            "a domain",
                            "write the domain in that type",
                        ))
                    }
                    _ => None,
                };
                if let Some((index, found, over, fix)) = fault {
                    return Err(call.error_at(
                        index,
                        format!(
                            "the variable `{variable}` is of type {}, and {name} over {over} \
                             of {} values sets a value of type {}: declare `{variable}` as \
                             that type, or {fix}",
                            described(declared),
                            described(found),
                            described(&spec.kind.value_type(found)),
                        ),
                    ));
                }
                ty
            }
        };
        if let Some(domain) = Ty::of_arrow(&ty) {
            domain.key(name).map_err(|message| call.error_at(0, message))?;
        }
        // An explicit domain, a list, takes no fit option, which fits a domain to values.
        if listed.is_some() {
            let fit = ["zero", "nice", "pin", "domain_empty", "sort"]
                .into_iter()
                .find(|fit| given(fit).is_some());
            if let Some(fit) = fit {
                return Err(call.error_at(
                    at(fit),
                    format!(
                        "`{fit}` fits a domain to values, and `domain` gives {name} an explicit \
                         domain: leave out `{fit}`, or give the values to fit as \
                         `domain(summary => ...)`"
                    ),
                ));
            }
        }
        if interval {
            if !runs(&ty) {
                return Err(call.error_at(
                    1,
                    format!(
                        "{name} runs over numbers, dates, or timestamps, and its column is a \
                         {}: a radio group or a check box list takes the values of such a \
                         column as its items",
                        described(&ty)
                    ),
                ));
            }
            // A domain of dates or timestamps fits as a time scale does, without `zero` and
            // without `nice`.
            let temporal = match &ty {
                DataType::Dictionary(_, values) => values.is_temporal(),
                ty => ty.is_temporal(),
            };
            let fit = ["zero", "nice"]
                .into_iter()
                .find(|fit| given(fit).is_some());
            if let (true, Some(fit)) = (temporal, fit) {
                let holds = match &variable {
                    Some((variable, _)) => {
                        format!("{name} sets `{variable}` to values of type")
                    }
                    None => format!("the column of {name} is a"),
                };
                return Err(call.error_at(
                    at(fit),
                    format!(
                        "`{fit}` fits a domain of numbers, and {holds} {}: leave out `{fit}`, \
                         and give the ends of the domain with `domain`, as `domain => [DATE \
                         '2020-01-01', DATE '2021-01-01']`",
                        described(&ty)
                    ),
                ));
            }
            if let Some(item) = &listed {
                if !runs(item) {
                    return Err(call.error_at(
                        at("domain"),
                        format!(
                            "the domain of {name} holds its two ends, which are numbers, \
                             dates, or timestamps, not {} values",
                            described(item)
                        ),
                    ));
                }
            }
        }
        if interval {
            if let Some(step) = given("step") {
                if matches!(Ty::of_arrow(&call.type_of(step)?), Some(Ty::Calendar | Ty::Interval)) {
                    return Err(call.error_at(
                        at("step"),
                        format!("{name}(): `step` takes an interval of days and smaller units, since a month has no fixed length"),
                    ));
                }
            }
        }
        // A slider of a variable selects no bin, so its `step` stays optional.
        if spec.kind == WidgetKind::Slider && variable.is_none() && given("step").is_none() {
            let comparison = given("comparison");
            let equal = match comparison {
                None => true,
                Some(Expr::Literal(value, _)) => value
                    .try_as_str()
                    .flatten()
                    .is_some_and(|value| value == "equal"),
                Some(_) => false,
            };
            // The values of a column of integers or of dates are whole steps apart, so the
            // slider steps by 1 or by a day and selects the rows of one value.
            let whole = match &ty {
                DataType::Dictionary(_, values) => values.is_integer(),
                DataType::Date32 => true,
                ty => ty.is_integer(),
            };
            if equal && !whole {
                return Err(call.error_at(
                    1,
                    "an `'equal'` slider, the default, selects the rows in the bin of its step, \
                     so slider over a column that holds neither integers nor dates takes a \
                     `step`, as `step => 0.5`, or another `comparison`: `'at_least'` or \
                     `'at_most'`",
                ));
            }
        }
        if spec.kind == WidgetKind::Checkbox && given("value").is_none() {
            return Err(super::CallError::call(
                "checkbox takes `value`, the value of its column that a checked box selects, \
                 as `value => TRUE`",
            ));
        }
        Ok(Planned::Aggregate {
            having: None,
            func: udaf.clone(),
            args: positional(call.values()),
            filter: None,
            result: None,
        })
    });
    let (query, result) = match spec.kind {
        WidgetKind::TextInput => (
            "DECLARE search STRING DEFAULT ''; IMPORT MODULE avenger.controls.text_input; FROM one_row |> AGGREGATE text_input(&search, placeholder => 'Find a movie') AS controls",
            "Each edit updates `search`.",
        ),
        WidgetKind::Slider => (
            "DECLARE f SELECTION; IMPORT MODULE avenger.controls.slider; FROM penguins |> \
             AGGREGATE slider(&f, body_mass_g, comparison => 'at_least') AS chart",
            "A slider over the body masses, whose selection `f` selects the penguins at or \
             above the thumb's mass.",
        ),
        WidgetKind::RangeSlider => (
            "DECLARE f SELECTION; IMPORT MODULE avenger.controls.range_slider; FROM penguins |> \
             AGGREGATE range_slider(&f, body_mass_g, nice => TRUE) AS chart",
            "A slider with two thumbs over the body masses, between round ends.",
        ),
        WidgetKind::Radio => (
            "DECLARE f SELECTION; IMPORT MODULE avenger.controls.radio; FROM penguins |> \
             AGGREGATE radio(&f, species, clear_label => 'All') AS chart",
            "A radio group of the species, with an item that selects every penguin.",
        ),
        WidgetKind::Checkboxes => (
            "DECLARE f SELECTION; IMPORT MODULE avenger.controls.checkboxes; FROM penguins |> \
             AGGREGATE checkboxes(&f, island) AS chart",
            "A check box for each island.",
        ),
        WidgetKind::Checkbox => (
            "DECLARE f SELECTION; IMPORT MODULE avenger.controls.checkbox; FROM penguins |> \
             AGGREGATE checkbox(&f, sex, value => 'female', title => 'Females') AS chart",
            "A check box that selects the female penguins when it is checked.",
        ),
    };
    let (variable_query, variable_result) = match spec.kind {
        WidgetKind::TextInput => (
            "DECLARE guess STRING DEFAULT ''; DECLARE attempts INT64; IMPORT MODULE avenger.controls.text_input; FROM one_row |> AGGREGATE text_input(&guess, submissions => &attempts, update => 'submit', clear_on_submit => TRUE) AS controls",
            "Enter publishes the guess, increments `attempts` and clears the field.",
        ),
        WidgetKind::Slider => (
            "DECLARE mass FLOAT64 DEFAULT 4000; IMPORT MODULE avenger.controls.slider; FROM \
             penguins |> AGGREGATE slider(&mass, body_mass_g) AS chart",
            "A slider over the body masses that sets the variable `mass`, which a query reads, \
             as `WHERE body_mass_g >= mass`.",
        ),
        WidgetKind::RangeSlider => (
            "DECLARE masses STRUCT<low FLOAT64, high FLOAT64> DEFAULT (3000.0, 5000.0); IMPORT \
             MODULE avenger.controls.range_slider; FROM penguins |> AGGREGATE \
             range_slider(&masses, body_mass_g) AS chart",
            "A slider with two thumbs that sets the variable `masses` to the masses at its \
             thumbs, which a query reads as `masses.low` and `masses.high`.",
        ),
        WidgetKind::Radio => (
            "DECLARE kind STRING; IMPORT MODULE avenger.controls.radio; FROM penguins |> \
             AGGREGATE radio(&kind, species, clear_label => 'All') AS chart",
            "A radio group that sets the variable `kind` to the chosen species, and to `NULL` \
             with `All` chosen.",
        ),
        WidgetKind::Checkboxes => (
            "DECLARE islands ARRAY<STRING> DEFAULT ['Biscoe', 'Dream']; IMPORT MODULE \
             avenger.controls.checkboxes; FROM penguins |> AGGREGATE checkboxes(&islands, island) \
             AS chart",
            "A check box for each island that sets the variable `islands` to the checked \
             islands, which a query reads, as `WHERE island IN UNNEST(islands)`.",
        ),
        WidgetKind::Checkbox => (
            "DECLARE trend BOOL DEFAULT TRUE; IMPORT MODULE avenger.controls.checkbox; FROM \
             penguins |> AGGREGATE checkbox(&trend, title => 'Trend line') AS chart",
            "A check box that sets the variable `trend` to whether it is checked.",
        ),
    };
    function
        .example(query, result)
        .example(variable_query, variable_result)
}

/// Whether a slider runs over values of the type `ty`: numbers, dates, or timestamps.
fn runs(ty: &DataType) -> bool {
    match ty {
        DataType::Dictionary(_, values) => runs(values),
        DataType::Date32 | DataType::Date64 | DataType::Timestamp(_, _) => true,
        // An array without elements, whose domain the bound call checks.
        DataType::Null => true,
        ty => ty.is_numeric(),
    }
}

/// Omission defers to CSS. Only child values can be NULL.
fn check_layout_options(
    call: &super::Call<'_>,
    start: usize,
    names: impl Iterator<Item = &'static str>,
) -> Result<(), super::CallError> {
    for (i, name) in (start..).zip(names) {
        if let Some(expr) = call.value(i) {
            if call.type_of(expr)? == DataType::Null
                || matches!(expr,Expr::Literal(value,_) if value.is_null())
            {
                return Err(call.error_at(
                    i,
                    format!("`{name}` cannot be NULL. Omit it to use the stylesheet."),
                ));
            }
        }
    }
    Ok(())
}

fn controls(function: Function) -> Function {
    function.chart_param(
        CONTROLS,
        CONTROLS_DOC,
        Takes {
            values: vec![Ty::Any],
            constructors: vec![own_builds("item", "item", true)],
            ..Takes::default()
        },
    )
}

fn item() -> Function {
    use avenger_chart_datafusion::functions::ITEM_OPTIONS;
    let udf = avenger_chart_datafusion::functions::item();
    let mut function = Function::scalar(
        "item",
        "Style a layout child or a control. In controls, use position, edges, anchors, dimensions, self-alignment and classes.",
    )
    .family(Family::Constructor)
    .param(
        "child",
        "The chart to place. A NULL chart is omitted unless reserve is true.",
    );
    let mut args = vec![any("child", true)];
    for (name, doc) in ITEM_OPTIONS.into_iter().zip([
        "Relative weight for distributing spare space. Defaults to zero.",
        "Relative shrink factor. Defaults to one.",
        "Initial main-axis size in pixels or 'auto' for the measured size.",
        "Minimum outer width for a row item.",
        "Maximum outer width for a row item.",
        "Minimum outer height for a column item.",
        "Maximum outer height for a column item.",
        "Cross-axis alignment: auto, start, center, end or stretch.",
        "Additional style classes for this occurrence.",
        "Keep a blank slot for a NULL or hidden child.",
        "One-based grid row. Supply with column or omit both for automatic placement.",
        "One-based grid column. Supply with row.",
        "Number of grid rows to occupy. Defaults to one.",
        "Number of grid columns to occupy. Defaults to one.",
        "Horizontal grid alignment within a cell. Use auto, start, center, end or stretch.",
        "Use static, relative or absolute placement.",
        "Offset from the top in pixels or CSS text.",
        "Offset from the right in pixels or CSS text.",
        "Offset from the bottom in pixels or CSS text.",
        "Offset from the left in pixels or CSS text.",
        "Name this in-flow box with a CSS dashed identifier.",
        "Reference a named box in the containing layout. Defaults to auto.",
        "Use center to center unpinned axes or none for normal alignment.",
        "Outer width in CSS pixels, including guides.",
        "Outer height in CSS pixels, including guides.",
    ]) {
        function = function.param(name, doc);
        let ty = match name {
            "position" | "anchor_name" | "position_anchor" | "position_area" | "align_self"
            | "justify_self" => Ty::String,
            "row" | "column" | "row_span" | "column_span" => Ty::Int64,
            "classes" => Ty::Array(Box::new(Ty::String)),
            "reserve" => Ty::Bool,
            "top" | "right" | "bottom" | "left" | "flex_basis" => Ty::Any,
            _ => Ty::Float64,
        };
        args.push(FormArg {
            named_only: true,
            ..arg(name, Accept::Value(ty), false)
        });
    }
    function.with_signature(
        Signature {
            args,
            result: Ty::Any,
            vars: vec![],
        },
        move |call| {
            check_layout_options(call, 1, ITEM_OPTIONS.into_iter())?;
            Ok(udf.call(
                call.values()
                    .into_iter()
                    .map(|v| v.unwrap_or_else(null))
                    .collect(),
            ))
        },
    ).example(
        "FROM UNNEST([1]) AS n |> SELECT layout(item(text_box(n), flex_grow => 1), text_box('end')) AS chart",
        "Give the first item the remaining width of the row.",
    )
}

fn child_param(function: Function, spec: &Composition, doc: &str) -> Function {
    if spec.kind.is_layout() {
        function.chart_param(
            "chart",
            doc,
            Takes {
                values: vec![Ty::Any],
                constructors: vec![own_builds("item", "item", false)],
                ..Takes::default()
            },
        )
    } else {
        function.param("chart", doc)
    }
}

fn composition_input(spec: &Composition, param: &ChartParam) -> (Takes, Accept) {
    let mut accepted = takes(param);
    let mut ty = ty_of(param.accepts);
    if spec.kind.is_layout() && avenger_chart_datafusion::functions::is_edge(param.name) {
        accepted.values.push(Ty::Float64);
        ty = Accept::Value(Ty::Any);
    }
    (accepted, ty)
}

/// The aggregate of a composition, which composes the charts of the rows of a group: the charts,
/// the key of a facet, then the options of its composition.
fn aggregate_composition(spec: &'static Composition) -> Function {
    let udaf = Arc::new(AggregateUDF::new_from_impl(CompositionDeclaration::new(
        spec,
    )));
    let mut function = Function::aggregate(aggregate_name(spec), summary(spec.doc))
        .description(spec.doc)
        .order_by()
        .family(Family::Composition);
    function.clauses.over = super::Over::Forbidden;
    function.clauses.having = false;
    if !spec.kind.takes_key() {
        function = function.note(ORDER_NOTE);
    }
    function = child_param(function, spec, CHART_DOC);
    let mut args = vec![any("chart", true)];
    if spec.kind.takes_key() {
        function = function.param("key", KEY_DOC);
        args.push(any("key", true));
    }
    for param in spec.params {
        let (accepted, ty) = composition_input(spec, param);
        function = function.chart_param(param.name, param.doc, accepted);
        args.push(arg(param.name, ty, param.required));
    }
    let signature = Signature {
        args,
        result: Ty::Chart,
        vars: Vec::new(),
    };
    function.with_signature(signature, move |call| {
        if spec.kind.is_layout() {
            check_layout_options(call, 1, spec.params.iter().map(|p| p.name))?;
        }
        Ok(Planned::Aggregate {
            having: None,
            func: udaf.clone(),
            args: positional(call.values()),
            filter: None,
            result: None,
        })
    })
}

/// The scalar of a layer or a concat, which composes the charts of a row: its charts by position,
/// in their order, then the options of its composition by name.
fn text_box() -> Function {
    let udf = crate::functions::text_box::udf();
    let mut function=Function::scalar("text_box","Display one formatted value as a chart with no axes.")
        .family(Family::Composition)
        .param("value","The value to display. NULL reserves an empty line.")
        .param("measure_over","Additional values to measure in the same style. The widest and tallest labels determine the minimum size.");
    let mut args = vec![
        any("value", true),
        FormArg {
            named_only: true,
            ..any("measure_over", false)
        },
    ];
    for param in avenger_chart::functions::text_options() {
        function = function.chart_param(param.name, param.doc, takes(param));
        args.push(FormArg {
            named_only: true,
            ..arg(param.name, ty_of(param.accepts), false)
        });
    }
    function.with_signature(
        Signature {
            args,
            result: Ty::Chart,
            vars: Vec::new(),
        },
        move |call| {
            Ok(udf.call(
                call.values()
                    .into_iter()
                    .map(|v| v.unwrap_or_else(null))
                    .collect(),
            ))
        },
    )
}

fn scalar_composition(spec: &'static Composition) -> Function {
    let udf = Arc::new(ScalarUDF::new_from_impl(CombineFunction::new(spec)));
    let mut function = Function::scalar(spec.name, summary(spec.doc))
        .description(spec.doc)
        .note(
            "A scalar composes the charts of a row, in the order of its arguments, and the \
             aggregate of the same name with `_agg` composes the charts of a group.",
        )
        .family(Family::Composition);
    let doc = if spec.kind.is_layout() {
        "Omit the charts to make a styleable box, as in `layout()` or `layout(classes => ['swatch'])`. If all supplied charts are NULL, the result is empty unless an item reserves a slot."
    } else {
        "The charts to compose, in their order. A `NULL` chart is no child."
    };
    function = child_param(function, spec, doc);
    let mut args = vec![FormArg {
        arity: Arity::Repeated,
        ..any("chart", true)
    }];
    for param in spec.params {
        let (accepted, ty) = composition_input(spec, param);
        function = function.chart_param(param.name, param.doc, accepted);
        args.push(FormArg {
            named_only: true,
            ..arg(param.name, ty, false)
        });
    }
    if spec.name == "layer" {
        function = controls(function);
        args.push(FormArg {
            named_only: true,
            ..arg(CONTROLS, Accept::Value(Ty::Any), false)
        });
    }
    let option_count = spec.params.len();
    let signature = Signature {
        args,
        result: Ty::Chart,
        vars: Vec::new(),
    };
    function.with_signature(signature, move |call| {
        if spec.kind.is_layout() {
            check_layout_options(call, 1, spec.params.iter().map(|p| p.name))?;
        }
        // The options, one for each parameter of `spec`, then the charts, as the function reads
        // them (`controls` is lowered into additional charts before planning).
        let options = (call.values().into_iter().skip(1).take(option_count))
            .map(|value| value.unwrap_or_else(null));
        Ok(udf.call(options.chain(call.rest()).collect()))
    })
}

fn datum() -> Function {
    let udf = Arc::new(ScalarUDF::new_from_shared_impl(Arc::new(
        KindFunction::new(Kind::Scaled),
    )));
    Function::scalar(
        Kind::Scaled.name(),
        "Gives a channel of a mark a constant that passes through the channel's scale.",
    )
    .description(
        "Use `datum` as the value of a channel with a scale, alone or in the channel's function, \
         as in `color => datum('Adelie')`, the color that the color scale gives the category \
         `Adelie`, or `color => color(datum('Adelie'), legend => FALSE)`. A constant on a \
         position passes through the scale without it, as `y => 0` does for a reference line, \
         and a value of the rows passes through the scale of any channel with one.",
    )
    .param("value", "The constant of the channel.")
    .form("(value: T) -> T where T: ANY", move |call| {
        Ok(udf.call(vec![call.arg(0)]))
    })
    .example(
        "FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, \
         color => datum('Adelie')) AS chart",
        "Every symbol has the color that the color scale gives `Adelie`.",
    )
}

fn value() -> Function {
    let udf = Arc::new(ScalarUDF::new_from_shared_impl(Arc::new(
        KindFunction::new(Kind::Direct),
    )));
    Function::scalar(
        Kind::Direct.name(),
        "Gives a channel of a mark a value that the mark draws as it is, without the channel's \
         scale.",
    )
    .description(
        "Use `value` as the value of a channel, alone or in the channel's function, as in \
         `fill => value(color)` for a column of CSS colors, or \
         `fill => fill(value(color), title => 'Color')`. A constant on a channel other than a \
         position is drawn as it is without it, as `fill => 'steelblue'` is. On a position, a \
         direct value is a fraction of the plot: `x => value(0.5)` is the middle of the plot's \
         width, and `y => value(0)` its bottom edge, at any size of the plot.",
    )
    .param(
        "value",
        "The value of the channel, a constant or an expression of the rows.",
    )
    .form("(value: T) -> T where T: ANY", move |call| {
        Ok(udf.call(vec![call.arg(0)]))
    })
    .example(
        "FROM penguins |> AGGREGATE AVG(body_mass_g) AS mass GROUP BY species \
         |> AGGREGATE mark_bar(x => species, y => mass, fill => value('steelblue')) AS chart",
        "Every bar is steel blue, and the chart has no color legend.",
    )
}

fn bin() -> Function {
    transform(
        Function::window(
            "bin",
            "Divides the range of numbers into bins of a round step, and returns the bounds of \
             the bin of each row.",
            Need::Forbidden,
            false,
        )
        .in_marks(DefaultWindow::Whole, true)
        .description(
            "`bin` computes over each partition of its `OVER` clause, which takes no `ORDER BY` \
             or frame: the bins of the rows of a partition share one step and one start. `OVER \
             ()` bins all the rows together. Without options, `bin` chooses the step so the \
             range holds at most 20 bins, from steps of a power of 10 divided by 5 or 2. The \
             bounds hold the values from `start` up to, but not including, `end`, and are `NULL` \
             for a value without a bin. Without an `extent`, the range of a partition does not \
             follow the selections of the script: `bin` reads it without what the conditions of \
             each `WHERE` test of a selection, so the bins of a histogram hold still while a \
             reader moves a brush. `extent_ignores => 'none'` reads it from the rows that every \
             condition keeps.",
        )
        .param(
            "value",
            "The number of each row. A `NULL`, `NaN` or infinite value has no bin.",
        )
        .param("maxbins", "The greatest number of bins. When omitted, 20.")
        .param("base", "The number base of the steps. When omitted, 10.")
        .param(
            "divide",
            "The factors by which a step can be divided to give more bins. When omitted, `[5, 2]`.",
        )
        .param(
            "extent",
            "The range to bin, as `[low, high]`. A value outside it has no bin. When omitted, the \
             range of the finite values of the partition.",
        )
        .param(
            "extent_ignores",
            "What the range of a partition ignores, for a call without `extent`: \
             `'selections'`, the conditions that test a selection, or `'none'`, so the bins \
             follow each selection, as the bins of the rows that a brush selects do. When \
             omitted, `'selections'`.",
        )
        .param(
            "span",
            "The length of the range that chooses the step, in place of the length of the extent.",
        )
        .param(
            "step",
            "The step of the bins, in place of the step that `bin` chooses.",
        )
        .param(
            "steps",
            "The steps that `bin` chooses from: the smallest that gives at most `maxbins` bins.",
        )
        .param("minstep", "The smallest step. When omitted, 0.")
        .param(
            "nice",
            "Whether the first bin starts at a whole multiple of the step. When omitted, `TRUE`. \
             With `FALSE`, the first bin starts at the low end of the range.",
        )
        .param("anchor", "A value at which a bin starts."),
        "(value: T[, maxbins => FLOAT64][, base => FLOAT64][, divide => ARRAY<FLOAT64>][, extent \
         => ARRAY<FLOAT64>][, extent_ignores => STRING][, span => FLOAT64][, step => FLOAT64][, \
         steps => ARRAY<FLOAT64>][, minstep => FLOAT64][, nice => BOOL][, anchor => FLOAT64]) -> \
         STRUCT<start FLOAT64, end FLOAT64> where T: INT64 | NUMERIC | BIGNUMERIC | FLOAT64",
        bin_window,
    )
    .example(
        "FROM UNNEST([1.0, 7.0, 12.0, 18.0, 25.0]) AS x |> EXTEND bin(x, maxbins => 3) OVER () \
         AS b |> ORDER BY x",
        "x | b\n1.0 | STRUCT(0.0 AS start, 10.0 AS end)\n7.0 | STRUCT(0.0 AS start, 10.0 AS \
         end)\n12.0 | STRUCT(10.0 AS start, 20.0 AS end)\n18.0 | STRUCT(10.0 AS start, 20.0 AS \
         end)\n25.0 | STRUCT(20.0 AS start, 30.0 AS end)",
    )
    .example(
        "FROM UNNEST([1.0, 7.0, 12.0]) AS x |> EXTEND bin(x, extent => [0, 10], step => 5) OVER \
         () AS b |> ORDER BY x",
        "x | b\n1.0 | STRUCT(0.0 AS start, 5.0 AS end)\n7.0 | STRUCT(5.0 AS start, 10.0 AS \
         end)\n12.0 | NULL",
    )
}

fn timeunit() -> Function {
    transform(
        Function::window(
            "timeunit",
            "Returns the calendar unit, such as the month or the quarter, that holds each date \
             or instant.",
            Need::Forbidden,
            false,
        )
        .in_marks(DefaultWindow::Whole, true)
        .description(
            "`timeunit` takes no `ORDER BY` or frame in its `OVER` clause. Without a `unit`, it \
             chooses one unit for each partition, from the rows of the partition without what \
             the conditions of each `WHERE` test of a selection, so the units hold still while a \
             reader moves a brush. `unit_ignores => 'none'` chooses it from the rows that every \
             condition keeps. With a `unit`, the partitions don't matter, so `OVER ()` serves. A count steps evenly across the longer units, so `'7 days'` are \
             weeks, and a count that divides a longer unit, such as `'15 minutes'` or `'3 \
             months'`, starts again at each start of the longer unit. The result holds the start \
             of the unit, the start of the next unit, and the text of the unit with its \
             calendar, such as `'month'`, `'3 months'`, or `'week(1)'`.",
        )
        .param(
            "value",
            "The `DATE`, `DATETIME` or `TIMESTAMP` of each row. A `TIMESTAMP` takes its units in \
             the civil time of its time zone.",
        )
        .param(
            "unit",
            "The unit, such as `'month'`, which holds a span of time and takes a count and a \
             plural, as in `'15 minutes'` or `'3 months'`, or a collapsing unit, such as \
             `'month_of_year'`, which maps each value into one reference year. The units of \
             weeks name the first day of their weeks in parentheses, as GoogleSQL's `DAYOFWEEK` \
             numbers it, from 1 for Sunday to 7 for Saturday, as in `'week(2)'` for weeks that \
             start on Monday, and the fiscal units name the first month of their fiscal years, as \
             in `'fiscal_quarter(10)'`. Without one, a unit takes `week_start` or \
             `fiscal_year_start`. When omitted, `timeunit` chooses one unit for each partition.",
        )
        .param(
            "unit_ignores",
            "What the rows that choose the unit ignore, for a call without `unit`: \
             `'selections'`, the conditions that test a selection, or `'none'`, so the unit \
             follows each selection. When omitted, `'selections'`.",
        )
        .param(
            "min_unit",
            "The shortest unit that `timeunit` can choose. When omitted, the shortest is the \
             resolution of the data, such as `'month'` for values that are all first days of \
             months.",
        )
        .param(
            "maxbins",
            "The greatest number of units that a chosen unit gives the partition. When omitted, \
             20.",
        )
        .param(
            "week_start",
            "The first day of a week, as GoogleSQL's `DAYOFWEEK` numbers it, from 1 for Sunday \
             to 7 for Saturday, such as 2 for Monday. When omitted, 1, so weeks start on Sunday, \
             as GoogleSQL's `WEEK` does.",
        )
        .param(
            "fiscal_year_start",
            "The number of the month, from 1 to 12, in which a fiscal year starts, such as 10 for \
             October.",
        ),
        "(value: T[, unit => STRING][, unit_ignores => STRING][, min_unit => STRING][, maxbins \
         => INT64][, week_start => INT64][, fiscal_year_start => INT64]) -> STRUCT<start T, end \
         T, unit STRING> where T: DATE | DATETIME | TIMESTAMP",
        timeunit_window,
    )
    .example(
        "FROM UNNEST([DATE '2024-01-15', DATE '2024-02-03', DATE '2024-02-28']) AS day |> \
         EXTEND timeunit(day, unit => 'month') OVER () AS u |> ORDER BY day",
        "day | u\nDATE '2024-01-15' | STRUCT(DATE '2024-01-01' AS start, DATE '2024-02-01' AS \
         end, 'month' AS unit)\nDATE '2024-02-03' | STRUCT(DATE '2024-02-01' AS start, DATE \
         '2024-03-01' AS end, 'month' AS unit)\nDATE '2024-02-28' | STRUCT(DATE '2024-02-01' AS \
         start, DATE '2024-03-01' AS end, 'month' AS unit)",
    )
}

/// The mapping of a function that the pass plans itself.
fn planned_by_the_pass(_: &super::Call) -> Result<Planned, super::CallError> {
    Err(super::CallError::call(
        "the pass plans this function itself",
    ))
}

fn selected() -> Function {
    Function::scalar(
        "selected",
        "Whether the selection selects each row, with what an empty selection selects and the \
         marks whose clauses it skips.",
    )
    .description(
        "A selection's name reads as a `BOOL` of each row wherever the row's columns are in \
         scope, as `WHERE brush`, and `selected` is the same test with options. A selection \
         that holds no clause selects every row, or none with `empty => 'none'`. A chart that \
         filters by a selection that its own mark writes names the mark in `exclude`, so its \
         rows do not change under the pointer.",
    )
    .param(
        "selection",
        "A selection of the script, by its `DECLARE ... SELECTION`.",
    )
    .param(
        "empty",
        "What the selection selects while it holds no clause: `'all'`, every row, or `'none'`. \
         When omitted, it is `'all'`.",
    )
    .param(
        "exclude",
        "A writer id or array of ids. Skip all clauses from these writers across all partitions.",
    )
    .param(
        "exclude_partition",
        "A writer id or array of ids. Skip only clauses whose partition matches the current row's grouping columns.",
    )
    .form(
        "(selection: ANY[, empty => ONEOF('all', 'none')][, exclude => ANY][, exclude_partition => ANY]) -> BOOL",
        planned_by_the_pass,
    )
}

fn lump() -> Function {
    Function::window(
        "lump",
        "Keeps the heaviest categories of each partition, or the categories that a condition \
         keeps, and lumps the rest into an Other group.",
        Need::Forbidden,
        false,
    )
    .in_marks(DefaultWindow::Whole, true)
    .description(
        "`lump` decides each category of each partition of its `OVER` clause, which takes no \
         `ORDER BY` or frame, and returns the lump of each row's category: \
         `STRUCT<value, other, weight, category_count>`. For a kept category, `value` is the \
         category, `other` is `NULL`, `weight` is its weight, and `category_count` is 1. For the \
         Other group, `value` is `NULL`, `other` is the label, `weight` is the weight of all \
         the rows of the lumped categories, and `category_count` is their number, for a label \
         such as \"Other (12)\". A call takes exactly one of `n` and `keep`. The plan groups the \
         rows by the partition and the category and joins the decisions back to the rows, so \
         it reads its input more than once.",
    )
    .param("category", "The category of each row.")
    .param(
        "weight",
        "The weight of each category, an aggregate of the category's rows, such as \
         `SUM(tons)`. When omitted, the weight is `COUNT(*)`. It orders the window `ranked` of \
         `keep`: the categories from the heaviest, and by category on a tie.",
    )
    .param(
        "n",
        "The number of categories to keep in each partition, the first of the window `ranked`.",
    )
    .param(
        "keep",
        "The condition that keeps a category, evaluated once for each category. Like a \
         `HAVING` clause it compares aggregates of the category's rows, as `SUM(tons) > 1000`, \
         and like `QUALIFY` it can use windows over the categories of the partition, as \
         `COUNT(*) >= 0.05 * SUM(COUNT(*)) OVER ()` or `ROW_NUMBER() OVER ranked <= 5`. A \
         window in `keep` takes no `PARTITION BY`, and the NULL category isn't among the \
         categories of its windows. A `NULL` condition lumps the category.",
    )
    .param(
        "other",
        "The label of the Other group. When omitted, the label is `'Other'`.",
    )
    .param(
        "null_category",
        "What happens to the `NULL` category, which `n` and `keep` don't decide: `'keep'` \
         keeps it as a category of its own, `'other'` lumps it into the Other group, and \
         `'drop'` gives its rows a `NULL` lump. When omitted, it is `'keep'`.",
    )
    .form(
        "(category: ANY[, weight => ANY][, n => CONST INT64][, keep => BOOL][, other => CONST \
         STRING][, null_category => ONEOF('keep', 'other', 'drop')]) -> STRUCT<value ANY, other \
         STRING, weight FLOAT64, category_count INT64>",
        planned_by_the_pass,
    )
    .example(
        "FROM UNNEST(['a', 'a', 'a', 'b', 'b', 'c']) AS port |> EXTEND lump(port, n => 1) OVER \
         () AS l |> SELECT DISTINCT port, l.value AS value, l.other AS other, l.category_count \
         AS categories",
        "port | value | other | categories\n'a' | 'a' | NULL | 1\n'b' | NULL | 'Other' | \
         2\n'c' | NULL | 'Other' | 2",
    )
    .example(
        "FROM UNNEST([STRUCT('a' AS port, 5.0 AS tons), STRUCT('b', 1.0), STRUCT('c', 4.0)]) \
         |> EXTEND lump(port, weight => SUM(tons), keep => SUM(tons) >= 0.25 * SUM(SUM(tons)) \
         OVER ()) OVER () AS l |> SELECT port, l.value AS value, l.weight AS weight",
        "port | value | weight\n'a' | 'a' | 5.0\n'b' | NULL | 1.0\n'c' | 'c' | 4.0",
    )
}

/// The arguments of `impute` after its input, which a pipe `CALL` passes.
const IMPUTE_ARGS: &str = "key: ANY, group_columns: ARRAY<ANY>, column: ANY[, value => ANY][, \
     method => ONEOF('avg', 'median', 'min', 'max')][, frame => ARRAY<INT64>][, keys => \
     ARRAY<ANY>][, extra_keys => ARRAY<ANY>][, fill_gaps => ANY][, flag => CONST STRING][, \
     partition_by => ARRAY<ANY>]";

fn impute() -> Function {
    Function::table(
        "impute",
        "Adds the rows that each group lacks, one for each key that the group has no row of, \
         with an imputed value.",
    )
    .description(
        "A pipe `CALL impute(...)` imputes the rows of its input, and `FROM impute(TABLE t, \
         ...)` the rows of a table. For each group, the distinct combination of the group \
         columns, and each key, `impute` adds a row when the group has no row of the key. The \
         keys are `keys`, or the distinct keys of the input that aren't `NULL`, and \
         `extra_keys`. An added row holds the key, the group columns, the partition columns, \
         and the imputed value, and `NULL` in its other columns; the rows of the input stay as \
         they are. The added rows follow the rows of their partition, by group in the order of \
         the groups' first rows, then by key. `impute` reads its input once, into memory.",
    )
    .param("input", "In `FROM`, the table to impute, as `TABLE name`.")
    .param("key", "The column of the keys, such as a month.")
    .param(
        "group_columns",
        "The group columns, as an array of columns, such as `[region]`, or `[]` for one group.",
    )
    .param("column", "The column of the values to impute.")
    .param(
        "value",
        "The value of the added rows. The column takes the common type of its values and \
         `value`. A call takes exactly one of `value` and `method`.",
    )
    .param(
        "method",
        "The aggregate of the group's values that gives the value of an added row: `'avg'`, \
         `'median'`, `'min'` or `'max'`. The column takes the type of the aggregate.",
    )
    .param(
        "frame",
        "The rows of the group around an added row, in key order, whose values `method` \
         aggregates, as `[-2, 2]`: the bounds before and after the row, `NULL` for an \
         unbounded side. When omitted, `method` aggregates the whole group.",
    )
    .param(
        "keys",
        "The keys, in place of the keys of the input, as an array of constants.",
    )
    .param(
        "extra_keys",
        "Keys to add to the keys of the input, as an array of constants.",
    )
    .param(
        "fill_gaps",
        "Adds the gaps of the sequence of the keys to the keys: the bins, time units, dates or \
         numbers between the keys that no row has. `TRUE` fills the gaps of a key from `bin` \
         or `timeunit`; a unit, such as `'month'`, those of a `DATE` or `TIMESTAMP` key; and a \
         struct with any of `start`, `end` and `step` a sequence of its own, whose missing \
         fields come from the keys. A number key needs a `step`. The range is half-open, from \
         `start` up to `end`.",
    )
    .param(
        "flag",
        "The name of a `BOOL` column to add, `TRUE` in the added rows, such as `'imputed'`.",
    )
    .param(
        "partition_by",
        "The columns whose values `impute` imputes apart, as an array of columns: each \
         partition has its own keys, groups and gaps.",
    )
    .form(&format!("({IMPUTE_ARGS}) -> TABLE"), planned_by_the_pass)
    .form(
        &format!("(input: TABLE, {IMPUTE_ARGS}) -> TABLE"),
        planned_by_the_pass,
    )
    .example(
        "FROM UNNEST([STRUCT('a' AS g, 1 AS k, 10 AS v), STRUCT('a', 2, 20), STRUCT('b', 1, \
         5)]) |> SELECT * |> CALL impute(k, [g], v, value => 0)",
        "g | k | v\n'a' | 1 | 10\n'a' | 2 | 20\n'b' | 1 | 5\n'b' | 2 | 0",
    )
}

/// The window transform `function` of the form `declaration`, whose options are named arguments
/// after its value. `window` builds the window function of a call from its options.
/// The window function of a call of a transform, and its arguments after the value, such as the
/// struct of its options.
type TransformWindow = (Arc<WindowUDF>, Vec<Expr>);

fn transform(
    function: Function,
    declaration: &str,
    window: fn(&Options) -> Result<TransformWindow, super::CallError>,
) -> Function {
    let signature = Signature::parse(declaration).expect("the form of a transform");
    let names: Vec<String> = (signature.args.iter())
        .map(|arg| arg.param.clone())
        .collect();
    function.with_signature(signature, move |call| {
        let options = Options {
            call,
            names: &names,
        };
        let (window, options) = window(&options)?;
        Ok(Planned::Window {
            func: WindowFunctionDefinition::WindowUDF(window),
            args: [call.arg(0)].into_iter().chain(options).collect(),
            result: None,
        })
    })
}

/// The options of a call of a window transform, the constants of its named arguments: literals,
/// which the analysis checks, and script variables, which the transform checks when the query
/// runs.
struct Options<'c, 'a> {
    call: &'c super::Call<'a>,
    /// The names of the parameters of the form, the value's first.
    names: &'c [String],
}

impl Options<'_, '_> {
    fn index(&self, name: &str) -> usize {
        (self.names.iter())
            .position(|param| param == name)
            .expect("an option of the form")
    }

    /// The constant of the option `name`, when the call gives it as a literal, which the
    /// analysis checks. A parameter, such as a script variable, has no value until the plan
    /// binds it.
    fn value(&self, name: &str) -> Result<Option<ScalarValue>, super::CallError> {
        let index = self.index(name);
        let Some(expr) = self.call.value(index) else {
            return Ok(None);
        };
        if super::is_parameter(expr) {
            return Ok(None);
        }
        match constant(expr) {
            Ok(value) if value.is_null() => Err(self
                .call
                .error_at(index, format!("`{name}` takes a value, not NULL"))),
            Ok(value) => Ok(Some(value)),
            Err(_) => Err(self
                .call
                .error_at(index, format!("`{name}` takes a constant"))),
        }
    }

    fn number(&self, name: &str) -> Result<Option<f64>, super::CallError> {
        Ok(self.value(name)?.and_then(|value| match value {
            ScalarValue::Float64(number) => number,
            _ => None,
        }))
    }

    fn integer(&self, name: &str) -> Result<Option<i64>, super::CallError> {
        Ok(self.value(name)?.and_then(|value| match value {
            ScalarValue::Int64(number) => number,
            _ => None,
        }))
    }

    fn text(&self, name: &str) -> Result<Option<String>, super::CallError> {
        Ok(self
            .value(name)?
            .and_then(|value| value.try_as_str().flatten().map(str::to_string)))
    }

    fn boolean(&self, name: &str) -> Result<Option<bool>, super::CallError> {
        Ok(self.value(name)?.and_then(|value| match value {
            ScalarValue::Boolean(value) => value,
            _ => None,
        }))
    }

    fn numbers(&self, name: &str) -> Result<Option<Vec<f64>>, super::CallError> {
        let Some(ScalarValue::List(list)) = self.value(name)? else {
            return Ok(None);
        };
        let numbers = list.value(0);
        if numbers.null_count() > 0 {
            return Err(self.call.error_at(
                self.index(name),
                format!("`{name}` takes numbers, not NULL"),
            ));
        }
        Ok(Some(
            numbers.as_primitive::<Float64Type>().values().to_vec(),
        ))
    }

    /// The unit of the option `name`, when the call gives it.
    /// The unit of the option `name`, and the calendar that its text names.
    fn unit(&self, name: &str) -> Result<Option<(Unit, Option<UnitCalendar>)>, super::CallError> {
        let Some(text) = self.text(name)? else {
            return Ok(None);
        };
        match Unit::parse(&text) {
            Ok(unit) => Ok(Some(unit)),
            Err(DataFusionError::Plan(message)) => {
                let mut chars = message.chars();
                let message: String = (chars.next().into_iter())
                    .flat_map(char::to_uppercase)
                    .chain(chars)
                    .collect();
                Err(self.call.error_at(self.index(name), message))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Whether the call gives the option `name`.
    fn gives(&self, name: &str) -> bool {
        self.call.value(self.index(name)).is_some()
    }

    /// The options that the call gives, by name, as expressions of the plan, without the option
    /// `planned`, which chooses the plan of the call and is no value of it.
    fn given_without(&self, planned: &str) -> Vec<(String, Expr)> {
        (self.names.iter().enumerate().skip(1))
            .filter(|(_, name)| *name != planned)
            .filter_map(|(index, name)| Some((name.clone(), self.call.value(index)?.clone())))
            .collect()
    }

    /// What the call reads for the value of the option `given`, such as the `extent` of a `bin`:
    /// nothing when the call gives the value, and otherwise the rows that the option `ignores`
    /// names, `'selections'` for the rows without the conditions of selections, which is the
    /// default, or `'none'` for the rows of the input.
    fn reads(&self, given: &str, ignores: &str) -> Result<Reads, super::CallError> {
        let error = |message: String| Err(self.call.error_at(self.index(ignores), message));
        match (self.gives(given), self.gives(ignores)) {
            (true, true) => error(format!(
                "`{ignores}` names the rows that give a call its `{given}`, and this call gives \
                 `{given}`"
            )),
            (true, false) => Ok(Reads::Nothing),
            (false, false) => Ok(Reads::ExtentRows),
            (false, true) => match self.text(ignores)?.as_deref() {
                Some("selections") => Ok(Reads::ExtentRows),
                Some("none") => Ok(Reads::Input),
                _ => error(format!("`{ignores}` takes `'selections'` or `'none'`")),
            },
        }
    }

    /// An error of an option, at its argument.
    fn error(&self, error: OptionError) -> super::CallError {
        self.call.error_at(self.index(error.option), error.message)
    }
}

/// The window of a call of `bin`.
fn bin_window(o: &Options) -> Result<TransformWindow, super::CallError> {
    let mut options = BinOptions::default();
    if let Some(maxbins) = o.number("maxbins")? {
        options.maxbins = maxbins;
    }
    if let Some(base) = o.number("base")? {
        options.base = base;
    }
    if let Some(divide) = o.numbers("divide")? {
        options.divide = divide;
    }
    if let Some(extent) = o.numbers("extent")? {
        let [low, high] = extent[..] else {
            return Err(o.call.error_at(
                o.index("extent"),
                "`extent` takes two numbers, as `[low, high]`",
            ));
        };
        options.extent = Some([low, high]);
    }
    options.span = o.number("span")?;
    options.step = o.number("step")?;
    options.steps = o.numbers("steps")?;
    if let Some(minstep) = o.number("minstep")? {
        options.minstep = minstep;
    }
    if let Some(nice) = o.boolean("nice")? {
        options.nice = nice;
    }
    options.anchor = o.number("anchor")?;
    options.check().map_err(|error| o.error(error))?;
    let reads = o.reads("extent", "extent_ignores")?;
    let options = bin::options(o.given_without("extent_ignores"))?;
    Ok((bin::window(reads), vec![options]))
}

/// The window of a call of `timeunit`.
fn timeunit_window(o: &Options) -> Result<TransformWindow, super::CallError> {
    let week_start = match o.integer("week_start")? {
        Some(n) => match WeekStart::from_number(n) {
            Some(day) => Some(day),
            None => {
                return Err(o.call.error_at(
                    o.index("week_start"),
                    format!(
                        "The week_start of timeunit is a day from 1 for Sunday to 7 for Saturday, \
                         not {n}"
                    ),
                ))
            }
        },
        None => None,
    };
    let (unit, min_unit) = (o.unit("unit")?, o.unit("min_unit")?);
    let mut options = TimeUnitOptions {
        unit: unit.map(|(unit, _)| unit),
        maxbins: o.integer("maxbins")?,
        min_unit: min_unit.map(|(unit, _)| unit),
        week_start,
        fiscal_year_start: o.integer("fiscal_year_start")?,
    };
    // A unit's text names its calendar, which sets the options.
    for (name, unit) in [("unit", unit), ("min_unit", min_unit)] {
        let calendar = unit.and_then(|(_, calendar)| calendar);
        (options.take_calendar(name, calendar)).map_err(|error| o.error(error))?;
    }
    options.check().map_err(|error| o.error(error))?;
    let value = o.call.type_of(&o.call.arg(0))?;
    options.check_type(&value).map_err(|error| o.error(error))?;
    let reads = o.reads("unit", "unit_ignores")?;
    let options = timeunit::options(o.given_without("unit_ignores"))?;
    Ok((timeunit::window(reads), vec![options]))
}
