//! Widget functions edit variables. The host binds each variable's name and
//! initial value, which supplies the type even when the value is null.
//! [`WidgetKind::value_type`] gives the output type for each domain type.
//!
//! The domain of a widget follows the domain of a scale. Without `domain`, the widget fits its
//! domain to a summary of its column: the least and the greatest value for a slider or a range
//! slider, and the distinct values for a radio group or a check box list, as
//! [`WidgetTemplate::summary`] tells a binding. The fit options, `zero`, `nice`, `pin`, and
//! `domain_empty` of a slider and `sort` of items, take the values that they take on a scale, and
//! `domain` takes an explicit list or `domain(summary => ...)`, a summary of constants.

use arrow::{
    array::{new_empty_array, Array, ArrayRef, AsArray, DurationMillisecondArray},
    compute::cast,
    datatypes::{DataType, Field, Fields, IntervalUnit, TimeUnit},
};
use prost::{bytes::Bytes, Message};

use super::{generated, Arg, ArgError, FormatSyntaxes, Param};
use crate::{
    builder::{from_fragment, to_fragment, Builder, Value},
    proto::{
        self, scale, widget, widget_domain, widget_summary_domain, WidgetDomain,
        WidgetSummaryDomain,
    },
    Chart, ChartError,
};

/// The kind of a widget function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    Slider,
    RangeSlider,
    Radio,
    Checkboxes,
    Checkbox,
    TextInput,
}

impl WidgetKind {
    /// What a widget of the kind fits its domain to, when its call gives no domain.
    fn summary(self) -> WidgetSummary {
        match self {
            Self::Slider | Self::RangeSlider => WidgetSummary::Extent,
            Self::Radio | Self::Checkboxes => WidgetSummary::Items,
            Self::Checkbox | Self::TextInput => WidgetSummary::None,
        }
    }

    /// The type of the value that a widget of the kind sets its variable to, over a domain of
    /// values of the type `domain`: that type for a slider and a radio group, a struct of the
    /// fields `low` and `high` of that type for a range slider, a list of that type for a check
    /// box list, and a Boolean for a check box, which has no domain.
    pub fn value_type(self, domain: &DataType) -> DataType {
        match self {
            Self::Slider | Self::Radio => domain.clone(),
            Self::RangeSlider => {
                let field = |name: &str| Field::new(name, domain.clone(), true);
                DataType::Struct(Fields::from(vec![field("low"), field("high")]))
            }
            Self::Checkboxes => DataType::List(Field::new_list_field(domain.clone(), true).into()),
            Self::TextInput => domain.clone(),
            Self::Checkbox => DataType::Boolean,
        }
    }

    /// The type of the values of the domain of a widget of the kind that sets a variable of the
    /// type `variable`, the inverse of [`WidgetKind::value_type`]: the values of a column that
    /// the widget fits its domain to are of this type, and so are the constants of its domain.
    /// For a check box, the Boolean of its variable. `None` for a variable whose type is not the
    /// type of a value of the kind, such as a number for a range slider.
    pub fn domain_type(self, variable: &DataType) -> Option<DataType> {
        match (self, variable) {
            (Self::Slider | Self::Radio, variable) => Some(variable.clone()),
            (Self::RangeSlider, DataType::Struct(fields)) => match &fields[..] {
                [low, high]
                    if low.name() == "low"
                        && high.name() == "high"
                        && low.data_type() == high.data_type() =>
                {
                    Some(low.data_type().clone())
                }
                _ => None,
            },
            (Self::Checkboxes, DataType::List(item)) => Some(item.data_type().clone()),
            (Self::TextInput, DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8) => {
                Some(variable.clone())
            }
            (Self::Checkbox, DataType::Boolean) => Some(DataType::Boolean),
            _ => None,
        }
    }
}

/// What a binding summarizes of the column of a widget, for the domain that the widget fits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WidgetSummary {
    /// Nothing: the widget has an explicit domain, a summary of constants, or no domain.
    None,
    /// The least and the greatest value that is not null, for a slider or a range slider.
    Extent,
    /// The distinct values that are not null, for a radio group or a check box list.
    Items,
}

/// A widget function: its name, its kind, its documentation, and its options, which a call gives
/// by name after its target and its column.
pub struct WidgetFunction {
    pub name: &'static str,
    pub kind: WidgetKind,
    pub doc: &'static str,
    pub params: &'static [Param],
    pub(crate) apply: fn(&mut Options, usize, &Arg) -> Result<(), ArgError>,
}

impl std::fmt::Debug for WidgetFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidgetFunction")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The built-in widget functions, including their arguments and output bindings.
pub fn widgets() -> &'static [WidgetFunction] {
    generated::WIDGETS
}

/// The widget function `name`.
pub fn widget(name: &str) -> Option<&'static WidgetFunction> {
    widgets().iter().find(|widget| widget.name == name)
}

/// The builder of the message of a widget's kind, which takes the options of the kind.
pub(crate) enum KindBuilder {
    Slider(Builder<proto::SliderWidget>),
    RangeSlider(Builder<proto::RangeSliderWidget>),
    Radio(Builder<proto::RadioWidget>),
    Checkboxes(Builder<proto::CheckboxesWidget>),
    TextInput(Builder<proto::TextInputWidget>),
    Checkbox(Builder<proto::CheckboxWidget>),
}

/// The options of a call, as the generated functions apply them: the options of every widget,
/// the options of its kind and the scale that holds its domain and fit options.
pub(crate) struct Options {
    pub(crate) widget: Builder<proto::Widget>,
    pub(crate) kind: KindBuilder,
    pub(crate) scale: Builder<proto::Scale>,
}

/// The target of a call: what the widget writes, and the type of the values of its domain.
struct Target {
    variable: String,
    initial: ArrayRef,
    column: bool,
    data_type: Option<DataType>,
}

/// A named OUT argument. Its initial value also determines its SQL type.
#[derive(Debug)]
pub struct WidgetOutput {
    pub name: &'static str,
    pub doc: &'static str,
    pub initial: fn() -> ArrayRef,
}

impl WidgetFunction {
    /// Optional outputs follow the primary target in declaration order.
    pub fn outputs(&self) -> &'static [WidgetOutput] {
        match self.kind {
            WidgetKind::TextInput => &[WidgetOutput {
                name: "submissions",
                doc: "An OUT INT64 variable without DEFAULT. Starts at zero and increments on each Enter, even for identical or empty text.",
                initial: || std::sync::Arc::new(arrow::array::Int64Array::from(vec![0])),
            }],
            _ => &[],
        }
    }

    pub fn has_column(&self) -> bool {
        self.kind.summary() != WidgetSummary::None
    }

    pub fn options_start(&self) -> usize {
        1 + self.outputs().len() + usize::from(self.has_column())
    }

    /// A call of the widget function, without arguments.
    pub fn call(&'static self) -> WidgetCall {
        let kind = match self.kind {
            WidgetKind::Slider => KindBuilder::Slider(Builder::default()),
            WidgetKind::RangeSlider => KindBuilder::RangeSlider(Builder::default()),
            WidgetKind::Radio => KindBuilder::Radio(Builder::default()),
            WidgetKind::Checkboxes => KindBuilder::Checkboxes(Builder::default()),
            WidgetKind::TextInput => KindBuilder::TextInput(Builder::default()),
            WidgetKind::Checkbox => KindBuilder::Checkbox(Builder::default()),
        };
        WidgetCall {
            function: self,
            options: Options {
                widget: Builder::default(),
                kind,
                scale: Builder::default(),
            },
            outputs: Vec::new(),
            target: None,
            selections: Vec::new(),
        }
    }
}

/// A call of a widget function, which takes its target and its options. Each step fails with the
/// first error of its arguments.
pub struct WidgetCall {
    function: &'static WidgetFunction,
    options: Options,
    outputs: Vec<Bytes>,
    target: Option<Target>,
    selections: Vec<(String, proto::SelectionResolution)>,
}

impl WidgetCall {
    /// Bind a supplied output to a variable with its current value.
    pub fn output(&mut self, role: &str, name: &str, initial: ArrayRef) -> Result<(), ArgError> {
        match (&mut self.options.kind, role) {
            (KindBuilder::TextInput(input), "submissions")
                if input.message.submissions.is_none() =>
            {
                input.message.submissions = Some(name.to_owned());
            }
            _ => return Err(ArgError::widget(format!("invalid output `{role}`"))),
        }
        let variable = proto::Variable::new(name, Value::scalar(initial));
        self.outputs.push(
            to_fragment(variable)
                .map_err(ArgError::invalid)?
                .encode_to_vec()
                .into(),
        );
        Ok(())
    }

    /// Include the document's selection declarations in the generated chart.
    pub fn selections(
        &mut self,
        selections: impl IntoIterator<Item = (String, proto::SelectionResolution)>,
    ) {
        self.selections.extend(selections);
    }

    /// Sets the target of the call to the variable `variable`, which the widget sets. `initial`
    /// is the value of the variable when the call runs, one value that can be null, in the type
    /// of the variable, which the chart declares as the first value of the variable. `column`
    /// tells whether the call reads a column of its rows, to whose values the widget fits its
    /// domain: a binding gives the summary of the column to [`WidgetTemplate::chart`] in the type
    /// that [`WidgetKind::domain_type`] gives for the type of the variable.
    pub fn variable(&mut self, variable: &str, initial: ArrayRef, column: bool) {
        self.target = Some(Target {
            data_type: self.function.kind.domain_type(initial.data_type()),
            variable: variable.to_string(),
            initial,
            column,
        });
    }

    /// Sets the options of the call from `args`, in the order of the function's options.
    pub fn options(&mut self, args: &[Option<Arg>]) -> Result<(), ArgError> {
        let params = self.function.params;
        if args.len() > params.len() {
            return Err(ArgError::arity(params.len(), args.len()));
        }
        for (index, (param, arg)) in params.iter().zip(args).enumerate() {
            if let Some(arg) = arg {
                (self.function.apply)(&mut self.options, index, arg)
                    .map_err(|error| error.within(param.name))?;
            }
        }
        Ok(())
    }

    /// Validate the variable and domain and build a template for this call.
    pub fn bind(self, syntaxes: FormatSyntaxes) -> Result<WidgetTemplate, ArgError> {
        let name = self.function.name;
        let kind = self.function.kind;
        let fail = |message: String| Err(ArgError::widget(message));
        let Some(target) = self.target else {
            return fail(format!("{name}() takes a variable as its target"));
        };
        let Options {
            widget: mut builder,
            kind: kind_builder,
            scale,
        } = self.options;
        // The domain and the fit options, which the scale holds, move into the widget's parts.
        let mut scale = builder.parts.embed("domain", scale);
        let Target {
            variable,
            initial,
            column,
            data_type,
        } = target;
        let Some(column_type) = data_type.as_ref() else {
            let sets = match kind {
                WidgetKind::RangeSlider => {
                    "a struct of the fields `low` and `high` of one type, the values \
                             at its two thumbs"
                }
                WidgetKind::TextInput => "a STRING",
                WidgetKind::Checkboxes => "a list of its checked items",
                _ => "a Boolean, whether its box is checked",
            };
            return fail(format!(
                "{name}() sets {sets}, and the variable `{variable}` holds {}",
                initial.data_type()
            ));
        };
        let domain = scale.domain.is_some();
        match (kind, column, domain) {
            (WidgetKind::TextInput, true, _) => return fail("text_input() takes no column".into()),
            (WidgetKind::TextInput, false, _) => {}
            (WidgetKind::Checkbox, true, _) => {
                return fail(format!(
                    "checkbox() sets the variable `{variable}` to whether its box is \
                             checked, so it takes its target alone, without a column"
                ))
            }
            (WidgetKind::Checkbox, false, _) => {}
            (_, true, true) => {
                return Err(ArgError::widget(format!(
                    "gives {name}() a domain, and {name}() fits the domain of the \
                             variable `{variable}` to its column: leave out the column, or \
                             leave out `domain`"
                ))
                .within("domain"))
            }
            (_, false, false) => {
                return fail(format!(
                    "{name}() of the variable `{variable}` takes a column, to whose \
                             values it fits its domain, or a `domain`"
                ))
            }
            _ => {}
        }
        let declared = proto::Variable::new(variable.as_str(), Value::scalar(initial));
        let declared = to_fragment(declared).map_err(ArgError::invalid)?;
        let holds = "the widget sets values of type";
        // The constants of the fit take the type of the domain's values.
        let values = &mut builder.parts.values;
        if let Some(value) = scale.pin.and_then(|pin| pin.value) {
            convert(values, value, column_type, holds, "pin")?;
        }
        if let Some(value) = scale.domain_empty {
            convert(values, value, column_type, holds, "domain_empty")?;
        }
        if let Some(scale::Sort::Preferred(value)) = scale.sort {
            convert(values, value, column_type, holds, "sort")?;
        }
        let fit = [
            ("zero", scale.zero.is_some()),
            ("nice", scale.nice.is_some()),
            ("pin", scale.pin.is_some()),
            ("domain_empty", scale.domain_empty.is_some()),
            ("sort", scale.sort.is_some()),
        ];
        let fit = fit.iter().find(|(_, set)| *set).map(|(name, _)| *name);
        let summary_of = |values: Option<proto::ValueRef>, scale: &proto::Scale| WidgetDomain {
            domain: Some(widget_domain::Domain::Summary(WidgetSummaryDomain {
                values,
                zero: scale.zero,
                nice: scale.nice.map(|nice| match nice {
                    scale::Nice::Enabled(enabled) => widget_summary_domain::Nice::Enabled(enabled),
                    scale::Nice::NiceCount(count) => widget_summary_domain::Nice::NiceCount(count),
                }),
                pin: scale.pin,
                domain_empty: scale.domain_empty,
                sort: scale.sort.map(|sort| match sort {
                    scale::Sort::Direction(direction) => {
                        widget_summary_domain::Sort::Direction(direction)
                    }
                    scale::Sort::Preferred(preferred) => {
                        widget_summary_domain::Sort::Preferred(preferred)
                    }
                }),
            })),
        };
        let mut summary = WidgetSummary::None;
        let domain = match (kind, scale.domain.take()) {
            (WidgetKind::Checkbox | WidgetKind::TextInput, _) => None,
            (_, None) => {
                summary = kind.summary();
                Some(summary_of(None, &scale))
            }
            (_, Some(scale::Domain::Explicit(values))) => {
                if let Some(fit) = fit {
                    return Err(ArgError::widget(format!(
                        "fits a domain to values, and `domain` gives {name}() an explicit \
                         domain: leave out `{fit}`, or give the values to fit as \
                         `domain(summary => ...)`"
                    ))
                    .within(fit_name(fit)));
                }
                convert(
                    &mut builder.parts.values,
                    values,
                    column_type,
                    holds,
                    "domain",
                )?;
                Some(WidgetDomain {
                    domain: Some(widget_domain::Domain::Explicit(values)),
                })
            }
            (_, Some(scale::Domain::Summary(values))) => {
                convert(
                    &mut builder.parts.values,
                    values,
                    column_type,
                    holds,
                    "domain",
                )?;
                Some(summary_of(Some(values), &scale))
            }
            (_, Some(scale::Domain::Selection(_))) => {
                return Err(ArgError::widget(format!(
                    "takes a list of values or `domain(summary => ...)` in {name}(), not the \
                     values of a selection"
                ))
                .within("domain"));
            }
        };
        let parts = &mut builder.parts;
        let kind_message = match kind_builder {
            KindBuilder::Slider(kind) => {
                let mut kind = parts.embed("slider", kind);
                duration(&mut parts.values, kind.step)?;
                (kind.variable, kind.domain) = (variable, domain);
                widget::Kind::Slider(kind)
            }
            KindBuilder::RangeSlider(kind) => {
                let mut kind = parts.embed("range_slider", kind);
                duration(&mut parts.values, kind.step)?;
                (kind.variable, kind.domain) = (variable, domain);
                widget::Kind::RangeSlider(kind)
            }
            KindBuilder::Radio(kind) => {
                let mut kind = parts.embed("radio", kind);
                (kind.variable, kind.domain) = (variable, domain);
                widget::Kind::Radio(kind)
            }
            KindBuilder::Checkboxes(kind) => {
                let mut kind = parts.embed("checkboxes", kind);
                (kind.variable, kind.domain) = (variable, domain);
                widget::Kind::Checkboxes(kind)
            }
            KindBuilder::TextInput(kind) => {
                let mut kind = parts.embed("text_input", kind);
                kind.variable = variable;
                widget::Kind::TextInput(kind)
            }
            KindBuilder::Checkbox(kind) => {
                let mut kind = parts.embed("checkbox", kind);
                kind.variable = variable;
                widget::Kind::Checkbox(kind)
            }
        };
        builder.message.kind = Some(kind_message);
        let fragment = to_fragment(builder).map_err(ArgError::invalid)?;
        let template = WidgetTemplate {
            name,
            widget: fragment.encode_to_vec().into(),
            summary,
            selections: self.selections,
            variables: std::iter::once(declared.encode_to_vec().into())
                .chain(self.outputs)
                .collect(),
        };
        // The chart of the widget over no rows is valid when the chart of every group is, apart
        // from the rules of the values themselves.
        let empty = (summary != WidgetSummary::None).then(|| new_empty_array(column_type));
        (template.chart(empty, syntaxes)).map_err(|error| ArgError::widget(describe(error)))?;
        Ok(template)
    }
}

/// The name of the fit option `name`, as the path of an error holds it.
fn fit_name(name: &str) -> &'static str {
    ["zero", "nice", "pin", "domain_empty", "sort"]
        .into_iter()
        .find(|known| *known == name)
        .expect("a fit option")
}

/// The reason of the error `error` of the chart of a widget, after the option of the call that
/// holds the invalid field, in place of the path of the field in the chart, which a call does not
/// write.
fn describe(error: ChartError) -> String {
    const KINDS: [&str; 6] = [
        "slider",
        "range_slider",
        "radio",
        "checkboxes",
        "checkbox",
        "text_input",
    ];
    match error {
        ChartError::Invalid { path, reason } => {
            // The path is that of the leaf, its widget, its kind, and then the kind's field.
            let option = (path.split('.'))
                .map(|step| step.split('[').next().unwrap_or(step))
                .find(|step| !matches!(*step, "root" | "widget") && !KINDS.contains(step));
            match option {
                Some(option) if option != "target" => format!("`{option}`: {reason}"),
                _ => reason,
            }
        }
        error => error.to_string(),
    }
}

/// Converts the constant at `value` of `values`, a scalar or a list, to the type `column_type` of
/// the values of the widget's domain, the type of its column or of the values that it sets: a
/// number to the type of numbers, and a string to the type of strings. A constant of another type
/// is the error of the option `option`, which names the type after `holds`.
fn convert(
    values: &mut [ArrayRef],
    value: proto::ValueRef,
    column_type: &DataType,
    holds: &str,
    option: &'static str,
) -> Result<(), ArgError> {
    let slot = &mut values[value.index as usize];
    let (found, list) = match slot.data_type() {
        DataType::List(item) => (item.data_type().clone(), true),
        data_type => (data_type.clone(), false),
    };
    if &found == column_type || found == DataType::Null {
        return Ok(());
    }
    let strings = |data_type: &DataType| {
        matches!(
            data_type,
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
        )
    };
    let converts = (found.is_numeric() && column_type.is_numeric())
        || (strings(&found) && strings(column_type));
    let target = match list {
        true => DataType::List(Field::new_list_field(column_type.clone(), true).into()),
        false => column_type.clone(),
    };
    let converted = match converts {
        true => cast(slot, &target).ok(),
        false => None,
    };
    match converted {
        Some(converted) => {
            *slot = converted;
            Ok(())
        }
        None => Err(ArgError::widget(format!(
            "holds values of type {found}, and {holds} {column_type}"
        ))
        .within(option)),
    }
}

/// Converts the step at `step` of `values` from an interval of days and smaller units, as a
/// binding without durations writes it, to the duration that the format takes for a domain of
/// dates or timestamps. An interval with months has no fixed length, so it is an error.
fn duration(values: &mut [ArrayRef], step: Option<proto::ValueRef>) -> Result<(), ArgError> {
    let Some(step) = step else {
        return Ok(());
    };
    let slot = &mut values[step.index as usize];
    if slot.is_null(0) {
        return Err(ArgError::widget("requires a non-null step".to_string()).within("step"));
    }
    let milliseconds = match slot.data_type() {
        DataType::Interval(IntervalUnit::MonthDayNano) => {
            let value = slot
                .as_primitive::<arrow::datatypes::IntervalMonthDayNanoType>()
                .value(0);
            (value.months == 0).then(|| {
                i64::from(value.days) * 86_400_000 + value.nanoseconds.div_euclid(1_000_000)
            })
        }
        DataType::Interval(IntervalUnit::DayTime) => {
            let value = slot
                .as_primitive::<arrow::datatypes::IntervalDayTimeType>()
                .value(0);
            Some(i64::from(value.days) * 86_400_000 + i64::from(value.milliseconds))
        }
        DataType::Duration(TimeUnit::Microsecond) => {
            let micros = slot
                .as_primitive::<arrow::datatypes::DurationMicrosecondType>()
                .value(0);
            if micros % 1000 != 0 {
                return Err(ArgError::widget(
                    "requires a whole number of milliseconds".to_string(),
                )
                .within("step"));
            }
            Some(micros / 1000)
        }
        DataType::Interval(IntervalUnit::YearMonth) => None,
        _ => return Ok(()),
    };
    match milliseconds {
        Some(milliseconds) => {
            *slot = std::sync::Arc::new(DurationMillisecondArray::from(vec![milliseconds]));
            debug_assert_eq!(slot.data_type(), &DataType::Duration(TimeUnit::Millisecond));
            Ok(())
        }
        None => Err(ArgError::widget(
            "takes an interval of days and smaller units, since a month has no fixed length"
                .to_string(),
        )
        .within("step")),
    }
}

/// A checked call of a widget function: the encoded fragment of its widget, whose fitted domain
/// lacks the values of its summary, what a binding summarizes of its column, the selections that
/// its chart declares, and the variable that the widget sets.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WidgetTemplate {
    name: &'static str,
    widget: Bytes,
    summary: WidgetSummary,
    /// The selections that the chart declares, each a name and a resolution.
    selections: Vec<(String, proto::SelectionResolution)>,
    /// Encoded output variables with their initial values.
    variables: Vec<Bytes>,
}

/// A widget template as bytes: the fields of [`WidgetTemplate`], which
/// [`WidgetTemplate::from_bytes`] reads, as a host that sends a plan of a chart writes them.
#[derive(Clone, PartialEq, Message)]
struct TemplateBytes {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bytes = "bytes", tag = "2")]
    widget: Bytes,
    /// 0 for no summary, 1 for an extent, and 2 for items.
    #[prost(uint32, tag = "3")]
    summary: u32,
    #[prost(message, repeated, tag = "4")]
    selections: Vec<SelectionBytes>,
    /// The primary variable followed by bound outputs in role order. Older readers reject the new chart version.
    #[prost(bytes = "bytes", repeated, tag = "5")]
    variables: Vec<Bytes>,
}

#[derive(Clone, PartialEq, Message)]
struct SelectionBytes {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(enumeration = "proto::SelectionResolution", tag = "2")]
    resolution: i32,
}

impl WidgetTemplate {
    /// The template as bytes, which [`WidgetTemplate::from_bytes`] reads.
    pub fn to_bytes(&self) -> Vec<u8> {
        TemplateBytes {
            name: self.name.to_string(),
            widget: self.widget.clone(),
            summary: match self.summary {
                WidgetSummary::None => 0,
                WidgetSummary::Extent => 1,
                WidgetSummary::Items => 2,
            },
            selections: (self.selections.iter())
                .map(|(name, resolution)| SelectionBytes {
                    name: name.clone(),
                    resolution: *resolution as i32,
                })
                .collect(),
            variables: self.variables.clone(),
        }
        .encode_to_vec()
    }

    /// The template of the bytes `bytes`, as [`WidgetTemplate::to_bytes`] writes them, or an error
    /// for bytes of no template, or of a widget function that this build does not know.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ChartError> {
        let invalid = |message: String| ChartError::invalid("", message);
        let decoded = TemplateBytes::decode(bytes).map_err(|error| invalid(error.to_string()))?;
        let function = super::widget(&decoded.name)
            .ok_or_else(|| invalid(format!("no widget function `{}`", decoded.name)))?;
        let summary = match decoded.summary {
            0 => WidgetSummary::None,
            1 => WidgetSummary::Extent,
            2 => WidgetSummary::Items,
            other => return Err(invalid(format!("no summary of a widget's column {other}"))),
        };
        let selections = (decoded.selections.into_iter())
            .map(|selection| {
                let resolution = proto::SelectionResolution::try_from(selection.resolution)
                    .map_err(|error| invalid(error.to_string()))?;
                Ok((selection.name, resolution))
            })
            .collect::<Result<_, ChartError>>()?;
        Ok(WidgetTemplate {
            name: function.name,
            widget: decoded.widget,
            summary,
            selections,
            variables: decoded.variables,
        })
    }

    /// The name of the widget function.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// What a binding summarizes of the widget's column over the rows of a group, which
    /// [`WidgetTemplate::chart`] takes.
    pub fn summary(&self) -> WidgetSummary {
        self.summary
    }

    /// The chart of the widget, whose root is a widget leaf, with the format syntaxes `syntaxes`.
    /// `values` are the values that a fitted domain fits, in the type of the widget's column, or
    /// for a widget of a variable in the type of the values of its domain, as
    /// [`WidgetTemplate::summary`] describes them, and `None` for a widget that fits none. The
    /// chart of a widget of a variable declares the variable with its first value.
    pub fn chart(
        &self,
        values: Option<ArrayRef>,
        syntaxes: FormatSyntaxes,
    ) -> Result<Chart, ChartError> {
        let fragment = proto::Fragment::decode(self.widget.clone())
            .map_err(|error| ChartError::invalid("", error.to_string()))?;
        let mut builder = from_fragment::<proto::Widget>(&fragment)?;
        let summary = match &mut builder.message.kind {
            Some(widget::Kind::Slider(kind)) => kind.domain.as_mut(),
            Some(widget::Kind::RangeSlider(kind)) => kind.domain.as_mut(),
            Some(widget::Kind::Radio(kind)) => kind.domain.as_mut(),
            Some(widget::Kind::Checkboxes(kind)) => kind.domain.as_mut(),
            _ => None,
        };
        let summary = summary.and_then(|domain| match &mut domain.domain {
            Some(widget_domain::Domain::Summary(summary)) => Some(summary),
            _ => None,
        });
        match (self.summary, summary, values) {
            (WidgetSummary::None, _, None) => {}
            (WidgetSummary::Extent | WidgetSummary::Items, Some(summary), Some(values)) => {
                let values = match values.data_type() {
                    DataType::Dictionary(_, item) => cast(&values, item)
                        .map_err(|error| ChartError::invalid("", error.to_string()))?,
                    _ => values,
                };
                let path = "domain.summary.values";
                summary.values = Some(builder.parts.value(path, Value::list(values)));
            }
            _ => {
                return Err(ChartError::invalid(
                    "",
                    format!(
                        "{}() takes the values of its summary when its domain fits them",
                        self.name
                    ),
                ))
            }
        }
        let selections = (self.selections.iter())
            .map(|(name, resolution)| proto::Selection::new(name.as_str(), *resolution));
        let variables = self
            .variables
            .iter()
            .map(|bytes| {
                let fragment = proto::Fragment::decode(bytes.clone())
                    .map_err(|error| ChartError::invalid("", error.to_string()))?;
                from_fragment::<proto::Variable>(&fragment)
            })
            .collect::<Result<Vec<_>, _>>()?;
        syntaxes
            .builder(proto::WidgetNode::new(builder))
            .selections(selections)
            .variables(variables)
            .build()
    }
}
