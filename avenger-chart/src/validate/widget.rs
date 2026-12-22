//! The rules of the widgets that plots and leaves declare, each alone: its id, its target, and
//! its options, and the rules of the chart's variables.

use arrow::array::{Array, ArrayRef};

use super::{classes, fail, keyed, positive, title, value_key, Checker, Result, REQUIRED};
use crate::proto::{self, widget};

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

    /// Checks the widget `declared` at `path`.
    pub(super) fn widget(&self, declared: &proto::Widget, path: &str) -> Result<()> {
        if declared.id == "." {
            return Err(fail(
                format!("{path}.id"),
                "The id `.` names the enclosing component",
            ));
        }
        classes(&declared.classes, path)?;
        title(declared.title.as_ref(), &format!("{path}.title"), false)?;
        positive(declared.width, &format!("{path}.width"))?;
        let kind = declared.kind.as_ref().expect(REQUIRED);
        let kind_path = format!("{path}.{}", kind.field_name());
        let widget::Kind::TextInput(input) = kind;
        if let Some(value) = &input.value {
            if !input.variable.is_empty()
                || input.submissions.is_some()
                || input.initial_text.is_some()
                || input.clear_on_submit.is_some()
                || !matches!(
                    proto::TextInputUpdate::try_from(input.update),
                    Ok(proto::TextInputUpdate::Unspecified | proto::TextInputUpdate::Input)
                )
                || value.contains(['\r', '\n'])
            {
                return Err(fail(
                    &kind_path,
                    "a controlled field requires a single-line value without variable or submission bindings",
                ));
            }
            return Ok(());
        }
        let name = declared.variable().expect(REQUIRED);
        let initial = self.variable_initial(name, &format!("{kind_path}.variable"))?;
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
            let value = self.variable_initial(count, &path)?;
            if count == name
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
        Ok(())
    }

    fn variable_initial(&self, name: &str, path: &str) -> Result<&ArrayRef> {
        let variable = self
            .chart
            .message
            .variables
            .iter()
            .find(|v| v.name == name)
            .ok_or_else(|| fail(path, format!("the chart has no variable `{name}`")))?;
        self.values.scalar(variable.initial.as_ref(), path)
    }
}
