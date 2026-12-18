//! The rules of the widgets that plots and leaves declare, each alone: its id, its target, and
//! its kind, with the domain, the step, the value, and the labels of the kind, and the rules of
//! the chart's variables. A widget reads no table, so its values have the type of its domain.

use arrow::{
    array::{Array, ArrayRef},
    compute::{cast, kernels::cmp::lt},
    datatypes::DataType,
};

use super::{
    classes, dictionary_values, fail, keyed, label_settings, positive, shown_labels, title,
    value_key, Checker, Result, REQUIRED,
};
use crate::proto::{self, widget, widget_domain, widget_target, SliderComparison};

/// Whether a widget's domain is an interval, for a slider, or items, for a radio group and a check
/// box list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Interval,
    Items,
}

/// What a widget writes: a clause of a selection, or the variable that it sets, with its initial
/// value.
enum Target<'a> {
    Selection,
    Variable(&'a str, &'a ArrayRef),
}

impl Checker<'_> {
    /// Checks the variables of the chart: the variables with one name have equal initial values,
    /// and no variable has the name of a selection.
    pub(super) fn variables(&self) -> Result<()> {
        let variables = &self.chart.message.variables;
        let mut keys = Vec::with_capacity(variables.len());
        for (index, variable) in variables.iter().enumerate() {
            let path = format!("variables[{index}]");
            if self.selections.contains(variable.name.as_str()) {
                return Err(fail(
                    format!("{path}.name"),
                    format!(
                        "`{}` names a selection of the chart, and a variable has a name of its own",
                        variable.name
                    ),
                ));
            }
            let path = format!("{path}.initial");
            let initial = self.values.scalar(variable.initial.as_ref(), &path)?;
            let key = value_key(initial).map_err(|reason| fail(&path, reason))?;
            keys.push((variable.name.as_str(), key));
        }
        keyed(
            &keys,
            |(name, _)| *name,
            |a, b| a.1 == b.1,
            "variables",
            "variables",
        )
    }

    /// Checks the widgets that the plot at `path` declares, at most one for each id.
    pub(super) fn widgets(&self, widgets: &[proto::Widget], path: &str) -> Result<()> {
        for (index, declared) in widgets.iter().enumerate() {
            let path = format!("{path}.widgets[{index}]");
            if widgets[..index]
                .iter()
                .any(|earlier| earlier.id == declared.id)
            {
                return Err(fail(
                    format!("{path}.id"),
                    format!(
                        "a plot declares the id `{}` of a widget at most once{}",
                        declared.id,
                        declared.default_id_hint()
                    ),
                ));
            }
            self.widget(declared, &path)?;
        }
        Ok(())
    }

    /// Checks the widget `declared` at `path`.
    pub(super) fn widget(&self, declared: &proto::Widget, path: &str) -> Result<()> {
        if let Some(item) = &declared.item {
            item.check_hosted().map_err(|e| fail(path, e))?;
        }
        classes(&declared.classes, path)?;
        title(declared.title.as_ref(), &format!("{path}.title"), false)?;
        positive(declared.width, &format!("{path}.width"))?;
        let kind = declared.kind.as_ref().expect(REQUIRED);
        let kind_path = format!("{path}.{}", kind_name(kind));
        if let widget::Kind::Mode(mode) = kind {
            return self.mode_widget(mode, &kind_path);
        }
        let target = declared.target().expect(REQUIRED);
        let target = self.target(target, &format!("{kind_path}.target"))?;
        let value_type = match kind {
            widget::Kind::Slider(slider) => {
                let path = &kind_path;
                let domain_type = self.domain(
                    slider.domain.as_ref(),
                    Family::Interval,
                    &format!("{path}.domain"),
                )?;
                match target {
                    Target::Variable(..) if slider.comparison != 0 => {
                        return Err(fail(
                            format!("{path}.comparison"),
                            "a slider of a variable writes no clause, so it has no comparison",
                        ));
                    }
                    Target::Variable(..) => {}
                    _ => {
                        let equal = matches!(
                            SliderComparison::try_from(slider.comparison),
                            Ok(SliderComparison::Unspecified | SliderComparison::Equal)
                        );
                        if equal && slider.step.is_none() {
                            return Err(fail(
                                format!("{path}.step"),
                                "an equal slider has a step, because it writes the step's bin",
                            ));
                        }
                    }
                }
                self.step(
                    slider.step.as_ref(),
                    domain_type.as_ref(),
                    &format!("{path}.step"),
                )?;
                self.widget_labels(
                    slider.readout.as_ref(),
                    domain_type.as_ref(),
                    &format!("{path}.readout"),
                )?;
                domain_type
            }
            widget::Kind::RangeSlider(slider) => {
                let path = &kind_path;
                let domain_type = self.domain(
                    slider.domain.as_ref(),
                    Family::Interval,
                    &format!("{path}.domain"),
                )?;
                self.step(
                    slider.step.as_ref(),
                    domain_type.as_ref(),
                    &format!("{path}.step"),
                )?;
                self.widget_labels(
                    slider.readout.as_ref(),
                    domain_type.as_ref(),
                    &format!("{path}.readout"),
                )?;
                domain_type.map(|data_type| {
                    let field =
                        |name: &str| arrow::datatypes::Field::new(name, data_type.clone(), true);
                    DataType::Struct(vec![field("low"), field("high")].into())
                })
            }
            widget::Kind::Radio(radio) => {
                let path = &kind_path;
                let domain_type = self.domain(
                    radio.domain.as_ref(),
                    Family::Items,
                    &format!("{path}.domain"),
                )?;
                self.widget_labels(
                    radio.labels.as_ref(),
                    domain_type.as_ref(),
                    &format!("{path}.labels"),
                )?;
                domain_type
            }
            widget::Kind::Checkboxes(checkboxes) => {
                let path = &kind_path;
                let domain_type = self.domain(
                    checkboxes.domain.as_ref(),
                    Family::Items,
                    &format!("{path}.domain"),
                )?;
                self.widget_labels(
                    checkboxes.labels.as_ref(),
                    domain_type.as_ref(),
                    &format!("{path}.labels"),
                )?;
                domain_type.map(|data_type| {
                    DataType::List(arrow::datatypes::Field::new("item", data_type, true).into())
                })
            }
            widget::Kind::TextInput(input) => {
                let Target::Variable(name, initial) = &target else {
                    return Err(fail(&kind_path, "text_input requires a STRING variable"));
                };
                if initial.is_null(0)
                    || !super::is_string(initial.data_type())
                    || arrow::util::display::array_value_to_string(initial.as_ref(), 0)
                        .map_or(true, |text| text.contains(['\r', '\n']))
                {
                    return Err(fail(
                        &kind_path,
                        format!("`{name}` must have a non-null single-line STRING value"),
                    ));
                }
                if proto::TextInputUpdate::try_from(input.update).is_err() {
                    return Err(fail(
                        format!("{kind_path}.update"),
                        "update must be input or submit",
                    ));
                }
                if input.clear_on_submit() && input.update() != proto::TextInputUpdate::Submit {
                    return Err(fail(
                        format!("{kind_path}.clear_on_submit"),
                        "clear_on_submit requires update => 'submit'",
                    ));
                }
                if let Some(seed) = &input.initial_text {
                    if input.update() != proto::TextInputUpdate::Submit {
                        return Err(fail(
                            format!("{kind_path}.initial_text"),
                            "initial_text requires update => 'submit'",
                        ));
                    }
                    if seed.contains(['\r', '\n']) {
                        return Err(fail(
                            format!("{kind_path}.initial_text"),
                            "initial_text must be a single-line STRING",
                        ));
                    }
                }
                if let Some(count) = &input.submissions {
                    let path = format!("{kind_path}.submissions");
                    let count_target = widget_target::Target::Variable(count.clone());
                    let Target::Variable(_, value) = self.target(&count_target, &path)? else {
                        unreachable!()
                    };
                    if count == *name
                        || value.is_null(0)
                        || value
                            .as_any()
                            .downcast_ref::<arrow::array::Int64Array>()
                            .is_none_or(|a| a.value(0) < 0)
                    {
                        return Err(fail(
                            path,
                            "submissions requires a separate non-negative INT64 variable",
                        ));
                    }
                }
                None
            }
            widget::Kind::Checkbox(checkbox) => {
                let path = format!("{kind_path}.value");
                match (&target, checkbox.value.as_ref()) {
                    (Target::Variable(..), Some(_)) => {
                        return Err(fail(
                            path,
                            "a check box of a variable sets a Boolean, so it has no value",
                        ));
                    }
                    (Target::Variable(..), None) => {}
                    (_, None) => {
                        return Err(fail(
                            path,
                            "a check box of a selection has the value that a checked box selects",
                        ));
                    }
                    (_, Some(value)) => {
                        self.values.scalar(value, &path)?;
                    }
                }
                Some(DataType::Boolean)
            }
            widget::Kind::Mode(_) => unreachable!("a mode widget returned before its target"),
        };
        if let (Target::Variable(name, initial), Some(value_type)) = (&target, value_type) {
            if !same_value_type(initial.data_type(), &value_type) {
                return Err(fail(
                    format!("{kind_path}.target.variable"),
                    format!(
                        "the widget sets {}, and the initial value of the variable `{name}` is {}",
                        described(&value_type),
                        initial.data_type()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Checks that the group or the toggle of a mode widget at `path` is one of the chart's.
    fn mode_widget(&self, widget: &proto::ModeWidget, path: &str) -> Result<()> {
        let modes = &self.chart.message.modes;
        match widget.modes.as_ref().expect(REQUIRED) {
            proto::mode_widget::Modes::Group(group) => {
                if !modes.iter().any(|mode| &mode.group == group) {
                    return Err(fail(
                        format!("{path}.group"),
                        format!("the chart has no group of modes `{group}`"),
                    ));
                }
            }
            proto::mode_widget::Modes::Toggle(toggle) => {
                if !(modes.iter()).any(|mode| &mode.name == toggle && mode.group.is_empty()) {
                    return Err(fail(
                        format!("{path}.toggle"),
                        format!("the chart has no toggle `{toggle}`, a mode without a group"),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Checks the target of a widget at `path`: its selection or its variable is one of the
    /// chart's. The column of a selection target is a name alone, which no table checks.
    fn target(&self, target: &widget_target::Target, path: &str) -> Result<Target<'_>> {
        match target {
            widget_target::Target::Selection(target) => {
                let path = format!("{path}.selection");
                self.selection(&target.selection, &format!("{path}.selection"))?;
                Ok(Target::Selection)
            }
            widget_target::Target::Variable(name) => {
                let variables = &self.chart.message.variables;
                let Some(variable) = variables.iter().find(|variable| &variable.name == name)
                else {
                    return Err(fail(
                        format!("{path}.variable"),
                        format!("the chart has no variable `{name}`"),
                    ));
                };
                let initial = self.values.scalar(variable.initial.as_ref(), path)?;
                Ok(Target::Variable(&variable.name, initial))
            }
        }
    }

    /// Checks a widget's domain of `family`, and returns the type of its values.
    fn domain(
        &self,
        domain: Option<&proto::WidgetDomain>,
        family: Family,
        path: &str,
    ) -> Result<Option<DataType>> {
        let domain = (domain.and_then(|domain| domain.domain.as_ref())).expect(REQUIRED);
        let (values, fit) = match domain {
            widget_domain::Domain::Explicit(values) => {
                let path = format!("{path}.explicit");
                let values = self.values.list(values, &path)?;
                match family {
                    Family::Interval => ascending_ends(&values, &path)?,
                    Family::Items if values.is_empty() => {
                        return Err(fail(&path, "a widget's explicit items are one or more"))
                    }
                    Family::Items => {}
                }
                (values, None)
            }
            widget_domain::Domain::Summary(summary) => {
                let values = self
                    .values
                    .list(summary.values.as_ref(), &format!("{path}.summary.values"))?;
                let interval = [
                    ("zero", summary.zero.is_some()),
                    ("nice", summary.nice.is_some()),
                    ("pin", summary.pin.is_some()),
                    ("domain_empty", summary.domain_empty.is_some()),
                ];
                (values, Some(("summary", interval, summary.sort.is_some())))
            }
        };
        if let Some((kind, interval, sort)) = fit {
            let interval = interval.iter().find(|(_, set)| *set).map(|(name, _)| *name);
            match (family, interval, sort) {
                (Family::Interval, _, true) => {
                    return Err(fail(
                        format!("{path}.{kind}.sort"),
                        "a slider's domain fits as an interval",
                    ))
                }
                (Family::Items, Some(field), _) => {
                    return Err(fail(
                        format!("{path}.{kind}.{field}"),
                        "the items of a widget fit as categories",
                    ))
                }
                _ => {}
            }
        }
        let data_type = dictionary_values(values.data_type()).clone();
        if family == Family::Interval && !(data_type.is_numeric() || is_temporal(&data_type)) {
            return Err(fail(
                path,
                format!("a slider runs over numbers, dates, or timestamps, not {data_type}"),
            ));
        }
        Ok(Some(data_type))
    }

    /// Checks a slider's step: a number for a domain of numbers, or a duration for a domain of dates
    /// or timestamps, more than 0.
    fn step(
        &self,
        step: Option<&proto::ValueRef>,
        domain: Option<&DataType>,
        path: &str,
    ) -> Result<()> {
        let Some(step) = step else {
            return Ok(());
        };
        let step = self.values.scalar(step, path)?;
        let data_type = step.data_type();
        let fits = match domain {
            Some(domain) if is_temporal(domain) => matches!(data_type, DataType::Duration(_)),
            Some(_) => data_type.is_numeric(),
            None => data_type.is_numeric() || matches!(data_type, DataType::Duration(_)),
        };
        if !fits {
            return Err(fail(
                path,
                "a step is a number for a domain of numbers, and a duration for a domain of dates \
                 or timestamps",
            ));
        }
        let as_number = match data_type {
            DataType::Duration(_) => {
                cast(step, &DataType::Int64).and_then(|step| cast(&step, &DataType::Float64))
            }
            _ => cast(step, &DataType::Float64),
        }
        .map_err(|error| fail(path, error.to_string()))?;
        let positive = (as_number.as_any())
            .downcast_ref::<arrow::array::Float64Array>()
            .is_some_and(|number| number.is_valid(0) && number.value(0) > 0.0);
        if !positive {
            return Err(fail(path, "a step is more than 0"));
        }
        Ok(())
    }

    /// Checks the pattern of labels or of a readout for values of the domain's type, and that they
    /// take none of the settings of the labels of guides.
    fn widget_labels(
        &self,
        labels: Option<&proto::Labels>,
        domain: Option<&DataType>,
        path: &str,
    ) -> Result<()> {
        shown_labels(labels, path, "a widget")?;
        label_settings(labels, path, "a widget", &[])?;
        match (labels, domain) {
            (Some(labels), Some(domain)) => {
                self.pattern(&labels.format, domain, &format!("{path}.format"))
            }
            _ => Ok(()),
        }
    }
}

/// The name of the field of a widget's kind.
fn kind_name(kind: &widget::Kind) -> &'static str {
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

fn is_temporal(data_type: &DataType) -> bool {
    matches!(
        data_type,
        DataType::Date32 | DataType::Date64 | DataType::Timestamp(_, _)
    )
}

/// Whether the type `initial` of the initial value of a variable is `value`, the type of the
/// value that a widget sets, without their dictionaries and whatever the names and the nullability
/// of the items of a list and of the fields of a struct.
fn same_value_type(initial: &DataType, value: &DataType) -> bool {
    match (dictionary_values(initial), value) {
        (DataType::List(initial), DataType::List(value)) => {
            same_value_type(initial.data_type(), value.data_type())
        }
        (DataType::Struct(initial), DataType::Struct(value)) => {
            initial.len() == value.len()
                && (initial.iter().zip(value)).all(|(initial, value)| {
                    initial.name() == value.name()
                        && same_value_type(initial.data_type(), value.data_type())
                })
        }
        (initial, value) => initial == value,
    }
}

/// The type `value` of the value that a widget sets, as an error names it.
fn described(value: &DataType) -> String {
    match value {
        DataType::Struct(fields) => format!(
            "a struct of the fields `low` and `high` of type {}",
            fields[0].data_type()
        ),
        DataType::List(item) => format!("a list of {}", item.data_type()),
        other => format!("a value of type {other}"),
    }
}

/// Checks the explicit domain of a slider: two ends, not null, in ascending order.
fn ascending_ends(values: &ArrayRef, path: &str) -> Result<()> {
    if values.len() != 2 || values.null_count() > 0 {
        return Err(fail(
            path,
            "a slider's explicit domain holds two ends that are not null",
        ));
    }
    let less = lt(&values.slice(1, 1), &values.slice(0, 1))
        .map_err(|error| fail(path, error.to_string()))?;
    if less.true_count() > 0 {
        return Err(fail(
            path,
            "a slider's explicit ends are in ascending order",
        ));
    }
    Ok(())
}
