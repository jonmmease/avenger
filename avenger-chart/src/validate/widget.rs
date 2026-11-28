//! The rules of the widgets that layers, plots, and leaves declare, each alone: its key, its
//! target, and its kind, with the domain, the step, the value, and the labels of the kind, against
//! the layer's table, or for a widget that reads no table, against its domain, and the rules of
//! the chart's variables.

use arrow::{
    array::{Array, ArrayRef},
    compute::{cast, kernels::cmp::lt},
    datatypes::DataType,
    record_batch::RecordBatch,
};

use super::{
    classes, dictionary_values, fail, keyed, label_settings, positive, shown_labels, title,
    tree::Scope, value_key, Checker, Result, REQUIRED,
};
use crate::proto::{self, widget, widget_domain, widget_target, SliderComparison};

/// Whether a widget's domain is an interval, for a slider, or items, for a radio group and a check
/// box list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Interval,
    Items,
}

/// What declares a widget, which decides what its column is checked against.
#[derive(Clone, Copy)]
pub(super) enum Site<'a> {
    /// A layer with its table, whose partition columns the scope holds.
    Layer(&'a RecordBatch, &'a Scope),
    /// A plot, whose widgets read no table.
    Plot,
    /// A widget leaf, whose widget reads no table.
    Leaf,
}

impl Site<'_> {
    /// The name of the site in an error.
    fn name(self) -> &'static str {
        match self {
            Site::Layer(..) => "a layer",
            Site::Plot => "a plot",
            Site::Leaf => "a widget leaf",
        }
    }
}

/// What a widget's values are checked against: the type of the column of a layer's table, a
/// partition column of a layer, whose type the rules of the tree check, a domain alone, for a
/// widget that reads no table, or the variable that the widget sets, with its initial value.
enum Target<'a> {
    Column(DataType),
    Partition,
    Domain,
    Variable(&'a str, &'a ArrayRef),
}

impl Target<'_> {
    /// The type of the column, when a table gives it.
    fn column(&self) -> Option<&DataType> {
        match self {
            Target::Column(data_type) => Some(data_type),
            _ => None,
        }
    }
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

    /// Checks the widgets that `site` declares at `path`, at most one for each key.
    pub(super) fn widgets(&self, widgets: &[proto::Widget], site: Site, path: &str) -> Result<()> {
        for (index, declared) in widgets.iter().enumerate() {
            let path = format!("{path}.widgets[{index}]");
            if widgets[..index]
                .iter()
                .any(|earlier| earlier.key == declared.key)
            {
                return Err(fail(
                    format!("{path}.key"),
                    format!(
                        "{} declares the key `{}` at most once{}",
                        site.name(),
                        declared.key,
                        declared.default_key_hint()
                    ),
                ));
            }
            self.widget(declared, site, &path)?;
        }
        Ok(())
    }

    /// Checks the widget `declared` of `site` at `path`.
    pub(super) fn widget(&self, declared: &proto::Widget, site: Site, path: &str) -> Result<()> {
        classes(&declared.classes, path)?;
        title(declared.title.as_ref(), &format!("{path}.title"), false)?;
        positive(declared.width, &format!("{path}.width"))?;
        let kind = declared.kind.as_ref().expect(REQUIRED);
        let kind_path = format!("{path}.{}", kind_name(kind));
        if let widget::Kind::Mode(mode) = kind {
            return self.mode_widget(mode, &kind_path);
        }
        let target = declared.target().expect(REQUIRED);
        let target = self.target(target, site, &format!("{kind_path}.target"))?;
        let value_type = match kind {
            widget::Kind::Slider(slider) => {
                let path = &kind_path;
                let domain_type = self.domain(
                    slider.domain.as_ref(),
                    Family::Interval,
                    &target,
                    site,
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
                    &target,
                    site,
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
                    &target,
                    site,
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
                    &target,
                    site,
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
                        let value = self.values.scalar(value, &path)?;
                        same_type(value.data_type(), target.column(), &path)?;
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

    /// Checks the target of a widget of `site` at `path`: its selection is one of the chart's, and
    /// its column is a column of the layer's table or a partition column of the layer, where a
    /// widget of a plot or of a leaf checks its column against no table, or its variable is one of
    /// the chart's.
    fn target(&self, target: &widget_target::Target, site: Site, path: &str) -> Result<Target<'_>> {
        match target {
            widget_target::Target::Selection(target) => {
                let path = format!("{path}.selection");
                self.selection(&target.selection, &format!("{path}.selection"))?;
                let Site::Layer(table, scope) = site else {
                    return Ok(Target::Domain);
                };
                let column = &target.column;
                match table.column_by_name(column) {
                    Some(values) => Ok(Target::Column(
                        dictionary_values(values.data_type()).clone(),
                    )),
                    None if scope.partition.iter().any(|known| known == column) => {
                        Ok(Target::Partition)
                    }
                    None => Err(fail(
                        format!("{path}.column"),
                        format!("the layer's table and its partition have no column `{column}`"),
                    )),
                }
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

    /// Checks a widget's domain of `family` for `target`, in a widget of `site`, and returns the
    /// domain's type, when it is known: the type of its values, or the type of the column for a
    /// data domain, which only a widget of a selection that a layer declares has.
    fn domain(
        &self,
        domain: Option<&proto::WidgetDomain>,
        family: Family,
        target: &Target,
        site: Site,
        path: &str,
    ) -> Result<Option<DataType>> {
        let column = target.column();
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
                (Some(values), None)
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
                (
                    Some(values),
                    Some(("summary", interval, summary.sort.is_some())),
                )
            }
            widget_domain::Domain::Data(data) => {
                let reason = match (target, site) {
                    (Target::Variable(..), _) => Some(
                        "a widget of a variable has no column, so its domain is explicit or a \
                         summary",
                    ),
                    (_, Site::Plot | Site::Leaf) => Some(
                        "a widget of a plot or of a leaf reads no table, so its domain is \
                         explicit or a summary",
                    ),
                    _ => None,
                };
                if let Some(reason) = reason {
                    return Err(fail(format!("{path}.data"), reason));
                }
                let interval = [
                    ("zero", data.zero.is_some()),
                    ("nice", data.nice.is_some()),
                    ("pin", data.pin.is_some()),
                    ("domain_empty", data.domain_empty.is_some()),
                ];
                (None, Some(("data", interval, data.sort.is_some())))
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
        let domain_type = match &values {
            Some(values) => {
                let data_type = dictionary_values(values.data_type()).clone();
                same_type(&data_type, column, path)?;
                Some(data_type)
            }
            None => column.cloned(),
        };
        if let (Family::Interval, Some(data_type)) = (family, &domain_type) {
            if !(data_type.is_numeric() || is_temporal(data_type)) {
                return Err(fail(
                    path,
                    format!("a slider runs over numbers, dates, or timestamps, not {data_type}"),
                ));
            }
        }
        Ok(domain_type)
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

/// Fails for values of `data_type` in a widget over a column of another type.
fn same_type(data_type: &DataType, column: Option<&DataType>, path: &str) -> Result<()> {
    match column {
        Some(column) if dictionary_values(data_type) != column => Err(fail(
            path,
            format!("the widget's values are {data_type}, and its column holds {column}"),
        )),
        _ => Ok(()),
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
