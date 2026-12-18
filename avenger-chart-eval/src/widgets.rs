//! The widgets of a chart: the controls that plots and widget leaves declare, which write clauses
//! of the chart's selections, set the chart's variables, or turn the chart's modes on and off.
//! The declarations of one id are one widget, whose spec and domain the evaluator prepares once,
//! and whose value is the clause of its id in the state of its selection, the value of its
//! variable, or whether the chart's modes are on. A widget draws in one place: the widget of plots
//! in the guide area of the node that holds them, and the widget of a leaf in its own cell.
//!
//! A summary domain of a widget fits by its fit fields as the domain of a scale does,
//! through the fit of avenger-scales. The extent of a slider or a range slider is the domain that
//! a linear scale fits from the values with the domain's `zero`, `nice`, `pin`, and
//! `domain_empty`, or that a time scale fits for dates and timestamps. The items of a radio group
//! or a check box list are the categories that an ordinal scale fits with the domain's `sort`,
//! without the null category. An explicit domain takes no fit.
//!
//! A slider or a range slider runs over numbers. Over dates or timestamps, its numbers are the
//! whole numbers that hold them in the type of its domain: the days of a `Date32`, the
//! milliseconds of a `Date64`, and the units of a `Timestamp`. Its step is a duration, its
//! readout shows dates or timestamps as the label engine formats them, and it writes the ends of
//! its clause and the value of its variable in the type of its domain.

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use arrow::{
    array::{
        new_null_array, Array, ArrayRef, AsArray, BooleanArray, Float64Array, Int64Array,
        ListArray, StructArray, UInt32Array,
    },
    buffer::OffsetBuffer,
    compute::{cast, filter, is_not_null, take},
    datatypes::{DataType, Float64Type, TimeUnit},
};
use avenger_chart::{
    proto::{self, widget, widget_domain},
    resolve::{Resolved, WidgetGroup, WidgetSite},
    Chart,
};
use avenger_eventstream::{
    scene::SceneGraphEvent,
    stream::{Disposition, Rebuild},
};
use avenger_format::PrecisionSharing;
use avenger_guides::GuideSide;
use avenger_layout::{Direction, Measurement, Rect};
use avenger_scales::scales::{
    domain_summary::{DomainOptions, DomainSummary},
    linear::LinearScale,
    ordinal::OrdinalScale,
    time::TimeScale,
    ScaleImpl,
};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_selection::{Clause, Condition, SelectionState};
use avenger_style::{ComputedStyle, ComputedStyles, NodeId, Property};
use avenger_typst_label::{LabelEngine, LabelError, LabelValue};
use avenger_widgets::{
    Checkbox, CheckboxList, CheckboxListState, CheckboxListView, CheckboxState, CheckboxView, Look,
    Paint, Palette, Placed, RadioDirection, RadioGroup, RadioGroupState, RadioGroupView,
    RangeSlider, RangeSliderState, RangeSliderView, Slider, SliderState, SliderView, Text,
    TextInput, TextInputState, TextInputView, TextStyle, Widget, WidgetContext, WidgetError,
    WidgetEvent, WidgetStyle,
};

use crate::{
    convert::{
        domain::{FitDefaults, FitFields},
        scale::unfitted_of,
    },
    fit::{fitted_domain, summarize, MemberValues},
    guides::{paint_color, text_color},
    marks::{font_family, font_style, font_weight},
    style::{inline::WidgetNodes, number as style_number},
    EvalError, EvalWarning,
};

/// How a slider compares its target's column with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SliderComparison {
    /// The rows in the bin of the slider's step at its value.
    Equal,
    /// The rows at or above its value.
    AtLeast,
    /// The rows at or below its value.
    AtMost,
}

/// What a widget is, with its domain fitted.
///
/// A slider and a range slider run over numbers. Over a `data_type` of dates or of timestamps,
/// the numbers of `domain`, of `step`, and of the widget's values are the whole numbers that hold
/// the dates or the timestamps: the days of a `Date32`, the milliseconds of a `Date64`, and the
/// units of a `Timestamp`.
#[derive(Clone, Debug, PartialEq)]
pub enum WidgetSpec {
    /// One thumb over `domain`, which writes a range by its comparison.
    Slider {
        comparison: SliderComparison,
        domain: [f64; 2],
        step: Option<f64>,
        /// The pattern of the readout. Without one, a slider over numbers shows no readout, and a
        /// slider over dates or timestamps shows them in the default format of the label engine.
        readout: String,
        /// The type of the values of the domain.
        data_type: DataType,
    },
    /// Two thumbs over `domain`, which write the range between them.
    RangeSlider {
        domain: [f64; 2],
        step: Option<f64>,
        /// The pattern of the readout, as for a slider.
        readout: String,
        /// The type of the values of the domain.
        data_type: DataType,
    },
    /// One of `items`, with a label for each, and the label of the item that clears the widget.
    Radio {
        items: ArrayRef,
        labels: Vec<String>,
        clear: Option<String>,
    },
    /// Any of `items`, with a label for each.
    Checkboxes {
        items: ArrayRef,
        labels: Vec<String>,
    },
    /// One check box, which writes `value` while it is checked.
    Checkbox { value: ArrayRef },
    TextInput {
        placeholder: String,
        initial_text: Option<String>,
        autofocus: bool,
        submit: bool,
        clear: bool,
        submissions: Option<String>,
    },
    /// One of the `modes` of a group of the chart's modes, with a label for each, which turns on
    /// the chosen mode: the mode's label as Typst markup, or its name as plain text.
    ModeGroup {
        modes: Vec<String>,
        labels: Vec<Text>,
    },
    /// One check box, which turns the toggle `mode` on and off.
    ModeToggle { mode: String },
}

/// The value that a widget shows: what the clause of its identity holds, or its clear state.
#[derive(Clone, Debug, PartialEq)]
pub enum WidgetValue {
    /// The value of a slider.
    Number(f64),
    /// The ends of a range slider.
    Range([f64; 2]),
    /// The position of the item of a radio group, or `None` for its clearing item, or the position
    /// of the mode that is on in the group of a mode widget. A position past the items is a value
    /// of a variable that is no item, which draws no chosen item.
    Item(Option<usize>),
    /// The positions of the checked items of a check box list.
    Items(Vec<usize>),
    /// Whether a check box is checked.
    Checked(bool),
    Text(String),
    Submit(String),
}

/// What a widget writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WidgetTarget {
    /// The widget's clause of `selection`, over `column`.
    Selection { selection: String, column: String },
    /// The value of the chart's variable `variable`, a scalar of `data_type`.
    Variable {
        variable: String,
        data_type: DataType,
    },
    /// The chart's modes.
    Modes,
}

/// A widget of an evaluation: its identity, what it writes, its title, its spec, its style, and
/// the rectangle of its drawing in the scene. The declarations of a widget on several plots are
/// one widget, which draws once in the guide area of the node that holds the plots, and the
/// widget of a leaf draws in the leaf's cell.
#[derive(Clone, Debug)]
pub struct EvaluatedWidget {
    /// The id of the widget, which owns its clause.
    pub id: String,
    pub target: WidgetTarget,
    /// The title, or empty for a widget without one: a widget's `Title`, Typst markup unless its
    /// syntax is plain, a mode's label as Typst markup, or as plain text the name of a column or
    /// a mode.
    pub title: Text,
    pub spec: WidgetSpec,
    pub style: WidgetStyle,
    /// The side of the plot or the concat that the widget stands on, along which the items of a
    /// radio group or a check box list run. A leaf stands on no side.
    pub side: GuideSide,
    /// The path of the widget leaf whose cell the widget draws in, such as
    /// `root.concat.children[0].widget`, or `None` for a widget that draws in a guide area. The
    /// items of a radio group or a check box list of a leaf run in a row where the row fits the
    /// width of the cell, and in a column where it does not.
    pub leaf: Option<String>,
    /// The left, top, width, and height of its drawing.
    pub rect: [f32; 4],
    pub clip: Option<Rect>,
}

impl EvaluatedWidget {
    /// The name of the selection that the widget writes, or `None` for a widget of a variable
    /// and for a mode widget.
    pub fn selection(&self) -> Option<&str> {
        match &self.target {
            WidgetTarget::Selection { selection, .. } => Some(selection),
            WidgetTarget::Variable { .. } | WidgetTarget::Modes => None,
        }
    }

    /// The name of the variable that the widget sets, or `None` for a widget of a selection and
    /// for a mode widget.
    pub fn variable(&self) -> Option<&str> {
        match &self.target {
            WidgetTarget::Variable { variable, .. } => Some(variable),
            WidgetTarget::Selection { .. } | WidgetTarget::Modes => None,
        }
    }

    /// The clause of the widget in `state`, the state of its selection.
    pub fn clause<'a>(&self, state: Option<&'a SelectionState>) -> Option<&'a Clause> {
        let position = self.position(state?)?;
        Some(&state?.clauses[position])
    }

    /// The value that the widget shows for `state`, the state of its selection, or for
    /// `variable`, the value of its variable, with `on`, which tells whether a mode of the chart
    /// is on.
    pub(crate) fn value(
        &self,
        state: Option<&SelectionState>,
        variable: Option<&ArrayRef>,
        on: impl Fn(&str) -> bool,
    ) -> WidgetValue {
        match (&self.target, &self.spec) {
            (WidgetTarget::Modes, WidgetSpec::ModeGroup { modes, .. }) => {
                WidgetValue::Item(modes.iter().position(|name| on(name)))
            }
            (WidgetTarget::Modes, WidgetSpec::ModeToggle { mode }) => {
                WidgetValue::Checked(on(mode))
            }
            (WidgetTarget::Selection { column, .. }, spec) => {
                spec.value(column, self.clause(state))
            }
            (WidgetTarget::Variable { data_type, .. }, spec) => {
                let null = new_null_array(data_type, 1);
                spec.variable_value(variable.unwrap_or(&null))
            }
            (WidgetTarget::Modes, _) => WidgetValue::Item(None),
        }
    }

    /// The scalar that the widget sets its variable to for `value`, or `None` for a widget that
    /// sets no variable and for a value that is not of the widget's kind.
    pub fn scalar_for(&self, value: &WidgetValue) -> Option<ArrayRef> {
        let WidgetTarget::Variable { data_type, .. } = &self.target else {
            return None;
        };
        self.spec.scalar(value, data_type)
    }

    /// The clause that the widget writes for `value`, or `None` in its clear state, for a widget
    /// of a variable, and for a mode widget.
    pub fn clause_for(&self, value: &WidgetValue) -> Option<Clause> {
        let WidgetTarget::Selection { column, .. } = &self.target else {
            return None;
        };
        let mut clause = Clause::new(self.id.as_str());
        clause.conditions = self.spec.conditions(column, value)?;
        Some(clause)
    }

    /// Writes the widget's clause for `value` to `state`, the state of its selection, in place of
    /// its clause, or removes its clause in its clear state.
    pub(crate) fn write(&self, state: &mut SelectionState, value: &WidgetValue) {
        let position = self.position(state);
        match (position, self.clause_for(value)) {
            (Some(position), Some(clause)) => state.clauses[position] = clause,
            (None, Some(clause)) => state.clauses.push(clause),
            (Some(_), None) => {
                let owner = self.id.as_str();
                state.clauses.retain(|clause| clause.owner != owner);
            }
            (None, None) => {}
        }
    }

    /// The position of the widget's clause among the clauses of `state`.
    fn position(&self, state: &SelectionState) -> Option<usize> {
        let owner = self.id.as_str();
        (state.clauses.iter()).position(|clause| clause.owner == owner)
    }
}

/// The numbers of `values`, without nulls.
fn numbers(values: &ArrayRef) -> Vec<f64> {
    match cast(values, &DataType::Float64) {
        Ok(values) => values
            .as_primitive::<Float64Type>()
            .iter()
            .flatten()
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Whether `data_type` is a type of dates or of timestamps, which a time scale fits.
fn is_temporal(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Date32 | DataType::Date64 | DataType::Timestamp(..)
    )
}

/// Each value of `values` as a number of a slider over `data_type`, or `None` for a null and for
/// a value that is no number. Dates and timestamps are the whole numbers that hold them in
/// `data_type`, such as the days of a `Date32`, which [`typed_numbers`] sets back.
fn slider_numbers(values: &ArrayRef, data_type: &DataType) -> Vec<Option<f64>> {
    let numbers = match is_temporal(data_type) && !values.data_type().is_numeric() {
        true => cast(values, data_type)
            .and_then(|typed| cast(&typed, &DataType::Int64))
            .and_then(|whole| cast(&whole, &DataType::Float64)),
        false => cast(values, &DataType::Float64),
    };
    match numbers {
        Ok(numbers) => numbers.as_primitive::<Float64Type>().iter().collect(),
        Err(_) => vec![None; values.len()],
    }
}

/// The text of each value of `values`, empty for a null.
fn texts(values: &ArrayRef) -> Vec<String> {
    match cast(values, &DataType::Utf8) {
        Ok(text) => (text.as_string::<i32>().iter())
            .map(|value| value.unwrap_or_default().to_string())
            .collect(),
        Err(_) => vec![String::new(); values.len()],
    }
}

impl WidgetSpec {
    /// The value that the widget shows for `clause`, its clause over `column`: the clause's range
    /// or set, or the clear state without a clause. A mode widget, whose value is whether the
    /// chart's modes are on and not a clause, shows no mode on.
    pub fn value(&self, column: &str, clause: Option<&Clause>) -> WidgetValue {
        let condition = clause.and_then(|clause| {
            (clause.conditions.iter()).find(|condition| condition.columns() == [column])
        });
        // The ends of the clause's range as the numbers of a slider over `data_type`.
        let ends = |data_type: &DataType| match condition {
            Some(Condition::Range { ends, .. }) => {
                let numbers = slider_numbers(ends, data_type);
                [0, 1].map(|end| numbers.get(end).copied().flatten())
            }
            _ => [None, None],
        };
        let set = match condition {
            Some(Condition::Set {
                values,
                complement: false,
                ..
            }) => Some(texts(&values[0])),
            _ => None,
        };
        match self {
            Self::Slider {
                comparison,
                domain,
                data_type,
                ..
            } => {
                let [low, high] = ends(data_type);
                WidgetValue::Number(match comparison {
                    SliderComparison::Equal | SliderComparison::AtLeast => low.unwrap_or(domain[0]),
                    SliderComparison::AtMost => high.unwrap_or(domain[1]),
                })
            }
            Self::RangeSlider {
                domain, data_type, ..
            } => {
                let [low, high] = ends(data_type);
                WidgetValue::Range([low.unwrap_or(domain[0]), high.unwrap_or(domain[1])])
            }
            Self::Radio { items, .. } => WidgetValue::Item(set.and_then(|set| {
                let first = set.first()?;
                texts(items).iter().position(|item| item == first)
            })),
            Self::Checkboxes { items, .. } => WidgetValue::Items(match set {
                Some(set) => (texts(items).iter().enumerate())
                    .filter(|(_, item)| set.contains(item))
                    .map(|(index, _)| index)
                    .collect(),
                // Every box is checked in the clear state, which keeps every row.
                None => (0..items.len()).collect(),
            }),
            Self::TextInput { .. } => WidgetValue::Text(String::new()),
            Self::Checkbox { .. } => WidgetValue::Checked(set.is_some()),
            Self::ModeGroup { .. } => WidgetValue::Item(None),
            Self::ModeToggle { .. } => WidgetValue::Checked(false),
        }
    }

    /// The conditions that the widget writes over `column` for `value`, or `None` in its clear
    /// state and for a mode widget. A slider writes a range whose end at the end of its domain is
    /// open, so the range keeps the rows past the domain, and the other widgets write a set. The
    /// ends of the range of a slider over dates or timestamps are in the type of its domain, and
    /// the ends of a slider over numbers are numbers of 64 bits. A thumb over dates or timestamps
    /// stands at the nearest whole number, which is the date or the timestamp that it writes, so a
    /// thumb less than half a unit from an end of the domain stands at the end.
    pub fn conditions(&self, column: &str, value: &WidgetValue) -> Option<Vec<Condition>> {
        let whole = |value: f64, data_type: &DataType| match is_temporal(data_type) {
            true => value.round(),
            false => value,
        };
        let range = |ends: [Option<f64>; 2], exclude_end: bool, data_type: &DataType| {
            if ends == [None, None] {
                return None;
            }
            let ends = match is_temporal(data_type) {
                true => typed_numbers(&ends, data_type)?,
                false => Arc::new(Float64Array::from(ends.to_vec())) as ArrayRef,
            };
            Some(Condition::Range {
                column: column.to_string(),
                channel: None,
                ends,
                exclude_start: false,
                exclude_end,
                cells: None,
            })
        };
        let set = |values: ArrayRef| Condition::values(column.to_string(), None, values);
        let condition = match (self, value) {
            (
                Self::Slider {
                    comparison,
                    domain,
                    step,
                    data_type,
                    ..
                },
                WidgetValue::Number(value),
            ) => {
                let value = whole(*value, data_type);
                match comparison {
                    // Without a step, the bin is the value alone.
                    SliderComparison::Equal => match step.filter(|step| *step > 0.0) {
                        Some(step) => range([Some(value), Some(value + step)], true, data_type),
                        None => range([Some(value), Some(value)], false, data_type),
                    },
                    SliderComparison::AtLeast => range(
                        [(value > domain[0]).then_some(value), None],
                        false,
                        data_type,
                    ),
                    SliderComparison::AtMost => range(
                        [None, (value < domain[1]).then_some(value)],
                        false,
                        data_type,
                    ),
                }
            }
            (
                Self::RangeSlider {
                    domain, data_type, ..
                },
                WidgetValue::Range([low, high]),
            ) => {
                let [low, high] = [*low, *high].map(|end| whole(end, data_type));
                range(
                    [
                        (low > domain[0]).then_some(low),
                        (high < domain[1]).then_some(high),
                    ],
                    false,
                    data_type,
                )
            }
            (Self::Radio { items, .. }, WidgetValue::Item(Some(item))) if *item < items.len() => {
                Some(set(items.slice(*item, 1)))
            }
            (Self::Checkboxes { items, .. }, WidgetValue::Items(checked))
                if checked.len() < items.len() =>
            {
                let indices: UInt32Array = checked.iter().map(|item| *item as u32).collect();
                take(items.as_ref(), &indices, None).ok().map(set)
            }
            (Self::Checkbox { value }, WidgetValue::Checked(true)) => Some(set(value.clone())),
            _ => None,
        };
        condition.map(|condition| vec![condition])
    }

    /// The value that the widget shows for `scalar`, the value of its variable: the number of a
    /// slider, the `low` and the `high` of the struct of a range slider, the position of the item
    /// of a radio group, the positions of the items that the list of a check box list holds, and
    /// the Boolean of a check box. A variable has no clear state, so a null draws no value: a
    /// slider at the start of its domain, a range slider at its ends, a radio group at its
    /// clearing item, a check box list without a checked item, and a check box unchecked. A value
    /// of a radio group that is no item is a position past the items.
    pub fn variable_value(&self, scalar: &ArrayRef) -> WidgetValue {
        let null = scalar.is_empty() || scalar.is_null(0);
        match self {
            Self::Slider {
                domain, data_type, ..
            } => {
                let value = slider_numbers(scalar, data_type).first().copied().flatten();
                WidgetValue::Number(value.unwrap_or(domain[0]))
            }
            Self::RangeSlider {
                domain, data_type, ..
            } => {
                let end = |name: &str, end: f64| {
                    (scalar.as_struct_opt().filter(|_| !null))
                        .and_then(|ends| {
                            let numbers = slider_numbers(ends.column_by_name(name)?, data_type);
                            numbers.first().copied().flatten()
                        })
                        .unwrap_or(end)
                };
                WidgetValue::Range([end("low", domain[0]), end("high", domain[1])])
            }
            Self::Radio { items, .. } => WidgetValue::Item(match null {
                true => None,
                false => {
                    let value = &texts(scalar)[0];
                    let item = texts(items).iter().position(|item| item == value);
                    Some(item.unwrap_or(items.len()))
                }
            }),
            Self::Checkboxes { items, .. } => {
                let held = match (scalar.as_list_opt::<i32>(), null) {
                    (Some(list), false) => texts(&list.value(0)),
                    _ => Vec::new(),
                };
                let checked = (texts(items).iter().enumerate())
                    .filter(|(_, item)| held.contains(item))
                    .map(|(index, _)| index)
                    .collect();
                WidgetValue::Items(checked)
            }
            Self::TextInput { .. } => WidgetValue::Text(
                arrow::util::display::array_value_to_string(scalar, 0).unwrap_or_default(),
            ),
            Self::Checkbox { .. } => WidgetValue::Checked(
                !null && (scalar.as_boolean_opt()).is_some_and(|checked| checked.value(0)),
            ),
            Self::ModeGroup { .. } => WidgetValue::Item(None),
            Self::ModeToggle { .. } => WidgetValue::Checked(false),
        }
    }

    /// The scalar of `data_type`, the type of the widget's variable, that the widget sets for
    /// `value`: the value at the thumb of a slider, a struct of the `low` and the `high` of a range
    /// slider, the chosen item of a radio group or a null for its clearing item, a list of the
    /// checked items of a check box list in the order of its items, and whether a check box is
    /// checked. A thumb at an end of the domain sets the value of that end. `None` for a mode
    /// widget, and for a value that is not of the widget's kind or that `data_type` cannot hold.
    pub fn scalar(&self, value: &WidgetValue, data_type: &DataType) -> Option<ArrayRef> {
        match (self, value) {
            (Self::Slider { .. }, WidgetValue::Number(value)) => number(*value, data_type),
            (Self::RangeSlider { .. }, WidgetValue::Range(ends)) => {
                let DataType::Struct(fields) = data_type else {
                    return None;
                };
                let columns = (fields.iter())
                    .map(|field| match field.name().as_str() {
                        "low" => number(ends[0], field.data_type()),
                        "high" => number(ends[1], field.data_type()),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()?;
                let ends = StructArray::try_new(fields.clone(), columns, None).ok()?;
                Some(Arc::new(ends))
            }
            (Self::Radio { .. }, WidgetValue::Item(None)) => Some(new_null_array(data_type, 1)),
            (Self::Radio { items, .. }, WidgetValue::Item(Some(item))) if *item < items.len() => {
                cast(&items.slice(*item, 1), data_type).ok()
            }
            (Self::Checkboxes { items, .. }, WidgetValue::Items(checked)) => {
                let DataType::List(field) = data_type else {
                    return None;
                };
                let mut checked: Vec<u32> = (checked.iter().map(|item| *item as u32))
                    .filter(|item| (*item as usize) < items.len())
                    .collect();
                checked.sort_unstable();
                checked.dedup();
                let held = take(items.as_ref(), &UInt32Array::from(checked), None).ok()?;
                let held = cast(&held, field.data_type()).ok()?;
                let offsets = OffsetBuffer::from_lengths([held.len()]);
                let list = ListArray::try_new(field.clone(), offsets, held, None).ok()?;
                Some(Arc::new(list))
            }
            (Self::TextInput { .. }, WidgetValue::Text(text) | WidgetValue::Submit(text)) => cast(
                &arrow::array::StringArray::from(vec![text.as_str()]),
                data_type,
            )
            .ok(),
            (Self::Checkbox { .. }, WidgetValue::Checked(checked)) => {
                let checked: ArrayRef = Arc::new(BooleanArray::from(vec![*checked]));
                cast(&checked, data_type).ok()
            }
            _ => None,
        }
    }
}

/// The scalar of `data_type` of the number `value` of a slider, as [`typed_numbers`] gives it.
fn number(value: f64, data_type: &DataType) -> Option<ArrayRef> {
    typed_numbers(&[Some(value)], data_type)
}

/// The values of `data_type` of `numbers`, the numbers of a slider, with a null for each `None`:
/// the numbers themselves in a type of fractions, and the nearest whole numbers in a type of whole
/// numbers, of dates, or of times.
fn typed_numbers(numbers: &[Option<f64>], data_type: &DataType) -> Option<ArrayRef> {
    if data_type.is_floating() || matches!(data_type, DataType::Decimal128(..)) {
        let numbers: ArrayRef = Arc::new(Float64Array::from(numbers.to_vec()));
        return cast(&numbers, data_type).ok();
    }
    let whole = numbers
        .iter()
        .map(|number| number.map(|number| number.round() as i64));
    let whole: ArrayRef = Arc::new(whole.collect::<Int64Array>());
    // A date of days and a time of 32 bits cast from a whole number of 32 bits alone.
    (cast(&whole, data_type).ok())
        .or_else(|| cast(&cast(&whole, &DataType::Int32).ok()?, data_type).ok())
}

/// Labels the numbers of a slider over `data_type`, a type of dates or of timestamps, as the label
/// engine formats the dates or the timestamps that they hold through the readout's pattern, or
/// without one in its default format, as it formats the ticks of an axis of a time scale.
fn temporal_labels(
    data_type: DataType,
) -> impl Fn(&LabelEngine, &[f64], &str) -> Result<Vec<LabelValue>, LabelError> + Send + Sync + 'static
{
    move |engine, numbers, pattern| {
        let numbers: Vec<Option<f64>> = numbers.iter().copied().map(Some).collect();
        let values = typed_numbers(&numbers, &data_type).ok_or_else(|| {
            LabelError::ArrowText(format!("the numbers of a slider are no {data_type}"))
        })?;
        engine.format_array(&values, pattern, PrecisionSharing::PerValue)
    }
}

/// The name of a widget's kind, the `type` of its `widget` style node.
pub(crate) fn kind_name(kind: &widget::Kind) -> &'static str {
    match kind {
        widget::Kind::Slider(_) => "slider",
        widget::Kind::RangeSlider(_) => "range_slider",
        widget::Kind::Radio(_) => "radio",
        widget::Kind::Checkboxes(_) => "checkboxes",
        widget::Kind::TextInput(_) => "text_input",
        widget::Kind::Checkbox(_) => "checkbox",
        widget::Kind::Mode(_) => "mode",
    }
}

// ---------------------------------------------------------------------------------------------
// Controls

type Read<State> = Arc<dyn Fn(&State) -> WidgetValue + Send + Sync>;
type Write<State> = Arc<dyn Fn(&mut State, WidgetValue) -> Rebuild + Send + Sync>;

/// The avenger-widgets control of a widget's spec, over a value that `State` holds: the
/// evaluator draws one over the value alone, and an app one over its own state.
pub enum Control<State> {
    Slider(Slider<State>),
    Range(RangeSlider<State>),
    Radio(RadioGroup<State, Option<usize>>),
    Checkboxes(CheckboxList<State, usize>),
    Checkbox(Checkbox<State>),
    TextInput(TextInput<State>),
}

/// The interaction state of a [`Control`].
#[derive(Debug, Default)]
pub enum ControlState {
    #[default]
    None,
    Slider(SliderState),
    Range(RangeSliderState),
    Radio(RadioGroupState),
    Checkboxes(CheckboxListState),
    Checkbox(CheckboxState),
    TextInput(TextInputState),
}

/// What a [`Control`] shows.
#[derive(Debug, PartialEq)]
pub enum ControlView {
    Slider(SliderView),
    Range(RangeSliderView),
    Radio(RadioGroupView),
    Checkboxes(CheckboxListView),
    Checkbox(CheckboxView),
    TextInput(TextInputView),
}

impl<State: Send + Sync + 'static> Control<State> {
    /// The control of `widget`, named by its owner and titled by its title, without a title when
    /// its title is empty, whose items, for a radio group or a check box list, run along its side,
    /// or for a leaf, in a row where the row fits its width.
    /// It reads its value from the state with `read` and writes each new value with `write`. A slider's gesture, which writes many
    /// values, ends with `settle` and its last value, and each change of the other kinds is a
    /// gesture of its own. A text field calls `settle` on Enter. Returning `None`
    /// rejects the submission without clearing its draft.
    pub fn new<R: Into<Option<Rebuild>>>(
        widget: &EvaluatedWidget,
        read: impl Fn(&State) -> WidgetValue + Send + Sync + 'static,
        write: impl Fn(&mut State, WidgetValue) -> Rebuild + Send + Sync + 'static,
        settle: impl Fn(&mut State, WidgetValue) -> R + Send + Sync + 'static,
    ) -> Self {
        let (id, title, spec) = (widget.id.as_str(), &widget.title, &widget.spec);
        let direction = match (&widget.leaf, widget.side.is_vertical()) {
            (Some(_), _) => RadioDirection::Auto,
            (None, true) => RadioDirection::Column,
            (None, false) => RadioDirection::Row,
        };
        let read: Read<State> = Arc::new(read);
        let write: Write<State> = Arc::new(write);

        match spec {
            WidgetSpec::Slider {
                domain,
                step,
                readout,
                data_type,
                ..
            } => {
                let mut slider = Slider::new(id, domain[0]..=domain[1]);
                if !title.source().is_empty() {
                    slider = slider.label(title.clone());
                }
                if !readout.is_empty() {
                    slider = slider.readout(readout);
                }
                if is_temporal(data_type) {
                    slider = slider.readout_values(temporal_labels(data_type.clone()));
                }
                if let Some(step) = step {
                    slider = slider.step(*step);
                }
                let start = domain[0];
                Self::Slider(
                    slider
                        .value(move |state| match read(state) {
                            WidgetValue::Number(value) => value,
                            _ => start,
                        })
                        .on_change(move |state, value| write(state, WidgetValue::Number(value)))
                        .on_settle(move |state, value| {
                            settle(state, WidgetValue::Number(value))
                                .into()
                                .unwrap_or_else(Rebuild::none)
                        }),
                )
            }
            WidgetSpec::RangeSlider {
                domain,
                step,
                readout,
                data_type,
            } => {
                let mut slider = RangeSlider::new(id, domain[0]..=domain[1]);
                if !title.source().is_empty() {
                    slider = slider.label(title.clone());
                }
                if !readout.is_empty() {
                    slider = slider.readout(readout);
                }
                if is_temporal(data_type) {
                    slider = slider.readout_values(temporal_labels(data_type.clone()));
                }
                if let Some(step) = step {
                    slider = slider.step(*step);
                }
                let whole = *domain;
                Self::Range(
                    slider
                        .value(move |state| match read(state) {
                            WidgetValue::Range(range) => range,
                            _ => whole,
                        })
                        .on_change(move |state, range| write(state, WidgetValue::Range(range)))
                        .on_settle(move |state, range| {
                            settle(state, WidgetValue::Range(range))
                                .into()
                                .unwrap_or_else(Rebuild::none)
                        }),
                )
            }
            WidgetSpec::Radio { labels, clear, .. } => {
                let clear = clear.as_deref();
                let labels: Vec<Text> = labels.iter().map(Text::from).collect();
                Self::Radio(radio(id, title, &labels, clear, direction, read, write))
            }
            WidgetSpec::ModeGroup { labels, .. } => {
                Self::Radio(radio(id, title, labels, None, direction, read, write))
            }
            WidgetSpec::Checkboxes { labels, .. } => {
                let mut list = CheckboxList::new(id, labels.iter().cloned().enumerate());
                if !title.source().is_empty() {
                    list = list.label(title.clone());
                }
                Self::Checkboxes(
                    list.direction(direction)
                        .value(move |state| match read(state) {
                            WidgetValue::Items(items) => items,
                            _ => Vec::new(),
                        })
                        .on_change(move |state, items| write(state, WidgetValue::Items(items))),
                )
            }
            WidgetSpec::TextInput {
                placeholder,
                initial_text,
                autofocus: _,
                submit,
                clear,
                submissions,
            } => {
                let mut input = TextInput::new(id)
                    .placeholder(placeholder)
                    .value(move |state| match read(state) {
                        WidgetValue::Text(value) => value,
                        _ => String::new(),
                    });
                if !title.source().is_empty() {
                    input = input.label(title.clone());
                }
                if *submit {
                    input = input.defer_edits(*clear);
                    if let Some(seed) = initial_text {
                        input = input.initial_text(seed);
                    }
                } else {
                    input =
                        input.on_change(move |state, text| write(state, WidgetValue::Text(text)));
                }
                if *submit || submissions.is_some() {
                    input = input
                        .on_submit(move |state, text| settle(state, WidgetValue::Submit(text)));
                }
                Self::TextInput(input)
            }
            WidgetSpec::Checkbox { .. } | WidgetSpec::ModeToggle { .. } => {
                let mut checkbox = Checkbox::new(id);
                if !title.source().is_empty() {
                    checkbox = checkbox.label(title.clone());
                }
                Self::Checkbox(
                    checkbox
                        .value(move |state| matches!(read(state), WidgetValue::Checked(true)))
                        .on_change(move |state, checked| {
                            write(state, WidgetValue::Checked(checked))
                        }),
                )
            }
        }
    }
}

/// A radio group named `id` and titled `title`, without a title when `title` is empty, of an item
/// for each of `labels`, after an item labeled `clear` that clears it, in `direction`, which reads
/// its value with `read` and writes it with `write`.
fn radio<State: Send + Sync + 'static>(
    id: &str,
    title: &Text,
    labels: &[Text],
    clear: Option<&str>,
    direction: RadioDirection,
    read: Read<State>,
    write: Write<State>,
) -> RadioGroup<State, Option<usize>> {
    let clearing = clear.map(|label| (None, Text::plain(label)));
    let items = (labels.iter().enumerate()).map(|(index, label)| (Some(index), label.clone()));
    let mut radio = RadioGroup::new(id, clearing.into_iter().chain(items));
    if !title.source().is_empty() {
        radio = radio.label(title.clone());
    }
    radio
        .direction(direction)
        .value(move |state| match read(state) {
            WidgetValue::Item(item) => item,
            _ => None,
        })
        .on_change(move |state, item| write(state, WidgetValue::Item(item)))
}

/// Evaluates `$body` with the control of `$control` bound to `$inner`.
macro_rules! each {
    ($control:expr, $inner:ident => $body:expr) => {
        match $control {
            Control::Slider($inner) => $body,
            Control::Range($inner) => $body,
            Control::Radio($inner) => $body,
            Control::Checkboxes($inner) => $body,
            Control::Checkbox($inner) => $body,
            Control::TextInput($inner) => $body,
        }
    };
}

/// Evaluates `$body` with the control of `$control` bound to `$inner` and its interaction state,
/// from `$own`, bound to `$state`, or with a fresh state when `$own` holds another kind's, as after
/// the spec of an app's widget changes.
macro_rules! with_state {
    ($control:expr, $own:expr, $inner:ident, $state:ident => $body:expr) => {
        match ($control, $own) {
            (Control::Slider($inner), ControlState::Slider($state)) => $body,
            (Control::Range($inner), ControlState::Range($state)) => $body,
            (Control::Radio($inner), ControlState::Radio($state)) => $body,
            (Control::Checkboxes($inner), ControlState::Checkboxes($state)) => $body,
            (Control::Checkbox($inner), ControlState::Checkbox($state)) => $body,
            (Control::TextInput($inner), ControlState::TextInput($state)) => $body,
            (control, _) => each!(control, $inner => {
                let $state = &mut Default::default();
                $body
            }),
        }
    };
}

impl<State: Send + Sync + 'static> Control<State> {
    /// `own` as the interaction state of the control's kind, fresh when it holds another kind's.
    fn fit_state(&self, own: &mut ControlState) {
        let fits = matches!(
            (self, &*own),
            (Control::Slider(_), ControlState::Slider(_))
                | (Control::Range(_), ControlState::Range(_))
                | (Control::Radio(_), ControlState::Radio(_))
                | (Control::Checkboxes(_), ControlState::Checkboxes(_))
                | (Control::Checkbox(_), ControlState::Checkbox(_))
                | (Control::TextInput(_), ControlState::TextInput(_))
        );
        if !fits {
            *own = match self {
                Control::Slider(_) => ControlState::Slider(Default::default()),
                Control::Range(_) => ControlState::Range(Default::default()),
                Control::Radio(_) => ControlState::Radio(Default::default()),
                Control::Checkboxes(_) => ControlState::Checkboxes(Default::default()),
                Control::Checkbox(_) => ControlState::Checkbox(Default::default()),
                Control::TextInput(_) => ControlState::TextInput(Default::default()),
            };
        }
    }
}

impl<State: Send + Sync + 'static> Widget<State> for Control<State> {
    type State = ControlState;
    type View = ControlView;

    fn id(&self) -> &str {
        each!(self, inner => Widget::<State>::id(inner))
    }

    fn max_content(&self, direction: Direction, cx: &WidgetContext<'_>) -> f32 {
        each!(self, inner => inner.max_content(direction, cx))
    }

    fn height(&self, width: f32, cx: &WidgetContext<'_>) -> Measurement {
        each!(self, inner => inner.height(width, cx))
    }

    fn width(&self, height: f32, cx: &WidgetContext<'_>) -> Measurement {
        each!(self, inner => inner.width(height, cx))
    }

    fn sync(&self, app: &State, own: &mut ControlState) {
        self.fit_state(own);
        with_state!(self, own, inner, state => inner.sync(app, state))
    }

    fn sync_focus(&self, own: &mut ControlState, focused: bool) -> bool {
        with_state!(self, own, inner, state => inner.sync_focus(state, focused))
    }

    fn view(&self, app: &State, own: &ControlState) -> ControlView {
        match (self, own) {
            (Control::Slider(inner), ControlState::Slider(own)) => {
                ControlView::Slider(inner.view(app, own))
            }
            (Control::Range(inner), ControlState::Range(own)) => {
                ControlView::Range(inner.view(app, own))
            }
            (Control::Radio(inner), ControlState::Radio(own)) => {
                ControlView::Radio(inner.view(app, own))
            }
            (Control::Checkboxes(inner), ControlState::Checkboxes(own)) => {
                ControlView::Checkboxes(inner.view(app, own))
            }
            (Control::Checkbox(inner), ControlState::Checkbox(own)) => {
                ControlView::Checkbox(inner.view(app, own))
            }
            (Control::TextInput(inner), ControlState::TextInput(own)) => {
                ControlView::TextInput(inner.view(app, own))
            }
            (Control::Slider(inner), _) => {
                ControlView::Slider(inner.view(app, &Default::default()))
            }
            (Control::Range(inner), _) => ControlView::Range(inner.view(app, &Default::default())),
            (Control::Radio(inner), _) => ControlView::Radio(inner.view(app, &Default::default())),
            (Control::Checkboxes(inner), _) => {
                ControlView::Checkboxes(inner.view(app, &Default::default()))
            }
            (Control::Checkbox(inner), _) => {
                ControlView::Checkbox(inner.view(app, &Default::default()))
            }
            (Control::TextInput(inner), _) => {
                ControlView::TextInput(inner.view(app, &Default::default()))
            }
        }
    }

    fn draw(
        &self,
        view: &ControlView,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Result<Vec<SceneMark>, WidgetError> {
        match (self, view) {
            (Control::Slider(inner), ControlView::Slider(view)) => inner.draw(view, placed, cx),
            (Control::Range(inner), ControlView::Range(view)) => inner.draw(view, placed, cx),
            (Control::Radio(inner), ControlView::Radio(view)) => inner.draw(view, placed, cx),
            (Control::Checkboxes(inner), ControlView::Checkboxes(view)) => {
                inner.draw(view, placed, cx)
            }
            (Control::Checkbox(inner), ControlView::Checkbox(view)) => inner.draw(view, placed, cx),
            (Control::TextInput(inner), ControlView::TextInput(view)) => {
                inner.draw(view, placed, cx)
            }
            // A view of another kind draws nothing until the control's next view.
            _ => Ok(Vec::new()),
        }
    }

    fn disposition(
        &self,
        event: &SceneGraphEvent,
        placed: &Placed,
        app: &State,
        own: &ControlState,
    ) -> Disposition {
        match (self, own) {
            (Control::Slider(inner), ControlState::Slider(own)) => {
                inner.disposition(event, placed, app, own)
            }
            (Control::Range(inner), ControlState::Range(own)) => {
                inner.disposition(event, placed, app, own)
            }
            (Control::Radio(inner), ControlState::Radio(own)) => {
                inner.disposition(event, placed, app, own)
            }
            (Control::Checkboxes(inner), ControlState::Checkboxes(own)) => {
                inner.disposition(event, placed, app, own)
            }
            (Control::Checkbox(inner), ControlState::Checkbox(own)) => {
                inner.disposition(event, placed, app, own)
            }
            (Control::TextInput(inner), ControlState::TextInput(own)) => {
                inner.disposition(event, placed, app, own)
            }
            _ => each!(self, inner => inner.disposition(event, placed, app, &Default::default())),
        }
    }

    fn cursor(&self, look: Look, own: &ControlState) -> Option<avenger_common::cursor::CursorIcon> {
        match (self, own) {
            (Control::TextInput(input), ControlState::TextInput(state)) => {
                input.cursor(look, state)
            }
            (Control::TextInput(input), _) => input.cursor(look, &Default::default()),
            _ => None,
        }
    }

    fn copy_text<'a>(&self, view: &'a ControlView) -> Option<&'a str> {
        if let (Control::TextInput(inner), ControlView::TextInput(view)) = (self, view) {
            inner.copy_text(view)
        } else {
            None
        }
    }

    fn text_entry(
        &self,
        view: &ControlView,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Option<[f32; 4]> {
        if let (Control::TextInput(inner), ControlView::TextInput(view)) = (self, view) {
            inner.text_entry(view, placed, cx)
        } else {
            None
        }
    }

    fn event(
        &self,
        event: WidgetEvent<'_>,
        placed: &Placed,
        cx: &WidgetContext<'_>,
        app: &mut State,
        own: &mut ControlState,
    ) -> Rebuild {
        self.fit_state(own);
        with_state!(self, own, inner, state => inner.event(event, placed, cx, app, state))
    }
}

// ---------------------------------------------------------------------------------------------
// Preparing and drawing

/// The style of a widget from the computed styles of its nodes: the font and the color of its
/// title, the labels of its items, and its readout, from their nodes, or from the `widget` for a
/// part that its kind does not draw; its rail and its thumbs from theirs; with an
/// `accent-color` other than `auto` on the `widget`, the color of its checked and filled parts;
/// and from the outline of the `widget`, the focus ring that it draws while it has keyboard focus.
/// The rest starts from the light or the dark widget style, by the reader's color scheme.
pub(crate) fn widget_style(styles: &ComputedStyles, nodes: &WidgetNodes) -> WidgetStyle {
    let own = own_widget_style(styles);
    let text = |node: Option<NodeId>| {
        let style = &styles[node.unwrap_or(nodes.widget)];
        TextStyle {
            font_family: font_family(style),
            font_size: style.font_size(),
            font_weight: font_weight(style),
            font_style: font_style(style),
            color: text_color(style),
        }
    };
    let part = |node: Option<NodeId>, own: &Palette, background| match node {
        Some(node) => part_palette(own, &styles[node], background),
        None => own.clone(),
    };
    let mut widget = WidgetStyle {
        title: text(Some(nodes.title)),
        label: text(nodes.label),
        readout: text(nodes.readout),
        rail: part(nodes.rail, &own.rail, own.background),
        thumb: part(nodes.thumb, &own.thumb, own.background),
        ..own
    };
    if let Some(accent) = styles[nodes.widget].color(Property::AccentColor) {
        widget.accent = Palette::shaded(
            Paint {
                fill: accent,
                border: accent,
                foreground: widget.accent.normal.foreground,
            },
            shade(accent, 0.85),
            shade(accent, 0.72),
            widget.background,
        );
    }
    let ring = focus_ring(&styles[nodes.widget], &widget);
    widget.focus_width = ring.width;
    widget.focus_offset = ring.offset;
    widget.focus_color = ring.color;
    widget
}

/// A focus ring: its width, its offset outside what it surrounds, and its color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusRing {
    pub width: f32,
    pub offset: f32,
    pub color: [f32; 4],
}

/// The focus ring of the outline of `style`, from the ring of `own`, a widget style: `auto`
/// keeps its style and its color, and `outline-style: none` gives a ring of no width.
pub(crate) fn focus_ring(style: &ComputedStyle, own: &WidgetStyle) -> FocusRing {
    FocusRing {
        width: match style.keyword(Property::OutlineStyle) {
            Some("none") => 0.0,
            _ => (style.number(Property::OutlineWidth)).unwrap_or(own.focus_width),
        },
        offset: (style.number(Property::OutlineOffset)).unwrap_or(own.focus_offset),
        color: style
            .color(Property::OutlineColor)
            .unwrap_or(own.focus_color),
    }
}

/// The widget style of the reader's color scheme, whose focus ring the ring of a focusable
/// instance of a component takes.
pub(crate) fn own_widget_style(styles: &ComputedStyles) -> WidgetStyle {
    match styles.preferences().color_scheme {
        avenger_style::ColorScheme::Light => WidgetStyle::default(),
        avenger_style::ColorScheme::Dark => WidgetStyle::dark(),
    }
}

/// `color` darkened by `amount`, as the hovered and the pressed paints of a widget's part shade its
/// fill.
fn shade([r, g, b, a]: [f32; 4], amount: f32) -> [f32; 4] {
    [r * amount, g * amount, b * amount, a]
}

/// The paint `color` of `property` that a part's computed style declares, or `None` for `auto`,
/// which keeps the widget's own paint.
fn declared_paint(style: &ComputedStyle, property: Property) -> Option<[f32; 4]> {
    match style.keyword(property) {
        Some("auto") => None,
        _ => Some(paint_color(style, property)),
    }
}

/// The palette of a rail or a thumb from its computed `fill` and `stroke`, where `auto` keeps the
/// paint of `own`: a fill shades the hovered and the pressed paints, as `accent-color` does, and a
/// stroke borders every state. The disabled paint blends the normal paint toward `background`.
fn part_palette(own: &Palette, style: &ComputedStyle, background: [f32; 4]) -> Palette {
    let fill = declared_paint(style, Property::Fill);
    // A rail takes no `stroke`, so its stroke is `auto`.
    let stroke = declared_paint(style, Property::Stroke);
    if fill.is_none() && stroke.is_none() {
        return own.clone();
    }
    let normal = Paint {
        fill: fill.unwrap_or(own.normal.fill),
        border: stroke.unwrap_or(own.normal.border),
        ..own.normal
    };
    let [hovered, pressed] = match fill {
        Some(fill) => [shade(fill, 0.85), shade(fill, 0.72)],
        None => [own.hovered.fill, own.pressed.fill],
    };
    Palette::shaded(normal, hovered, pressed, background)
}

/// Where a prepared widget draws.
pub(crate) enum WidgetPlace {
    /// The guide area of the node that holds the plots that declare it, by the node's path.
    Guide { owner: String },
    /// The cell of a widget leaf, by its position in `Tree::leaves`.
    Leaf(usize),
}

/// A widget prepared without a size in one place: its evaluated form without rectangles, where it
/// stands, its measure, and its control over its value alone.
pub(crate) struct PreparedWidget {
    pub(crate) group: usize,
    pub(crate) evaluated: EvaluatedWidget,
    pub(crate) place: WidgetPlace,
    pub(crate) side: GuideSide,
    /// The gap between the widget and what stands inside it.
    pub(crate) offset: f32,
    /// The computed `width` of the widget, or `None` for `auto`.
    pub(crate) width: Option<f32>,
    /// The preferred width of the widget, its `width` or the width of its content, and the
    /// height that it needs at that width.
    pub(crate) preferred: [f32; 2],
    control: Control<WidgetValue>,
}

/// What preparing the widgets reads.
pub(crate) struct WidgetInputs<'a> {
    pub(crate) chart: &'a Chart,
    pub(crate) resolved: &'a Resolved<'a>,
    pub(crate) styles: &'a ComputedStyles,
    /// The nodes of each widget, by its position in `Resolved::widgets`.
    pub(crate) nodes: &'a [WidgetNodes],
    /// The value of each variable that the extent of its slider holds, by name.
    pub(crate) held: &'a BTreeMap<String, ArrayRef>,
    pub(crate) engine: &'a LabelEngine,
}

/// The values that the domain of a widget covers.
enum DomainValues {
    /// The explicit ends of a slider or items of a radio group or a check box list, which take no
    /// fit.
    Explicit(ArrayRef),
    /// The summary of each copy of the widget, which the domain fits by its fit fields.
    Fitted(Vec<ArrayRef>, FitFields),
}

/// `values` without a dictionary: the values of a dictionary in their own type.
fn plain(values: &ArrayRef) -> ArrayRef {
    match values.data_type() {
        DataType::Dictionary(_, value_type) => {
            cast(values, value_type).unwrap_or_else(|_| values.clone())
        }
        _ => values.clone(),
    }
}

/// The values that the domain of `group` covers, or `None` for a widget without a domain.
fn domain_values(chart: &Chart, group: &WidgetGroup) -> Option<DomainValues> {
    Some(match group.widget.domain()? {
        widget_domain::Domain::Explicit(values) => {
            DomainValues::Explicit(chart.list_elements(values))
        }
        widget_domain::Domain::Summary(summary) => {
            let values = (group.members.iter())
                .filter_map(|member| member.summary.as_ref())
                .map(|values| plain(&chart.list_elements(values)))
                .collect();
            DomainValues::Fitted(values, FitFields::from(summary))
        }
    })
}

/// The members of a scale group that hold `values`, the values of the copies of a widget, whose
/// marks reach no farther than their values.
fn members(values: &[ArrayRef]) -> Vec<MemberValues> {
    values.iter().map(|values| (values.clone(), None)).collect()
}

/// The two ends of the extent of a slider over `domain`, with the type of the values of the
/// domain: the two explicit ends, or the domain that a scale fits from the values by the fit
/// fields, a time scale for dates and timestamps and a linear scale for numbers. Without values,
/// the extent is the `domain_empty` of the fit fields. The error is the reason that the domain
/// gives no extent: it has no values and no `domain_empty`, or the scale does not fit it, as a
/// time scale fits no `zero` and no `nice`.
fn interval(chart: &Chart, domain: &DomainValues) -> Result<(ArrayRef, DataType), String> {
    let (values, fields) = match domain {
        DomainValues::Explicit(ends) => return Ok((ends.clone(), ends.data_type().clone())),
        DomainValues::Fitted(values, fields) => (values, fields),
    };
    let fit = fields.interval(chart, FitDefaults::default());
    let empty = match &fit.options {
        DomainOptions::Interval(options) => options.empty.clone(),
        _ => None,
    };
    let value_type = (values.first().or(empty.as_ref()))
        .map_or(DataType::Float64, |values| values.data_type().clone());
    let scale_impl: Arc<dyn ScaleImpl> = match is_temporal(&value_type) {
        true => Arc::new(TimeScale),
        false => Arc::new(LinearScale),
    };
    let unfitted = unfitted_of(scale_impl, HashMap::new(), &value_type);
    let unfit = |error: EvalError| format!("the widget's domain does not fit: {error}");
    let ends = match summarize(&unfitted, &members(values)).map_err(unfit)? {
        Some(DomainSummary::Interval(summary)) if summary.extent().is_some() => {
            fitted_domain(&unfitted, &fit, &DomainSummary::Interval(summary)).map_err(unfit)?
        }
        // A scale without values takes its `domain_empty`, and a widget without one does not draw.
        _ => empty.ok_or("the widget's domain holds no values and has no `domain_empty`")?,
    };
    Ok((ends, value_type))
}

/// The items of a radio group or a check box list over `domain`: the explicit values in their
/// order, or the categories that an ordinal scale fits from the values by the `sort` of the fit
/// fields, without the null category, which is no item. The error is the reason that the domain
/// gives no items.
fn items(chart: &Chart, domain: &DomainValues) -> Result<ArrayRef, String> {
    let items = match domain {
        DomainValues::Explicit(values) => values.clone(),
        DomainValues::Fitted(values, fields) => {
            let fit = fields.categories(chart);
            let value_type = values
                .first()
                .map_or(DataType::Utf8, |values| values.data_type().clone());
            let unfitted = unfitted_of(Arc::new(OrdinalScale), HashMap::new(), &value_type);
            let fitted = || -> Result<Option<ArrayRef>, EvalError> {
                let Some(summary) = summarize(&unfitted, &members(values))? else {
                    return Ok(None);
                };
                let categories = fitted_domain(&unfitted, &fit, &summary)?;
                Ok(Some(filter(&categories, &is_not_null(&categories)?)?))
            };
            let unfit = |error| format!("the widget's domain does not fit: {error}");
            (fitted().map_err(unfit)?).ok_or("the widget's domain holds no items")?
        }
    };
    match items.is_empty() {
        true => Err("the widget's domain holds no items".to_string()),
        false => Ok(items),
    }
}

/// The nanoseconds of one unit of time.
fn nanoseconds(unit: &TimeUnit) -> f64 {
    match unit {
        TimeUnit::Second => 1e9,
        TimeUnit::Millisecond => 1e6,
        TimeUnit::Microsecond => 1e3,
        TimeUnit::Nanosecond => 1.0,
    }
}

/// The step of a slider over `data_type` from `step`, in the numbers of the slider: the number
/// of a step of numbers, and for a duration over dates or timestamps, the count of the units of
/// `data_type` that the duration holds. The dates and the timestamps of a type are whole counts
/// of its unit, so the step is the nearest whole count, and one unit at the least: a step of 12
/// hours over the days of a `Date32` is one day.
fn step_number(step: &ArrayRef, data_type: &DataType) -> Option<f64> {
    let unit = match data_type {
        DataType::Date32 => Some(86_400.0 * 1e9),
        DataType::Date64 => Some(nanoseconds(&TimeUnit::Millisecond)),
        DataType::Timestamp(unit, _) => Some(nanoseconds(unit)),
        _ => None,
    };
    let (DataType::Duration(step_unit), Some(unit)) = (step.data_type(), unit) else {
        return numbers(step).first().copied();
    };
    let count = numbers(&cast(step, &DataType::Int64).ok()?)
        .first()
        .copied()?;
    Some((count * nanoseconds(step_unit) / unit).round().max(1.0))
}

/// The side of a widget: its declaration's, or the computed `orient` of its node.
fn side_of(side: i32, style: &ComputedStyle) -> GuideSide {
    match proto::Side::try_from(side).unwrap_or_default() {
        proto::Side::Top => GuideSide::Top,
        proto::Side::Bottom => GuideSide::Bottom,
        proto::Side::Left => GuideSide::Left,
        proto::Side::Right => GuideSide::Right,
        _ => match style.keyword(Property::Orient) {
            Some("bottom" | "bottom-left" | "bottom-right") => GuideSide::Bottom,
            Some("left") => GuideSide::Left,
            Some("right") => GuideSide::Right,
            _ => GuideSide::Top,
        },
    }
}

/// The spec of `group`, or the reason that the widget does not draw. The extent of a slider or a
/// range slider of a variable holds `held`, the value of its variable when the chart was
/// installed or the host last set it, so a first value outside the domain has a place on the rail.
fn spec(chart: &Chart, group: &WidgetGroup, held: Option<&ArrayRef>) -> Result<WidgetSpec, String> {
    let kind = (group.widget.kind.as_ref()).ok_or("the widget has no kind")?;
    let domain = domain_values(chart, group);
    let format = |labels: Option<&proto::Labels>| {
        labels.map_or_else(String::new, |labels| labels.format.clone())
    };
    // The extent of a slider, with the type of its values and its step in its numbers.
    let interval = |step: Option<&proto::ValueRef>| -> Result<_, String> {
        let domain = domain.as_ref().ok_or("the widget has no domain")?;
        let (ends, data_type) = interval(chart, domain)?;
        let [Some(low), Some(high)] = slider_numbers(&ends, &data_type)[..] else {
            return Err(
                "the widget's domain is not two numbers, two dates, or two timestamps".to_string(),
            );
        };
        // The numbers of the held value: one of a slider, and the two of a range slider's struct.
        let held: Vec<Option<f64>> = match held
            .filter(|value| !value.is_null(0))
            .map(|held| (held, held.as_struct_opt()))
        {
            Some((_, Some(ends))) => (ends.columns().iter())
                .flat_map(|end| slider_numbers(end, &data_type))
                .collect(),
            Some((held, None)) => slider_numbers(held, &data_type),
            None => Vec::new(),
        };
        // A fitted end of negative zero, as a nice end can be, is zero, so its readout has no sign.
        let extent = (held.iter().flatten()).fold([low + 0.0, high + 0.0], |[low, high], value| {
            [low.min(*value), high.max(*value)]
        });
        let step = step.and_then(|step| step_number(chart.value(step), &data_type));
        Ok((extent, step, data_type))
    };
    let items = || items(chart, domain.as_ref().ok_or("the widget has no domain")?);
    Ok(match kind {
        widget::Kind::Slider(slider) => {
            let (domain, step, data_type) = interval(slider.step.as_ref())?;
            WidgetSpec::Slider {
                comparison: match proto::SliderComparison::try_from(slider.comparison) {
                    Ok(proto::SliderComparison::AtLeast) => SliderComparison::AtLeast,
                    Ok(proto::SliderComparison::AtMost) => SliderComparison::AtMost,
                    _ => SliderComparison::Equal,
                },
                domain,
                step,
                readout: format(slider.readout.as_ref()),
                data_type,
            }
        }
        widget::Kind::RangeSlider(slider) => {
            let (domain, step, data_type) = interval(slider.step.as_ref())?;
            WidgetSpec::RangeSlider {
                domain,
                step,
                readout: format(slider.readout.as_ref()),
                data_type,
            }
        }
        widget::Kind::Radio(radio) => {
            let items = items()?;
            WidgetSpec::Radio {
                labels: texts(&items),
                items,
                clear: (!radio.clear_label.is_empty()).then(|| radio.clear_label.clone()),
            }
        }
        widget::Kind::Checkboxes(_) => {
            let items = items()?;
            WidgetSpec::Checkboxes {
                labels: texts(&items),
                items,
            }
        }
        widget::Kind::Mode(widget) => {
            match widget.modes.as_ref().ok_or("the widget has no modes")? {
                proto::mode_widget::Modes::Group(group) => {
                    let modes: Vec<&proto::Mode> = (chart.message().modes.iter())
                        .filter(|mode| &mode.group == group)
                        .collect();
                    WidgetSpec::ModeGroup {
                        modes: modes.iter().map(|mode| mode.name.clone()).collect(),
                        labels: modes.iter().map(|mode| mode_label(mode)).collect(),
                    }
                }
                proto::mode_widget::Modes::Toggle(toggle) => WidgetSpec::ModeToggle {
                    mode: toggle.clone(),
                },
            }
        }
        widget::Kind::TextInput(input) => WidgetSpec::TextInput {
            placeholder: input.placeholder.clone(),
            initial_text: input.initial_text.clone(),
            autofocus: input.autofocus(),
            submit: input.update() == proto::TextInputUpdate::Submit,
            clear: input.clear_on_submit(),
            submissions: input.submissions.clone(),
        },
        widget::Kind::Checkbox(checkbox) => WidgetSpec::Checkbox {
            value: checkbox.value.as_ref().map_or_else(
                || new_null_array(&DataType::Null, 1),
                |value| chart.value(value).clone(),
            ),
        },
    })
}

/// The label of `mode`: its own, as Typst markup, or its name, as plain text.
fn mode_label(mode: &proto::Mode) -> Text {
    match mode.label.is_empty() {
        true => Text::plain(mode.name.as_str()),
        false => Text::markup(mode.label.as_str()),
    }
}

/// The widgets of a chart in each place that they draw in, with a warning for each widget that
/// does not draw, such as a slider whose domain holds no values. A widget whose node is hidden
/// does not draw there.
pub(crate) fn widgets(
    inputs: &WidgetInputs,
    warnings: &mut Vec<EvalWarning>,
) -> Vec<PreparedWidget> {
    let tree = &inputs.resolved.tree;
    let mut prepared = Vec::new();
    for (index, group) in inputs.resolved.widgets.iter().enumerate() {
        // The one place of the widget: the guide area of the node that holds its plots, or the
        // cell of its leaf.
        let place = match group.members[0].site {
            WidgetSite::Leaf(leaf) => WidgetPlace::Leaf(leaf),
            WidgetSite::Plot(_) => WidgetPlace::Guide {
                owner: group.owner.clone(),
            },
        };
        let nodes = &inputs.nodes[index];
        if inputs.styles[nodes.widget].is_hidden() {
            continue;
        }
        let variable = group.widget.variable().and_then(|name| {
            let mut declared = inputs.chart.variables().iter();
            let declared = declared.find(|variable| variable.name == *name)?;
            let initial = declared.initial.as_ref()?;
            Some((name, inputs.chart.value(initial).data_type().clone()))
        });
        let held = (variable.as_ref()).and_then(|(name, _)| inputs.held.get(*name));
        let spec = match spec(inputs.chart, group, held) {
            Ok(spec) => spec,
            Err(reason) => {
                let member = &group.members[0];
                warnings.push(EvalWarning::NotDrawn {
                    path: tree.widget_path(member.site, member.index),
                    reason,
                });
                continue;
            }
        };
        let target = match (group.widget.selection_target(), variable) {
            (Some(target), _) => WidgetTarget::Selection {
                selection: target.selection.clone(),
                column: target.column.clone(),
            },
            (None, Some((variable, data_type))) => WidgetTarget::Variable {
                variable: variable.to_string(),
                data_type,
            },
            (None, None) => WidgetTarget::Modes,
        };
        let style = &inputs.styles[nodes.widget];
        // A widget without a title takes the name of its column or of its variable, a mode
        // widget of a toggle takes the toggle's label, and a mode widget of a group has
        // none. A title without a text keeps that title, and a hidden title draws none.
        let declared = group.widget.title.as_ref();
        let title = match (crate::guides::authored(declared), &target, &spec) {
            _ if inputs.styles[nodes.title].is_hidden() => Text::plain(""),
            (Some(title), _, _) => Text::new(
                title.text.as_str(),
                crate::guides::title_syntax(Some(title)),
            ),
            (None, WidgetTarget::Selection { column, .. }, _) => Text::plain(column.as_str()),
            (None, WidgetTarget::Variable { variable, .. }, _) => Text::plain(variable.as_str()),
            (None, WidgetTarget::Modes, WidgetSpec::ModeToggle { mode }) => {
                (inputs.chart.message().modes.iter())
                    .find(|declared| &declared.name == mode)
                    .map_or_else(|| Text::plain(mode.as_str()), mode_label)
            }
            (None, WidgetTarget::Modes, _) => Text::plain(""),
        };
        let side = side_of(group.widget.orient, style);
        let evaluated = EvaluatedWidget {
            id: group.id.clone(),
            target: target.clone(),
            title,
            spec: spec.clone(),
            style: widget_style(inputs.styles, nodes),
            side,
            leaf: match &place {
                WidgetPlace::Leaf(leaf) => Some(tree.leaves[*leaf].path.clone()),
                WidgetPlace::Guide { .. } => None,
            },
            rect: [0.0; 4],
            clip: None,
        };
        let control = Control::new(
            &evaluated,
            WidgetValue::clone,
            |_, _| Rebuild::none(),
            |_, _| Rebuild::none(),
        );
        let cx = WidgetContext {
            engine: inputs.engine,
            style: &evaluated.style,
        };
        let width = style.number(Property::Width);
        let preferred = width.unwrap_or_else(|| control.max_content(Direction::Horizontal, &cx));
        prepared.push(PreparedWidget {
            group: index,
            place,
            side,
            offset: style_number(style, Property::Offset),
            width,
            preferred: [preferred, control.height(preferred, &cx).size],
            control,
            evaluated,
        });
    }
    prepared
}

impl PreparedWidget {
    /// The path of the node that holds the plots of the widget's group, or `None` for a widget
    /// of a leaf.
    pub(crate) fn owner(&self) -> Option<&str> {
        match &self.place {
            WidgetPlace::Guide { owner, .. } => Some(owner),
            WidgetPlace::Leaf(_) => None,
        }
    }

    /// The length of the widget along its side and its thickness across it, in a guide area: its
    /// preferred width and the height that it needs at that width.
    pub(crate) fn extent(&self) -> [f32; 2] {
        let [width, height] = self.preferred;
        match self.side.is_vertical() {
            true => [height, width],
            false => [width, height],
        }
    }

    /// The height that the widget needs at `width`, as the measure of its control gives it.
    pub(crate) fn height(&self, engine: &LabelEngine, width: f32) -> Measurement {
        let style = &self.evaluated.style;
        self.control.height(width, &WidgetContext { engine, style })
    }

    /// The least width of the widget at `height`, as the measure of its control gives it.
    pub(crate) fn min_width(&self, engine: &LabelEngine, height: f32) -> Measurement {
        let style = &self.evaluated.style;
        self.control.width(height, &WidgetContext { engine, style })
    }

    /// The marks of the widget at `value` in `slot`, with the rectangle that it draws in. A leaf
    /// draws at the size of `slot`, its box. A widget of a guide area draws from the start of
    /// `slot`, its slab's rectangle past its offset, along its side, and never longer than its
    /// preferred length.
    pub(crate) fn draw(
        &self,
        engine: &LabelEngine,
        value: &WidgetValue,
        slot: [f32; 4],
        in_box: bool,
    ) -> Result<(Vec<SceneMark>, [f32; 4]), EvalError> {
        let cx = WidgetContext {
            engine,
            style: &self.evaluated.style,
        };
        let [x, y, width, height] = slot;
        let [length, _] = self.extent();
        let rect = if in_box {
            slot
        } else if self.side.is_vertical() {
            [x, y, width, height.min(length)]
        } else {
            [x, y, width.min(length), height]
        };
        let placed = Placed {
            rect: Rect::new(rect[0], rect[1], rect[2], rect[3]),
            look: Look {
                enabled: true,
                ..Look::default()
            },
        };
        let view = self.control.view(value, &ControlState::None);
        let marks = (self.control.draw(&view, &placed, &cx))
            .map_err(|error| EvalError::Unsupported(format!("a widget that draws: {error}")))?;
        Ok((marks, rect))
    }
}
