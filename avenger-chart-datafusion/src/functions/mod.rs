//! The functions that build avenger charts in a plan: a bound call of a mark, which
//! builds the chart of one layer from the rows of its group, a bound call of a widget, which
//! builds the chart of one widget from a summary of its column over the rows of its group, and a
//! bound call of a composition, which composes the charts of the rows of its group. A planner
//! binds each call to one of them, so they hold their options and take only data columns.
//!
//! Every chart that they build names GoogleSQL's syntaxes for its format patterns,
//! [`FORMAT_SYNTAXES`].

mod bytes;
mod chart;
mod combine;
mod composition;
mod filter;
pub mod intermediate;
mod item;
pub use intermediate::with_intermediates;
mod mark;
mod rows;
mod variable;
mod widget;

pub(crate) use chart::ChartValue;
pub use chart::CHART;
pub use combine::{combine, Combine};
pub use composition::{aggregate_name, CompositionInstance};
pub use filter::simple_filter;
pub use item::{control_children, is_layout_item, item, ITEM_OPTIONS};
pub use mark::MarkInstance;
pub use variable::variable_value;
pub use widget::WidgetInstance;

use avenger_chart::functions::{Arg, FormatSyntaxes};

/// The syntaxes of the format patterns of every chart that the aggregates build: GoogleSQL's
/// `FORMAT` specifiers for numbers and the format elements of `FORMAT_DATE` for dates, which a
/// host reads with the `googlesql` providers of avenger-format-number-googlesql and
/// avenger-format-datetime-googlesql.
pub const FORMAT_SYNTAXES: FormatSyntaxes<'static> = FormatSyntaxes {
    number: "googlesql",
    datetime: "googlesql",
};

/// The argument of the constant `value`, or `None` for `NULL`.
fn arg(value: &datafusion_common::ScalarValue) -> datafusion_common::Result<Option<Arg>> {
    Ok(Arg::from_array(value.to_array_of_size(1)?.as_ref(), 0))
}

/// Omitted options are untyped NULLs. A typed NULL can also appear after
/// folding a supplied expression, and must not silently re-enable CSS.
pub fn composition_option(
    spec: &avenger_chart::functions::Composition,
    name: &str,
    value: &datafusion_common::ScalarValue,
) -> datafusion_common::Result<Option<Arg>> {
    if spec.kind.is_layout()
        && value.is_null()
        && !matches!(value, datafusion_common::ScalarValue::Null)
    {
        return datafusion_common::plan_err!(
            "{}(): `{name}` cannot be NULL. Omit it to use the stylesheet.",
            spec.name
        );
    }
    if spec.kind.is_layout() && !value.is_null() && is_position_option(name) {
        return placement_value(name, value).map(|text| Some(Arg::Str(text)));
    }
    arg(value)
}

/// Physical offsets take CSS syntax or numeric pixels on both containers and items.
pub fn is_edge(name: &str) -> bool {
    matches!(name, "top" | "right" | "bottom" | "left")
}

fn is_position_option(name: &str) -> bool {
    is_edge(name)
        || matches!(
            name,
            "position" | "anchor_name" | "position_anchor" | "position_area"
        )
}

fn placement_value(
    name: &str,
    value: &datafusion_common::ScalarValue,
) -> datafusion_common::Result<String> {
    use datafusion_common::{plan_err, ScalarValue};
    let text = if let Some(Some(text)) = value.try_as_str() {
        text.to_owned()
    } else if is_edge(name) && value.data_type().is_numeric() {
        match value.cast_to(&arrow::datatypes::DataType::Float64)? {
            ScalarValue::Float64(Some(n)) if (n as f32).is_finite() => format!("{n}px"),
            _ => return plan_err!("{name} requires a finite length"),
        }
    } else {
        return plan_err!("invalid value for {name}");
    };
    let property =
        avenger_style::Property::from_name(&name.replace('_', "-")).expect("position property");
    if property.parse_value(&text).is_none() {
        return plan_err!(
            "invalid {name} '{text}', expected {}",
            property.syntax().grammar()
        );
    }
    Ok(text)
}
