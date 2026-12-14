//! The declarations of the chart functions in a plan that travels, such as to a page: the call of
//! a mark, a widget, or a composition that holds a variable that no run bound stays a declaration,
//! as [`unbound`](super::unbound) tells, with the constructors, the channel functions, and the
//! markers of its arguments, and the reader of the plan binds the call once a run binds the
//! variable. Each travels as its name and the kind of its function, and a constructor with the
//! name that its call writes, so a reader that knows the functions of avenger-chart builds the
//! function that the planner built. avenger-sql's host, [`bake::host`](crate::bake::host), calls
//! these for its functions.

use std::{any::Any, sync::Arc};

use avenger_chart::functions::{channel_function, compositions, constructor, mark, widget, Kind};
use datafusion::{
    common::{exec_datafusion_err, Result},
    logical_expr::{AggregateUDF, ScalarUDF},
};

use super::{
    composition::{aggregate_name, CompositionDeclaration},
    constructor::ConstructorFunction,
    declaration::MarkDeclaration,
    kind::{ChannelUdf, KindFunction, RestyleFunction},
    widget::WidgetDeclaration,
};

/// The kinds of the functions, the first byte of the bytes of each.
const MARK: u8 = 1;
const WIDGET: u8 = 2;
const COMPOSITION: u8 = 3;
const CONSTRUCTOR: u8 = 4;
const CHANNEL: u8 = 5;
const KIND: u8 = 6;
const RESTYLE: u8 = 7;

fn unknown(what: &str, name: &str) -> datafusion::common::DataFusionError {
    exec_datafusion_err!(
        "the bytes of a chart function of avenger-sql: {what} `{name}`, which this build does \
         not know"
    )
}

/// The bytes of `udaf`, when it is the declaration of a mark, a widget, or a composition.
pub(crate) fn encode_udaf(udaf: &AggregateUDF) -> Option<Result<Vec<u8>>> {
    let inner = udaf.inner().as_ref() as &dyn Any;
    let kind = if inner.is::<MarkDeclaration>() {
        MARK
    } else if inner.is::<WidgetDeclaration>() {
        WIDGET
    } else if inner.is::<CompositionDeclaration>() {
        COMPOSITION
    } else {
        return None;
    };
    Some(Ok(vec![kind]))
}

/// The declaration named `name` of the kind that `bytes` hold, when they are those of a
/// declaration of a mark, a widget, or a composition.
pub(crate) fn decode_udaf(name: &str, bytes: &[u8]) -> Option<Result<Arc<AggregateUDF>>> {
    let decoded = match bytes {
        [MARK] => mark(name)
            .map(|spec| AggregateUDF::new_from_impl(MarkDeclaration::new(spec)))
            .ok_or_else(|| unknown("the mark", name)),
        [WIDGET] => widget(name)
            .map(|spec| AggregateUDF::new_from_impl(WidgetDeclaration::new(spec)))
            .ok_or_else(|| unknown("the widget", name)),
        [COMPOSITION] => (compositions().iter())
            .find(|spec| spec.kind.has_aggregate() && aggregate_name(spec) == name)
            .map(|spec| AggregateUDF::new_from_impl(CompositionDeclaration::new(spec)))
            .ok_or_else(|| unknown("the composition", name)),
        _ => return None,
    };
    Some(decoded.map(Arc::new))
}

/// The bytes of `udf`, when it is a constructor, a channel function, `datum`, `value`, or the
/// restyle of a channel.
pub(crate) fn encode_udf(udf: &ScalarUDF) -> Option<Result<Vec<u8>>> {
    let inner = udf.inner().as_ref() as &dyn Any;
    if let Some(constructor) = inner.downcast_ref::<ConstructorFunction>() {
        let mut bytes = vec![CONSTRUCTOR];
        bytes.extend(constructor.written().as_bytes());
        return Some(Ok(bytes));
    }
    let kind = if inner.is::<ChannelUdf>() {
        CHANNEL
    } else if inner.is::<KindFunction>() {
        KIND
    } else if inner.is::<RestyleFunction>() {
        RESTYLE
    } else {
        return None;
    };
    Some(Ok(vec![kind]))
}

/// The function named `name` of the kind that `bytes` hold, when they are those of a
/// constructor, a channel function, `datum`, `value`, or the restyle of a channel.
pub(crate) fn decode_udf(name: &str, bytes: &[u8]) -> Option<Result<Arc<ScalarUDF>>> {
    let decoded = match bytes {
        [CONSTRUCTOR, written @ ..] => (|| {
            let spec = constructor(name).ok_or_else(|| unknown("the constructor", name))?;
            let written = std::str::from_utf8(written).map_err(|error| {
                exec_datafusion_err!("the name of a constructor's call: {error}")
            })?;
            Ok(ScalarUDF::new_from_impl(ConstructorFunction::new(
                spec, written,
            )))
        })(),
        [CHANNEL] => channel_function(name)
            .map(|function| ScalarUDF::new_from_impl(ChannelUdf::new(function)))
            .ok_or_else(|| unknown("the channel function", name)),
        [KIND] => Kind::of(name)
            .map(|kind| ScalarUDF::new_from_impl(KindFunction::new(kind)))
            .ok_or_else(|| unknown("the marker", name)),
        [RESTYLE] => Ok(ScalarUDF::new_from_impl(RestyleFunction::new())),
        _ => return None,
    };
    Some(decoded.map(Arc::new))
}

#[cfg(test)]
mod tests {
    use avenger_chart::functions::{channel_functions, constructors, marks, widgets};

    use super::*;

    /// Each declaration of a mark, a widget, and a composition decodes from its name and its
    /// bytes into a declaration of the same function, and another aggregate has no bytes here.
    #[test]
    fn each_declaration_decodes_from_its_bytes() {
        let mut declarations: Vec<AggregateUDF> = Vec::new();
        for spec in marks() {
            declarations.push(AggregateUDF::new_from_impl(MarkDeclaration::new(spec)));
        }
        for spec in widgets() {
            declarations.push(AggregateUDF::new_from_impl(WidgetDeclaration::new(spec)));
        }
        for spec in compositions()
            .iter()
            .filter(|spec| spec.kind.has_aggregate())
        {
            declarations.push(AggregateUDF::new_from_impl(CompositionDeclaration::new(
                spec,
            )));
        }
        assert!(declarations.len() > 10);
        for declaration in declarations {
            let bytes = encode_udaf(&declaration).unwrap().unwrap();
            let decoded = decode_udaf(declaration.name(), &bytes).unwrap().unwrap();
            assert_eq!(decoded.as_ref(), &declaration, "{}", declaration.name());
        }
        assert!(decode_udaf("mark_bar", &[]).is_none());
        assert!(decode_udaf("no_such_mark", &[MARK]).unwrap().is_err());
    }

    /// Each constructor, with the name that its call writes, each channel function, `datum`,
    /// `value`, and the restyle of a channel decode from their names and their bytes.
    #[test]
    fn each_function_of_an_argument_decodes_from_its_bytes() {
        let mut functions: Vec<ScalarUDF> = Vec::new();
        for spec in constructors() {
            functions.push(ScalarUDF::new_from_impl(ConstructorFunction::new(
                spec, "written",
            )));
        }
        for function in channel_functions() {
            functions.push(ScalarUDF::new_from_impl(ChannelUdf::new(function)));
        }
        for kind in [Kind::Scaled, Kind::Direct] {
            functions.push(ScalarUDF::new_from_impl(KindFunction::new(kind)));
        }
        functions.push(ScalarUDF::new_from_impl(RestyleFunction::new()));
        assert!(functions.len() > 10);
        for function in functions {
            let bytes = encode_udf(&function).unwrap().unwrap();
            let decoded = decode_udf(function.name(), &bytes).unwrap().unwrap();
            assert_eq!(decoded.as_ref(), &function, "{}", function.name());
            let inner = decoded.inner().as_ref() as &dyn Any;
            if let Some(constructor) = inner.downcast_ref::<ConstructorFunction>() {
                assert_eq!(constructor.written(), "written");
            }
        }
        assert!(decode_udf("restyle", &[]).is_none());
    }
}
