//! The generation of `widget_functions.rs`, behind the `functions` feature: the table of the widget
//! functions, with the options of each and the function that applies one of them.
//!
//! A widget function takes a variable (or controlled value) and then its options by name, each a
//! parameter of the parameter model:
//!
//! - the options of its kind, the parameters of the kind's message other than its target
//! - the options of every widget, the parameters of `Widget`

use std::fmt::Write;

use super::{model::Model, PACKAGE};

/// Where an option of a widget function comes from.
#[derive(Clone, Copy)]
enum Source {
    /// A parameter of the message of the function's kind, with its documentation in a widget
    /// function, or `None` for the comment of its field.
    Kind(&'static str, Option<&'static str>),
    /// A parameter of `Widget`, with its documentation as for a parameter of a kind.
    Widget(&'static str, Option<&'static str>),
}

/// A widget function: its name, the variant of its kind, the message of its kind, its
/// documentation, and the options of its kind, in their order, which the options of every widget
/// function follow.
struct Spec {
    name: &'static str,
    kind: &'static str,
    message: &'static str,
    doc: &'static str,
    options: &'static [Source],
}

/// The options of every widget function, which follow the options of its kind.
const COMMON: [Source; 5] = [
    Source::Widget("id", Some(ID_DOC)),
    Source::Widget(
        "title",
        Some("The title defaults to the name of the variable."),
    ),
    Source::Widget("width", None),
    Source::Widget("orient", None),
    Source::Widget("classes", None),
];

/// The note of each function on where its chart draws.
const PLACES: &str = "The chart of the call is the widget alone, which a concat places in a cell \
     of its own and a layer moves into the guide area of its plot.";

const SPECS: [Spec; 1] = [Spec {
    name: "text_input",
    kind: "TextInput",
    message: "TextInputWidget",
    doc: "A single-line STRING editor. Publish each edit by default or choose `update => 'submit'` to publish on Enter. Escape restores the initial draft or the last submitted value in submit mode.",
    options: &[
        Source::Kind("placeholder", None),
        Source::Kind("update", None),
        Source::Kind("clear_on_submit", None),
        Source::Kind("initial_text", None),
        Source::Kind("autofocus", None),
    ],
}];

/// The documentation of `id`.
const ID_DOC: &str = "The widget ID identifies the control in its chart and stylesheet. Copies in a facet share one ID.";
/// The code of `widget_functions.rs`: for each widget function, its options and the function that
/// applies one of them, and `WIDGETS`, a `WidgetFunction` for each.
pub(super) fn widget_functions(model: &Model) -> Result<String, String> {
    let message = |name: &str| {
        let full = format!("{PACKAGE}.{name}");
        model.message(&full).ok_or(format!("`{name}` has a model"))
    };
    let widget = message("Widget")?;
    let mut code = String::new();
    for spec in &SPECS {
        let kind = message(spec.message)?;
        let mut items = Vec::new();
        let mut arms = Vec::new();
        for (index, source) in spec.options.iter().chain(&COMMON).enumerate() {
            let (owner, target, name, renamed, doc) = match source {
                Source::Kind(name, doc) => (kind, "kind", *name, *name, *doc),
                Source::Widget(name, doc) => (widget, "widget", *name, *name, *doc),
            };
            let param = (owner.params.iter())
                .position(|param| param.name == name)
                .ok_or(format!("`{}` has no parameter `{name}`", owner.name))?;
            if owner.params[param].exclusive.is_some() || owner.params[param].required {
                return Err(format!(
                    "the option `{name}` of `{}` is required or a member of a oneof whose \
                     members are parameters, which a widget function does not check",
                    owner.name
                ));
            }
            let params = format!("PARAMS_{}", owner.function.to_uppercase());
            let doc = match doc {
                Some(doc) => format!("{:?}", doc.split_whitespace().collect::<Vec<_>>().join(" ")),
                None => format!("{params}[{param}].doc"),
            };
            items.push(format!(
                "Param {{ name: {renamed:?}, doc: {doc}, required: false, accepts: \
                 {params}[{param}].accepts, constructor: {params}[{param}].constructor, \
                 positional: false }}"
            ));
            let apply = format!("apply_{}", owner.function);
            arms.push(match target {
                "kind" => format!(
                    "        {index} => {{\n            let super::widget::KindBuilder::{}(kind) = &mut options.kind;\n            *kind = {apply}(std::mem::take(kind), {param}, arg)?;\n        }}",
                    spec.kind
                ),
                target => format!(
                    "        {index} => options.{target} = {apply}(std::mem::take(&mut options.{target}), {param}, arg)?,"
                ),
            });
        }
        let upper = spec.name.to_uppercase();
        writeln!(
            code,
            "pub(crate) const PARAMS_FUNCTION_{upper}: &[Param] = &[\n    {},\n];\n",
            items.join(",\n    ")
        )
        .unwrap();
        writeln!(
            code,
            "pub(crate) fn apply_function_{}(options: &mut super::widget::Options, index: usize, arg: &Arg) -> Result<(), ArgError> {{\n    match index {{\n{}\n        _ => unreachable!(\"an option of a widget function\"),\n    }}\n    Ok(())\n}}\n",
            spec.name,
            arms.join("\n")
        )
        .unwrap();
    }
    code.push_str("pub(crate) static WIDGETS: &[WidgetFunction] = &[\n");
    for spec in &SPECS {
        let doc = format!("{} {PLACES}", spec.doc);
        let doc = doc.split_whitespace().collect::<Vec<_>>().join(" ");
        writeln!(
            code,
            "    WidgetFunction {{ name: {:?}, kind: WidgetKind::{}, doc: {doc:?}, params: PARAMS_FUNCTION_{}, apply: apply_function_{} }},",
            spec.name,
            spec.kind,
            spec.name.to_uppercase(),
            spec.name
        )
        .unwrap();
    }
    code.push_str("];\n");
    Ok(code)
}
