//! The widgets of a chart: the controls that layers, plots, and widget leaves declare under keys,
//! which write clauses of the chart's selections, set the chart's variables, or turn the chart's
//! modes on and off. The copies of one key that share a widget are its group, whose spec and
//! domain the evaluator prepares once, and whose value is the clause of its identity in the state
//! of its selection, the value of its variable, or whether the chart's modes are on. The copies of
//! the plots and the layers of a group draw once in the guide area of the node that holds them, or
//! once beside each plot when the node's part rule for widgets keeps it, and each leaf of the
//! group draws in its own cell.

use std::{collections::BTreeMap, sync::Arc};

use arrow::{
    array::{
        new_null_array, Array, ArrayRef, AsArray, BooleanArray, Float64Array, Int64Array,
        ListArray, RecordBatch, StructArray, UInt32Array,
    },
    buffer::OffsetBuffer,
    compute::{cast, concat, sort_to_indices, take},
    datatypes::{DataType, Float64Type},
};
use avenger_chart::{
    proto::{self, widget, widget_domain},
    resolve::{Identity, Resolved, Tree, WidgetGroup, WidgetSite},
    Chart,
};
use avenger_eventstream::{
    scene::SceneGraphEvent,
    stream::{Disposition, Rebuild},
};
use avenger_guides::GuideSide;
use avenger_layout::{Direction, Measurement, Rect};
use avenger_scales::scalar::Scalar;
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_selection::{Clause, Condition, SelectionState};
use avenger_style::{ComputedStyle, ComputedStyles, NodeId, Property};
use avenger_typst_label::LabelEngine;
use avenger_widgets::{
    Checkbox, CheckboxList, CheckboxListState, CheckboxListView, CheckboxState, CheckboxView, Look,
    Paint, Palette, Placed, RadioDirection, RadioGroup, RadioGroupState, RadioGroupView,
    RangeSlider, RangeSliderState, RangeSliderView, Slider, SliderState, SliderView, Text,
    TextStyle, Widget, WidgetContext, WidgetError, WidgetEvent, WidgetStyle,
};

use crate::{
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
#[derive(Clone, Debug)]
pub enum WidgetSpec {
    /// One thumb over `domain`, which writes a range by its comparison.
    Slider {
        comparison: SliderComparison,
        domain: [f64; 2],
        step: Option<f64>,
        readout: String,
    },
    /// Two thumbs over `domain`, which write the range between them.
    RangeSlider {
        domain: [f64; 2],
        step: Option<f64>,
        readout: String,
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

/// A widget of an evaluation in one place: its identity, what it writes, its title, its spec, its
/// style, and the rectangle of each of its drawings in the scene. The copies of a widget that its
/// plots and its layers declare are one widget of an evaluation, which draws in their guide areas,
/// and each leaf of the widget is one more, which draws in the leaf's cell. They have one
/// identity, so they show one value and move together.
#[derive(Clone, Debug)]
pub struct EvaluatedWidget {
    pub key: String,
    /// The anchor of the widget's group, or `None` for a group that anchors at the root.
    pub anchor: Option<Identity>,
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
    /// The left, top, width, and height of each drawing.
    pub rects: Vec<[f32; 4]>,
}

impl EvaluatedWidget {
    /// The owner of the widget's clause: its key joined with the id of its anchor.
    pub fn owner(&self) -> String {
        Identity::owner_name(
            &self.key,
            (self.anchor.as_ref()).map_or("", |anchor| anchor.given_id().unwrap_or_default()),
        )
    }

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
        let mut clause = Clause::new(self.owner());
        clause.partition = self.partition();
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
                let (owner, partition) = (self.owner(), self.partition());
                (state.clauses)
                    .retain(|clause| clause.owner != owner || clause.partition != partition);
            }
            (None, None) => {}
        }
    }

    /// The position of the widget's clause among the clauses of `state`.
    fn position(&self, state: &SelectionState) -> Option<usize> {
        let owner = self.owner();
        let partition = self.partition();
        (state.clauses.iter())
            .position(|clause| clause.owner == owner && clause.partition == partition)
    }

    /// The partition values of the widget's anchor.
    fn partition(&self) -> BTreeMap<String, Scalar> {
        (self.anchor.iter().flat_map(|anchor| &anchor.partition))
            .map(|(column, value)| (column.clone(), Scalar(value.clone())))
            .collect()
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

/// The numbers of `values`, the values of a variable or of the domain of its slider, without
/// nulls: the numbers of [`numbers`], and for dates, the whole numbers that hold them, such as
/// the days of a date, which [`number`] sets back as dates. A slider of a selection writes its
/// range as numbers, which a column of dates does not compare with, so it reads numbers alone.
fn variable_numbers(values: &ArrayRef) -> Vec<f64> {
    match cast(values, &DataType::Float64) {
        Ok(_) => numbers(values),
        Err(_) => (cast(values, &DataType::Int64).as_ref()).map_or_else(|_| Vec::new(), numbers),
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
        let [low, high] = match condition {
            Some(Condition::Range { ends, .. }) => match cast(ends, &DataType::Float64) {
                Ok(ends) => {
                    let ends = ends.as_primitive::<Float64Type>();
                    [0, 1].map(|end| {
                        (ends.len() > end && ends.is_valid(end)).then(|| ends.value(end))
                    })
                }
                Err(_) => [None, None],
            },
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
                comparison, domain, ..
            } => WidgetValue::Number(match comparison {
                SliderComparison::Equal | SliderComparison::AtLeast => low.unwrap_or(domain[0]),
                SliderComparison::AtMost => high.unwrap_or(domain[1]),
            }),
            Self::RangeSlider { domain, .. } => {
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
            Self::Checkbox { .. } => WidgetValue::Checked(set.is_some()),
            Self::ModeGroup { .. } => WidgetValue::Item(None),
            Self::ModeToggle { .. } => WidgetValue::Checked(false),
        }
    }

    /// The conditions that the widget writes over `column` for `value`, or `None` in its clear
    /// state and for a mode widget. A slider writes a range whose end at the end of its domain is
    /// open, so the range keeps the rows past the domain, and the other widgets write a set.
    pub fn conditions(&self, column: &str, value: &WidgetValue) -> Option<Vec<Condition>> {
        let range = |low: Option<f64>, high: Option<f64>, exclude_end: bool| {
            (low.is_some() || high.is_some()).then(|| Condition::Range {
                column: column.to_string(),
                channel: None,
                ends: Arc::new(Float64Array::from(vec![low, high])) as ArrayRef,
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
                    ..
                },
                WidgetValue::Number(value),
            ) => match comparison {
                // Without a step, the bin is the value alone.
                SliderComparison::Equal => match step.filter(|step| *step > 0.0) {
                    Some(step) => range(Some(*value), Some(value + step), true),
                    None => range(Some(*value), Some(*value), false),
                },
                SliderComparison::AtLeast => {
                    range((*value > domain[0]).then_some(*value), None, false)
                }
                SliderComparison::AtMost => {
                    range(None, (*value < domain[1]).then_some(*value), false)
                }
            },
            (Self::RangeSlider { domain, .. }, WidgetValue::Range([low, high])) => range(
                (*low > domain[0]).then_some(*low),
                (*high < domain[1]).then_some(*high),
                false,
            ),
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
            Self::Slider { domain, .. } => {
                let value = variable_numbers(scalar).first().copied();
                WidgetValue::Number(value.unwrap_or(domain[0]))
            }
            Self::RangeSlider { domain, .. } => {
                let end = |name: &str, end: f64| {
                    (scalar.as_struct_opt().filter(|_| !null))
                        .and_then(|ends| {
                            variable_numbers(ends.column_by_name(name)?)
                                .first()
                                .copied()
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
            (Self::Checkbox { .. }, WidgetValue::Checked(checked)) => {
                let checked: ArrayRef = Arc::new(BooleanArray::from(vec![*checked]));
                cast(&checked, data_type).ok()
            }
            _ => None,
        }
    }
}

/// The scalar of `data_type` of the number `value` of a slider: the number itself in a type of
/// fractions, and the nearest whole number in a type of whole numbers, of dates, or of times.
fn number(value: f64, data_type: &DataType) -> Option<ArrayRef> {
    if data_type.is_floating() || matches!(data_type, DataType::Decimal128(..)) {
        let value: ArrayRef = Arc::new(Float64Array::from(vec![value]));
        return cast(&value, data_type).ok();
    }
    let whole: ArrayRef = Arc::new(Int64Array::from(vec![value.round() as i64]));
    // A date of days and a time of 32 bits cast from a whole number of 32 bits alone.
    (cast(&whole, data_type).ok())
        .or_else(|| cast(&cast(&whole, &DataType::Int32).ok()?, data_type).ok())
}

/// The name of a widget's kind, the `type` of its `widget` style node.
pub(crate) fn kind_name(kind: &widget::Kind) -> &'static str {
    match kind {
        widget::Kind::Slider(_) => "slider",
        widget::Kind::RangeSlider(_) => "range_slider",
        widget::Kind::Radio(_) => "radio",
        widget::Kind::Checkboxes(_) => "checkboxes",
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
}

/// What a [`Control`] shows.
#[derive(Debug, PartialEq)]
pub enum ControlView {
    Slider(SliderView),
    Range(RangeSliderView),
    Radio(RadioGroupView),
    Checkboxes(CheckboxListView),
    Checkbox(CheckboxView),
}

impl<State: Send + Sync + 'static> Control<State> {
    /// The control of `widget`, named by its owner and titled by its title, without a title when
    /// its title is empty, whose items, for a radio group or a check box list, run along its side,
    /// or for a leaf, in a row where the row fits its width.
    /// It reads its value from the state with `read` and writes each new value with `write`. A slider's gesture, which writes many
    /// values, ends with `settle` and its last value, and each change of the other kinds is a
    /// gesture of its own, which `write` alone ends.
    pub fn new(
        widget: &EvaluatedWidget,
        read: impl Fn(&State) -> WidgetValue + Send + Sync + 'static,
        write: impl Fn(&mut State, WidgetValue) -> Rebuild + Send + Sync + 'static,
        settle: impl Fn(&mut State, WidgetValue) -> Rebuild + Send + Sync + 'static,
    ) -> Self {
        let owner = widget.owner();
        let (id, title, spec) = (owner.as_str(), &widget.title, &widget.spec);
        let direction = match (&widget.leaf, widget.side.is_vertical()) {
            (Some(_), _) => RadioDirection::Auto,
            (None, true) => RadioDirection::Column,
            (None, false) => RadioDirection::Row,
        };
        let read: Read<State> = Arc::new(read);
        let write: Write<State> = Arc::new(write);
        let settle: Write<State> = Arc::new(settle);
        match spec {
            WidgetSpec::Slider {
                domain,
                step,
                readout,
                ..
            } => {
                let mut slider = Slider::new(id, domain[0]..=domain[1]);
                if !title.source().is_empty() {
                    slider = slider.label(title.clone());
                }
                if !readout.is_empty() {
                    slider = slider.readout(readout);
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
                        .on_settle(move |state, value| settle(state, WidgetValue::Number(value))),
                )
            }
            WidgetSpec::RangeSlider {
                domain,
                step,
                readout,
            } => {
                let mut slider = RangeSlider::new(id, domain[0]..=domain[1]);
                if !title.source().is_empty() {
                    slider = slider.label(title.clone());
                }
                if !readout.is_empty() {
                    slider = slider.readout(readout);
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
                        .on_settle(move |state, range| settle(state, WidgetValue::Range(range))),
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
        );
        if !fits {
            *own = match self {
                Control::Slider(_) => ControlState::Slider(Default::default()),
                Control::Range(_) => ControlState::Range(Default::default()),
                Control::Radio(_) => ControlState::Radio(Default::default()),
                Control::Checkboxes(_) => ControlState::Checkboxes(Default::default()),
                Control::Checkbox(_) => ControlState::Checkbox(Default::default()),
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
            _ => each!(self, inner => inner.disposition(event, placed, app, &Default::default())),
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
    let own = match styles.preferences().color_scheme {
        avenger_style::ColorScheme::Light => WidgetStyle::default(),
        avenger_style::ColorScheme::Dark => WidgetStyle::dark(),
    };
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
    // `outline-style: auto` and `outline-color: auto` keep the widget's own ring.
    let style = &styles[nodes.widget];
    widget.focus_width = match style.keyword(Property::OutlineStyle) {
        Some("none") => 0.0,
        _ => style
            .number(Property::OutlineWidth)
            .unwrap_or(widget.focus_width),
    };
    widget.focus_offset = (style.number(Property::OutlineOffset)).unwrap_or(widget.focus_offset);
    if let Some(color) = style.color(Property::OutlineColor) {
        widget.focus_color = color;
    }
    widget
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
    /// The guide areas of the plots and the layers of its group.
    Guide {
        /// The path of the node that holds the plots and the layers of the group, whose part
        /// rule for widgets decides how many times the widget draws.
        owner: String,
        /// The plots of the group and of its layers, by their positions in `Tree::plots`.
        plots: Vec<usize>,
    },
    /// The cell of a widget leaf, by its position in `Tree::leaves`.
    Leaf(usize),
}

/// A widget prepared without a size in one place: its evaluated form without rectangles, where it
/// stands, its measure, and its control over its value alone.
pub(crate) struct PreparedWidget {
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
    pub(crate) drawn: &'a [RecordBatch],
    pub(crate) styles: &'a ComputedStyles,
    /// The nodes of each group that a plot or a layer declares, by its position in
    /// `Resolved::widgets`.
    pub(crate) nodes: &'a [Option<WidgetNodes>],
    /// The nodes of each widget leaf, by its position in `Tree::leaves`.
    pub(crate) leaves: &'a [WidgetNodes],
    /// The value of each variable that the extent of its slider holds, by name.
    pub(crate) held: &'a BTreeMap<String, ArrayRef>,
    pub(crate) engine: &'a LabelEngine,
}

/// The path of the innermost node that holds the plots and the layers that declare a copy of
/// `group`, whose guide area draws the widget, or `None` for a group of leaves alone.
pub(crate) fn guide_owner(tree: &Tree, group: &WidgetGroup) -> Option<String> {
    (group.members.iter())
        .filter(|member| !matches!(member.site, WidgetSite::Leaf(_)))
        .map(|member| tree.site_path(member.site).to_string())
        .reduce(|held, path| {
            let common = (held.split('.').zip(path.split('.')))
                .take_while(|(held, path)| held == path)
                .map(|(step, _)| step);
            common.collect::<Vec<_>>().join(".")
        })
}

/// The values that the domain of `group` fits, with whether its fit contains zero and whether they
/// are explicit: its explicit values, the summaries of its copies, or its targets' columns in the
/// drawn rows of the layers of its copies.
fn domain_values(
    chart: &Chart,
    group: &WidgetGroup,
    drawn: &[RecordBatch],
) -> Option<(ArrayRef, Option<bool>, bool)> {
    let joined = |values: Vec<ArrayRef>| {
        let refs: Vec<&dyn Array> = values.iter().map(|values| values.as_ref()).collect();
        concat(&refs).ok()
    };
    Some(match group.widget.domain()? {
        widget_domain::Domain::Explicit(values) => (chart.list_elements(values), None, true),
        widget_domain::Domain::Summary(summary) => {
            let values = (group.members.iter())
                .filter_map(|member| member.summary.as_ref())
                .map(|values| chart.list_elements(values))
                .collect();
            (joined(values)?, summary.zero, false)
        }
        widget_domain::Domain::Data(data) => {
            let columns = (group.members.iter())
                .filter_map(|member| {
                    drawn[member.layer()?]
                        .column_by_name(&member.column)
                        .cloned()
                })
                .collect();
            (joined(columns)?, data.zero, false)
        }
    })
}

/// The interval of `numbers`, the numbers of the values of a slider's domain: the two explicit
/// ends, or the least and the greatest number, with zero when the fit asks for it. `None` without
/// numbers.
fn interval(numbers: &[f64], explicit: bool, zero: Option<bool>) -> Option<[f64; 2]> {
    if explicit {
        return (numbers.len() == 2).then(|| [numbers[0], numbers[1]]);
    }
    let low = numbers.iter().copied().fold(f64::INFINITY, f64::min);
    let high = numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !(low.is_finite() && high.is_finite()) {
        return None;
    }
    Some(match zero.unwrap_or(false) {
        true => [low.min(0.0), high.max(0.0)],
        false => [low, high],
    })
}

/// The items of a radio group or a check box list from `values`: the explicit values in their
/// order, or the distinct values that are not null, in ascending order. `None` without items.
fn items(values: &ArrayRef, explicit: bool) -> Option<ArrayRef> {
    if explicit {
        return (!values.is_empty()).then(|| values.clone());
    }
    let order = sort_to_indices(values.as_ref(), None, None).ok()?;
    let sorted = take(values.as_ref(), &order, None).ok()?;
    let labels = texts(&sorted);
    let keep: UInt32Array = (0..sorted.len())
        .filter(|&row| sorted.is_valid(row) && (row == 0 || labels[row] != labels[row - 1]))
        .map(|row| row as u32)
        .collect();
    let items = take(sorted.as_ref(), &keep, None).ok()?;
    (!items.is_empty()).then_some(items)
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
fn spec(
    chart: &Chart,
    group: &WidgetGroup,
    drawn: &[RecordBatch],
    held: Option<&ArrayRef>,
) -> Result<WidgetSpec, String> {
    let kind = (group.widget.kind.as_ref()).ok_or("the widget has no kind")?;
    let domain = domain_values(chart, group, drawn);
    let step = |step: Option<&proto::ValueRef>| {
        step.and_then(|step| numbers(chart.value(step)).first().copied())
    };
    let format = |labels: Option<&proto::Labels>| {
        labels.map_or_else(String::new, |labels| labels.format.clone())
    };
    // A slider of a variable runs over dates too, by the whole numbers that hold them.
    let read = match group.widget.variable() {
        Some(_) => variable_numbers,
        None => numbers,
    };
    let interval = || {
        let [low, high] = (domain.as_ref())
            .and_then(|(values, zero, explicit)| interval(&read(values), *explicit, *zero))?;
        // The numbers of the held value: one of a slider, and the two of a range slider's struct.
        let held: Vec<f64> = match held.map(|held| (held, held.as_struct_opt())) {
            Some((_, Some(ends))) => (ends.columns().iter()).flat_map(variable_numbers).collect(),
            Some((held, None)) => variable_numbers(held),
            None => Vec::new(),
        };
        Some(held.iter().fold([low, high], |[low, high], value| {
            [low.min(*value), high.max(*value)]
        }))
    };
    let items = || (domain.as_ref()).and_then(|(values, _, explicit)| items(values, *explicit));
    Ok(match kind {
        widget::Kind::Slider(slider) => WidgetSpec::Slider {
            comparison: match proto::SliderComparison::try_from(slider.comparison) {
                Ok(proto::SliderComparison::AtLeast) => SliderComparison::AtLeast,
                Ok(proto::SliderComparison::AtMost) => SliderComparison::AtMost,
                _ => SliderComparison::Equal,
            },
            domain: interval().ok_or("the slider's domain holds no numbers")?,
            step: step(slider.step.as_ref()),
            readout: format(slider.readout.as_ref()),
        },
        widget::Kind::RangeSlider(slider) => WidgetSpec::RangeSlider {
            domain: interval().ok_or("the range slider's domain holds no numbers")?,
            step: step(slider.step.as_ref()),
            readout: format(slider.readout.as_ref()),
        },
        widget::Kind::Radio(radio) => {
            let items = items().ok_or("the radio group's domain holds no items")?;
            WidgetSpec::Radio {
                labels: texts(&items),
                items,
                clear: (!radio.clear_label.is_empty()).then(|| radio.clear_label.clone()),
            }
        }
        widget::Kind::Checkboxes(_) => {
            let items = items().ok_or("the check box list's domain holds no items")?;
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
/// does not draw, such as a slider whose domain holds no numbers. A widget whose node is hidden
/// does not draw there.
pub(crate) fn widgets(
    inputs: &WidgetInputs,
    warnings: &mut Vec<EvalWarning>,
) -> Vec<PreparedWidget> {
    let tree = &inputs.resolved.tree;
    let mut prepared = Vec::new();
    for (index, group) in inputs.resolved.widgets.iter().enumerate() {
        // The guide areas of the plots and the layers of the group, then the cell of each leaf.
        let guide =
            (guide_owner(tree, group).zip(inputs.nodes[index].as_ref())).map(|(owner, nodes)| {
                let mut plots: Vec<usize> = (group.members.iter())
                    .filter_map(|member| match member.site {
                        WidgetSite::Layer(layer) => Some(tree.layers[layer].plot),
                        WidgetSite::Plot(plot) => Some(plot),
                        WidgetSite::Leaf(_) => None,
                    })
                    .collect();
                plots.dedup();
                (WidgetPlace::Guide { owner, plots }, nodes)
            });
        let leaves = group.members.iter().filter_map(|member| match member.site {
            WidgetSite::Leaf(leaf) => Some((WidgetPlace::Leaf(leaf), &inputs.leaves[leaf])),
            _ => None,
        });
        let places: Vec<(WidgetPlace, &WidgetNodes)> = (guide.into_iter().chain(leaves))
            .filter(|(_, nodes)| !inputs.styles[nodes.widget].is_hidden())
            .collect();
        if places.is_empty() {
            continue;
        }
        let variable = group.widget.variable().and_then(|name| {
            let mut declared = inputs.chart.variables().iter();
            let declared = declared.find(|variable| variable.name == *name)?;
            let initial = declared.initial.as_ref()?;
            Some((name, inputs.chart.value(initial).data_type().clone()))
        });
        let held = (variable.as_ref()).and_then(|(name, _)| inputs.held.get(*name));
        let spec = match spec(inputs.chart, group, inputs.drawn, held) {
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
        for (place, nodes) in places {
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
                (None, WidgetTarget::Variable { variable, .. }, _) => {
                    Text::plain(variable.as_str())
                }
                (None, WidgetTarget::Modes, WidgetSpec::ModeToggle { mode }) => {
                    (inputs.chart.message().modes.iter())
                        .find(|declared| &declared.name == mode)
                        .map_or_else(|| Text::plain(mode.as_str()), mode_label)
                }
                (None, WidgetTarget::Modes, _) => Text::plain(""),
            };
            let side = side_of(group.widget.orient, style);
            let evaluated = EvaluatedWidget {
                key: group.key.clone(),
                anchor: group.anchor.clone(),
                target: target.clone(),
                title,
                spec: spec.clone(),
                style: widget_style(inputs.styles, nodes),
                side,
                leaf: match &place {
                    WidgetPlace::Leaf(leaf) => Some(tree.leaves[*leaf].path.clone()),
                    WidgetPlace::Guide { .. } => None,
                },
                rects: Vec::new(),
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
            let preferred =
                width.unwrap_or_else(|| control.max_content(Direction::Horizontal, &cx));
            prepared.push(PreparedWidget {
                place,
                side,
                offset: style_number(style, Property::Offset),
                width,
                preferred: [preferred, control.height(preferred, &cx).size],
                control,
                evaluated,
            });
        }
    }
    prepared
}

impl PreparedWidget {
    /// The path of the node that holds the plots and the layers of the widget's group, or `None`
    /// for a widget of a leaf.
    pub(crate) fn owner(&self) -> Option<&str> {
        match &self.place {
            WidgetPlace::Guide { owner, .. } => Some(owner),
            WidgetPlace::Leaf(_) => None,
        }
    }

    /// Whether the widget draws in the guide area of the plot at `plot` in `Tree::plots`.
    pub(crate) fn stands_by(&self, plot: usize) -> bool {
        match &self.place {
            WidgetPlace::Guide { plots, .. } => plots.contains(&plot),
            WidgetPlace::Leaf(_) => false,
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
    ) -> Result<(Vec<SceneMark>, [f32; 4]), EvalError> {
        let cx = WidgetContext {
            engine,
            style: &self.evaluated.style,
        };
        let [x, y, width, height] = slot;
        let [length, _] = self.extent();
        let rect = match (&self.place, self.side.is_vertical()) {
            (WidgetPlace::Leaf(_), _) => slot,
            (WidgetPlace::Guide { .. }, true) => [x, y, width, height.min(length)],
            (WidgetPlace::Guide { .. }, false) => [x, y, width.min(length), height],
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
