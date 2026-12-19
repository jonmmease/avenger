//! The rules of the format that a chart must follow, which a reader checks before it reads one.
//! Each error names the path of the field that breaks a rule, such as
//! `root.plot.cartesian.layers[0].symbol.x.scale`.

mod encoding;
mod selection;
mod shared;
mod tree;
mod widget;

pub use encoding::FitKind;
pub(crate) use encoding::{is_position, scaled, scales_numbers, scales_strings, takes_scale};
pub(crate) use tree::check_guide;
#[cfg(feature = "functions")]
pub(crate) use tree::track_size;

use std::collections::HashSet;

use arrow::{
    array::{Array, ArrayRef, AsArray},
    datatypes::DataType,
    row::{RowConverter, SortField},
};

use crate::{
    codec::FORMAT_VERSION,
    proto,
    walk::{enum_error, VisitEnums, VisitRequired, VisitTables, VisitValues},
    Chart, ChartError,
};

type Result<T> = std::result::Result<T, ChartError>;

/// Why a required field is present in the hand-written checks, which run after the generated
/// checks of the required fields and oneofs.
const REQUIRED: &str = "the generated checks found the required fields";

/// An error at `path`.
fn fail(path: impl Into<String>, reason: impl Into<String>) -> ChartError {
    ChartError::invalid(path, reason)
}

/// Checks `chart` against the rules of the format that each of its messages decides alone.
pub(crate) fn check(chart: &Chart) -> Result<()> {
    let message = &chart.message;
    if message.version != FORMAT_VERSION {
        return Err(ChartError::UnsupportedVersion(message.version));
    }
    if !message.tables.is_empty() || message.values.is_some() {
        return Err(fail(
            "tables",
            "a chart holds its tables and its values decoded, so its message holds neither",
        ));
    }
    if let Some(index) = chart.values.iter().position(|value| value.len() != 1) {
        return Err(fail(
            "values",
            format!(
                "value {index} has {} elements, and each value is one element",
                chart.values[index].len()
            ),
        ));
    }
    required(message)?;
    let root = (message.root.as_ref()).expect("`required` checked the root");
    references(chart, root)?;
    enums(message)?;
    size(message.width, "width")?;
    size(message.height, "height")?;
    for (field, value) in [
        ("padding_top", message.padding_top),
        ("padding_right", message.padding_right),
        ("padding_bottom", message.padding_bottom),
        ("padding_left", message.padding_left),
    ] {
        non_negative(value.map(f64::from), field)?;
    }
    for (index, mode) in message.modes.iter().enumerate() {
        if !mode.group.is_empty() && mode.on {
            return Err(fail(
                format!("modes[{index}].on"),
                "a mode of a group is on when it is the first of its group, so it does not set `on`",
            ));
        }
    }
    let selections = selection::selections(chart);
    let checker = Checker {
        chart,
        values: Values(&chart.values),
        selections,
    };
    checker.variables()?;
    checker.root(root)?;
    checker.initial_clauses()?;
    Ok(())
}

/// Checks a change of a chart, `message`, with the values that its references refer to, which are
/// in range, against the rules of the format that the change decides alone: its required fields
/// and its enums, one element in each value, a list for each domain, the clauses of its
/// selections and the partitions of its plots by the rules of a chart's, and one value for each
/// variable.
pub(crate) fn change(message: &proto::ChartChange, values: &[ArrayRef]) -> Result<()> {
    if let Some(index) = values.iter().position(|value| value.len() != 1) {
        return Err(fail(
            "values",
            format!(
                "value {index} has {} elements, and each value is one element",
                values[index].len()
            ),
        ));
    }
    let mut failure = None;
    message.visit_required("", &mut |path, reason| {
        failure.get_or_insert_with(|| fail(path, reason));
    });
    message.visit_enums("", &mut |path, name, value| {
        if failure.is_none() {
            failure = enum_error(name, value).map(|reason| fail(path, format!("{value} {reason}")));
        }
    });
    if let Some(failure) = failure {
        return Err(failure);
    }
    let values = Values(values);
    for (index, domain) in message.domains.iter().enumerate() {
        let path = format!("domains[{index}]");
        values.list(domain.domain.as_ref(), &format!("{path}.domain"))?;
        let scale = domain.scale.as_ref().expect(REQUIRED);
        if let Some(proto::scale_key::Owner::Plot(plot)) = &scale.owner {
            values.partition(&plot.partition, &format!("{path}.scale.plot"))?;
        }
    }
    for (index, selection) in message.selections.iter().enumerate() {
        for (position, clause) in selection.clauses.iter().enumerate() {
            values.clause(clause, &format!("selections[{index}].clauses[{position}]"))?;
        }
    }
    let mut variables = Vec::with_capacity(message.variables.len());
    for (index, variable) in message.variables.iter().enumerate() {
        let path = format!("variables[{index}].value");
        variables.push((
            variable.name.as_str(),
            values.key(variable.value.as_ref(), &path)?,
        ));
    }
    keyed(
        &variables,
        |(name, _)| *name,
        |a, b| a.1 == b.1,
        "variables",
        "variables",
    )
}

/// Checks a focus, with the values that its references refer to: its required fields and its
/// enums, one element in each value, the partition of its owner by the rules of a chart's, and
/// each grid: a linear, log, pow, symlog, or time scale that holds its type and an explicit domain
/// of two values and nothing else, a range of two finite positions, a finite origin, and a cell
/// that is positive and finite.
pub(crate) fn focus(message: &proto::SelectionFocus, values: &[ArrayRef]) -> Result<()> {
    if let Some(index) = values.iter().position(|value| value.len() != 1) {
        return Err(fail(
            "values",
            format!(
                "value {index} has {} elements, and each value is one element",
                values[index].len()
            ),
        ));
    }
    let mut failure = None;
    message.visit_required("", &mut |path, reason| {
        failure.get_or_insert_with(|| fail(path, reason));
    });
    message.visit_enums("", &mut |path, name, value| {
        if failure.is_none() {
            failure = enum_error(name, value).map(|reason| fail(path, format!("{value} {reason}")));
        }
    });
    if let Some(failure) = failure {
        return Err(failure);
    }
    let Some(focused) = &message.focused else {
        return Ok(());
    };
    let values = Values(values);
    values.partition(&focused.partition, "focused")?;
    for (index, dimension) in focused.dimensions.iter().enumerate() {
        let Some(grid) = &dimension.grid else {
            continue;
        };
        let path = format!("focused.dimensions[{index}].grid");
        let scale = grid.scale.as_ref().expect(REQUIRED);
        use proto::scale::{Domain, Type};
        if !matches!(
            scale.r#type,
            Some(Type::Linear(_) | Type::Log(_) | Type::Pow(_) | Type::Symlog(_) | Type::Time(_))
        ) {
            return Err(fail(
                format!("{path}.scale"),
                "the scale of a grid is a linear, log, pow, symlog, or time scale",
            ));
        }
        let Some(Domain::Explicit(domain)) = &scale.domain else {
            return Err(fail(
                format!("{path}.scale"),
                "the scale of a grid has an explicit domain",
            ));
        };
        let ends = values.list(domain, &format!("{path}.scale.explicit"))?;
        if ends.len() != 2 || ends.null_count() > 0 {
            return Err(fail(
                format!("{path}.scale.explicit"),
                "the domain of a grid is its two ends, which are not null",
            ));
        }
        let bare = proto::Scale {
            r#type: scale.r#type.clone(),
            domain: scale.domain.clone(),
            ..Default::default()
        };
        if *scale != bare {
            return Err(fail(
                format!("{path}.scale"),
                "the scale of a grid holds its type and its domain, and no other field",
            ));
        }
        for (name, value) in [
            ("range_start", grid.range_start),
            ("range_end", grid.range_end),
            ("origin", grid.origin),
        ] {
            if !value.is_finite() {
                return Err(fail(format!("{path}.{name}"), "the position is finite"));
            }
        }
        if !(grid.cell.is_finite() && grid.cell > 0.0) {
            return Err(fail(
                format!("{path}.cell"),
                "a cell is positive and finite",
            ));
        }
    }
    Ok(())
}

/// Checks the rules that span the messages of `chart`, whose messages are each valid.
pub(crate) fn check_shared(chart: &Chart) -> Result<()> {
    let checker = Checker {
        chart,
        values: Values(&chart.values),
        selections: selection::selections(chart),
    };
    checker.shared()
}

/// What the checks of a chart's parts read: the chart, its values, and the names of its
/// selections.
struct Checker<'a> {
    chart: &'a Chart,
    values: Values<'a>,
    selections: HashSet<&'a str>,
}

impl Checker<'_> {
    /// Fails for a name of a selection that the chart does not define.
    fn selection(&self, name: &str, path: &str) -> Result<()> {
        if !self.selections.contains(name) {
            return Err(fail(path, format!("the chart has no selection `{name}`")));
        }
        Ok(())
    }

    /// Checks the modes of a tool at `path`: each names a mode of the chart, once.
    fn tool_modes(&self, modes: &[String], path: &str) -> Result<()> {
        for (index, name) in modes.iter().enumerate() {
            let path = format!("{path}[{index}]");
            if !(self.chart.message.modes.iter()).any(|mode| &mode.name == name) {
                return Err(fail(path, format!("the chart has no mode `{name}`")));
            }
            if modes[..index].contains(name) {
                return Err(fail(path, format!("the tool names the mode `{name}` once")));
            }
        }
        Ok(())
    }

    /// Fails for a pattern of numbers or of dates and datetimes, for values of `data_type`, in a
    /// chart that does not name the syntax of such patterns.
    fn pattern(&self, pattern: &str, data_type: &DataType, path: &str) -> Result<()> {
        if pattern.is_empty() {
            return Ok(());
        }
        let message = &self.chart.message;
        let data_type = dictionary_values(data_type);
        if data_type.is_numeric() && message.number_format_syntax.is_empty() {
            return Err(fail(
                path,
                "a chart with a pattern of numbers names their syntax in `number_format_syntax`",
            ));
        }
        if data_type.is_temporal() && message.datetime_format_syntax.is_empty() {
            return Err(fail(
                path,
                "a chart with a pattern of dates or datetimes names their syntax in \
                 `datetime_format_syntax`",
            ));
        }
        Ok(())
    }
}

/// Fails for a `TableRef` or a `ValueRef` past the end of its list.
fn references(chart: &Chart, root: &proto::Node) -> Result<()> {
    let mut failure = None;
    root.visit_tables(&mut |table| {
        if table.index as usize >= chart.tables.len() && failure.is_none() {
            failure = Some(fail(
                "tables",
                format!(
                    "a layer refers to table {}, and the chart has {} tables",
                    table.index,
                    chart.tables.len()
                ),
            ));
        }
    });
    chart.message.visit_values(&mut |value| {
        if value.index as usize >= chart.values.len() && failure.is_none() {
            failure = Some(fail(
                "values",
                format!(
                    "a field refers to value {}, and the chart has {} values",
                    value.index,
                    chart.values.len()
                ),
            ));
        }
    });
    failure.map_or(Ok(()), Err)
}

/// Fails for the first field or oneof that the options of `annotation.proto` require and that is
/// absent, so the other checks read every required field as present.
fn required(message: &proto::Chart) -> Result<()> {
    let mut failure = None;
    message.visit_required("", &mut |path, reason| {
        failure.get_or_insert_with(|| fail(path, reason));
    });
    failure.map_or(Ok(()), Err)
}

/// Fails for an enum field whose value its enum does not declare.
fn enums(message: &proto::Chart) -> Result<()> {
    let mut failure = None;
    if let Some(root) = &message.root {
        root.visit_enums("root", &mut |path, name, value| {
            if failure.is_none() {
                failure =
                    enum_error(name, value).map(|reason| fail(path, format!("{value} {reason}")));
            }
        });
    }
    for (index, selection) in message.selections.iter().enumerate() {
        selection.visit_enums(&format!("selections[{index}]"), &mut |path, name, value| {
            if failure.is_none() {
                failure =
                    enum_error(name, value).map(|reason| fail(path, format!("{value} {reason}")));
            }
        });
    }
    failure.map_or(Ok(()), Err)
}

/// The values of a chart, by `ValueRef`.
#[derive(Clone, Copy)]
struct Values<'a>(&'a [ArrayRef]);

impl<'a> Values<'a> {
    /// The value that `value` refers to, an array of one element. A field that must refer to a
    /// value and refers to none fails.
    fn scalar<'r>(
        self,
        value: impl Into<Option<&'r proto::ValueRef>>,
        path: &str,
    ) -> Result<&'a ArrayRef> {
        let index = (value.into())
            .ok_or_else(|| fail(path, "the field always refers to a value"))?
            .index;
        // The references are in range, which `references` checked.
        Ok(&self.0[index as usize])
    }

    /// The elements of the list that `value` refers to.
    fn list<'r>(
        self,
        value: impl Into<Option<&'r proto::ValueRef>>,
        path: &str,
    ) -> Result<ArrayRef> {
        let value = self.scalar(value, path)?;
        match value.as_list_opt::<i32>() {
            Some(list) if list.is_valid(0) => Ok(list.value(0)),
            _ => Err(fail(
                path,
                format!(
                    "the field holds a list that is not null, not a value of type {}",
                    value.data_type()
                ),
            )),
        }
    }

    /// The key of the value that `value` refers to: its type and the row of its value, which are
    /// equal exactly when two values are equal.
    fn key(self, value: Option<&proto::ValueRef>, path: &str) -> Result<Vec<u8>> {
        value_key(self.scalar(value, path)?).map_err(|reason| fail(path, reason))
    }

    /// Checks partition values, keyed by column, of a node, a layer, or a clause: one value of each
    /// column.
    fn partition(self, partition: &[proto::PartitionValue], path: &str) -> Result<()> {
        let path = format!("{path}.partition");
        let mut keys = Vec::with_capacity(partition.len());
        for (index, value) in partition.iter().enumerate() {
            let path = format!("{path}[{index}]");
            keys.push((value.column.clone(), self.key(value.value.as_ref(), &path)?));
        }
        keyed(
            &keys,
            |(column, _)| column.clone(),
            |a, b| a.1 == b.1,
            &path,
            "partition values",
        )
    }
}

/// The key of `value`, an array of one element: its type and the row of its value, which are
/// equal exactly when two values are equal.
pub(crate) fn value_key(value: &ArrayRef) -> std::result::Result<Vec<u8>, String> {
    let converter = RowConverter::new(vec![SortField::new(value.data_type().clone())])
        .map_err(|error| error.to_string())?;
    let rows = (converter.convert_columns(std::slice::from_ref(value)))
        .map_err(|error| error.to_string())?;
    let mut key = format!("{}", value.data_type()).into_bytes();
    key.push(0);
    key.extend_from_slice(rows.row(0).as_ref());
    Ok(key)
}

/// Fails for entries of a keyed list that share a key and differ: equal entries with one key count
/// as one, and different ones are a conflict.
fn keyed<T, K: PartialEq + std::fmt::Debug>(
    items: &[T],
    key: impl Fn(&T) -> K,
    equal: impl Fn(&T, &T) -> bool,
    path: &str,
    what: &str,
) -> Result<()> {
    for (index, item) in items.iter().enumerate() {
        for earlier in &items[..index] {
            if key(earlier) == key(item) && !equal(earlier, item) {
                return Err(fail(
                    path,
                    format!(
                        "two {what} with the key {:?} differ, which is a conflict",
                        key(item)
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Fails for a size that is set and is not more than 0 and finite.
fn size(value: Option<f32>, path: &str) -> Result<()> {
    if value.is_some_and(|value| !(value.is_finite() && value > 0.0)) {
        return Err(fail(path, "a size is more than 0 and finite"));
    }
    Ok(())
}

/// Fails for a value that is set and is not at least 0 and finite.
fn non_negative(value: Option<f64>, path: &str) -> Result<()> {
    if value.is_some_and(|value| !(value.is_finite() && value >= 0.0)) {
        return Err(fail(path, "the value is at least 0 and finite"));
    }
    Ok(())
}

/// Fails for a value that is set and is not more than 0 and finite.
fn positive(value: Option<f64>, path: &str) -> Result<()> {
    if value.is_some_and(|value| !(value.is_finite() && value > 0.0)) {
        return Err(fail(path, "the value is more than 0 and finite"));
    }
    Ok(())
}

/// Fails for a value that is set and is not from `low` to `high`.
fn within(value: Option<f64>, low: f64, high: f64, path: &str) -> Result<()> {
    if value.is_some_and(|value| !(low..=high).contains(&value)) {
        return Err(fail(path, format!("the value is from {low} to {high}")));
    }
    Ok(())
}

/// Fails for an empty name.
fn named(name: &str, path: &str, what: &str) -> Result<()> {
    if name.is_empty() {
        return Err(fail(path, format!("{what} is not empty")));
    }
    Ok(())
}

pub(crate) fn dictionary_values(data_type: &DataType) -> &DataType {
    match data_type {
        DataType::Dictionary(_, values) => values,
        other => other,
    }
}

fn is_string(data_type: &DataType) -> bool {
    matches!(
        dictionary_values(data_type),
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
    )
}

/// Checks a title at `path`. The title of a node, a plot, a concat, or a wrap, has a text and
/// always shows. The title of another part, such as an axis, has none of the fields that place the
/// title of a node and give its subtitle.
fn title(title: Option<&proto::Title>, path: &str, node: bool) -> Result<()> {
    let Some(title) = title else { return Ok(()) };
    if node {
        if title.text.is_empty() {
            return Err(fail(
                format!("{path}.text"),
                "the title of a plot, a concat, or a wrap has a text",
            ));
        }
        if title.display.is_some() {
            return Err(fail(
                format!("{path}.display"),
                "the title of a plot, a concat, or a wrap always shows, so a node without a title \
                 has none",
            ));
        }
    } else {
        let fields = [
            ("orient", title.orient != 0),
            ("text_align", title.text_align != 0),
            ("subtitle", title.subtitle.is_some()),
        ];
        if let Some((field, _)) = fields.iter().find(|(_, set)| *set) {
            return Err(fail(
                format!("{path}.{field}"),
                "only the title of a plot, a concat, or a wrap has a side, an alignment, or a subtitle",
            ));
        }
    }
    Ok(())
}

/// Checks the settings of labels at `path` that only the labels of some guides take: each that is
/// set is one of `takes`, the settings that the labels of `what` take, and the labels take at most
/// one of `angle` and `text_orient`, which both turn them.
fn label_settings(
    labels: Option<&proto::Labels>,
    path: &str,
    what: &str,
    takes: &[&str],
) -> Result<()> {
    let Some(labels) = labels else { return Ok(()) };
    let settings = [
        ("angle", labels.angle.is_some()),
        ("text_orient", labels.text_orient != 0),
        ("text_align", labels.text_align != 0),
        ("vertical_align", labels.vertical_align != 0),
        ("margin", labels.margin.is_some()),
        ("frame", labels.frame != 0),
        ("sides", labels.sides.is_some()),
    ];
    let invalid = settings
        .iter()
        .find(|(setting, set)| *set && !takes.contains(setting));
    if let Some((setting, _)) = invalid {
        return Err(fail(
            format!("{path}.{setting}"),
            format!("the labels of {what} take no `{setting}`"),
        ));
    }
    if labels.angle.is_some() && labels.text_orient != 0 {
        return Err(fail(
            format!("{path}.text_orient"),
            "`angle` and `text_orient` both turn the labels, so the labels take one of them",
        ));
    }
    Ok(())
}

/// Checks labels at `path` that always show, such as the labels of a facet: `display` is invalid.
fn shown_labels(labels: Option<&proto::Labels>, path: &str, what: &str) -> Result<()> {
    if labels.is_some_and(|labels| labels.display.is_some()) {
        return Err(fail(
            format!("{path}.display"),
            format!("{what} always shows its labels, so `display` is invalid on them"),
        ));
    }
    Ok(())
}

/// Why `role` is not a role: a role holds no whitespace and no dot, which separates the roles of
/// a path. An empty role is no role.
pub(crate) fn role_error(role: &str) -> Option<&'static str> {
    (role.chars().any(|c| c.is_whitespace() || c == '.'))
        .then_some("a role holds no whitespace and no dot")
}

/// Checks the role of a node or a layer at `path`.
fn role(role: &str, path: &str) -> Result<()> {
    match role_error(role) {
        Some(reason) => Err(fail(format!("{path}.role"), reason)),
        None => Ok(()),
    }
}

/// Checks the roles that overlays moved to a layer at `path`: each is a role, not empty.
fn overlay_roles(roles: &[String], path: &str) -> Result<()> {
    for (index, role) in roles.iter().enumerate() {
        let reason = match role.is_empty() {
            true => Some("a role that an overlay moved to a layer is not empty"),
            false => role_error(role),
        };
        if let Some(reason) = reason {
            return Err(fail(format!("{path}.overlay_roles[{index}]"), reason));
        }
    }
    Ok(())
}

/// A local instance ID is a single token. Dots separate nested instances.
pub fn valid_scope_id(id: &str) -> bool {
    valid_class(id) && !id.contains('.')
}

/// Check the identity and class tokens of each layer or view scope.
fn scopes(scopes: &[proto::Scope], path: &str) -> Result<()> {
    for (index, scope) in scopes.iter().enumerate() {
        if scope.activation_keys.iter().enumerate().any(|(i, k)| {
            !scope.focusable()
                || !crate::events::activation_key(k)
                || scope.activation_keys[..i].contains(k)
        }) {
            return Err(fail(path, "invalid activation keys on scope"));
        }
        if proto::Focus::try_from(scope.focus).is_err() {
            return Err(fail(path, "unknown scope focus policy"));
        }
        if !valid_scope_id(&scope.id) {
            return Err(fail(
                format!("{path}.scopes[{index}].id"),
                "a scope id is not empty and holds no whitespace and no dot",
            ));
        }
        if scope.module.as_deref().is_some_and(|m| m.trim().is_empty()) {
            return Err(fail(
                format!("{path}.scopes[{index}].module"),
                "a defining module needs a name",
            ));
        }
        if !scope.classes.is_empty() {
            classes(&scope.classes, &format!("{path}.scopes[{index}]"))?;
        }
    }
    Ok(())
}

/// A CSS class on a chart is a single nonempty token.
pub fn valid_class(class: &str) -> bool {
    !class.is_empty() && !class.chars().any(char::is_whitespace)
}

/// Checks the class names of a node, which stylesheets select: each is not empty and holds no
/// whitespace.
fn classes(classes: &[String], path: &str) -> Result<()> {
    for (index, class) in classes.iter().enumerate() {
        if !valid_class(class) {
            return Err(fail(
                format!("{path}.classes[{index}]"),
                "a class is not empty and holds no whitespace",
            ));
        }
    }
    Ok(())
}
