//! The generation of `widget_functions.rs`, behind the `functions` feature: the table of the widget
//! functions, one for each kind of widget that writes a target, with the options of each and the
//! function that applies one of them.
//!
//! A widget function takes a variable and an optional column. These are not
//! options, and then its options by name, each a parameter of the parameter model:
//!
//! - the domain and the fit options of a scale, `domain`, `zero`, `nice`, `pin`, `domain_empty`,
//!   and `sort`, which are parameters of `Scale`, so they take the values and the constructors
//!   that they take in a scale, and which the function moves into the domain of its widget. A
//!   slider and a range slider take the fit options of an interval, a radio group and a check box
//!   list the fit option of items, and a check box none
//! - the options of its kind, the parameters of the kind's message other than its target and its
//!   domain
//! - the options of every widget, the parameters of `Widget`

use std::fmt::Write;

use super::{model::Model, PACKAGE};

/// Where an option of a widget function comes from.
#[derive(Clone, Copy)]
enum Source {
    /// A parameter of `Scale`, with its documentation in a widget.
    Scale(&'static str, &'static str),
    /// A parameter of the message of the function's kind, with its documentation in a widget
    /// function, or `None` for the comment of its field.
    Kind(&'static str, Option<&'static str>),
    /// A parameter of `Widget`, with its documentation as for a parameter of a kind.
    Widget(&'static str, Option<&'static str>),
}

/// A widget function: its name, the variant of its kind, the message of its kind, its
/// documentation, and the options of its domain and of its kind, in their order, which the
/// options of every widget function follow.
struct Spec {
    name: &'static str,
    kind: &'static str,
    message: &'static str,
    doc: &'static str,
    options: &'static [Source],
}

const DOMAIN_INTERVAL: Source = Source::Scale(
    "domain",
    "The domain: a list of its two ends, in ascending order, which is an explicit domain, or \
     `domain(summary => ...)`, a list of values that the widget fits its domain to. When unset, \
     the widget fits its domain to the least and the greatest value of its column in the rows \
     of its group. An explicit domain takes no fit option. A widget of a variable takes a column \
     or a domain, and not both.",
);

const DOMAIN_ITEMS: Source = Source::Scale(
    "domain",
    "The domain: a list of its items, in their order, which is an explicit domain, or \
     `domain(summary => ...)`, a list of values whose distinct values are the items. When \
     unset, the items are the distinct values of the widget's column in the rows of its group. \
     An explicit domain takes no fit option. A widget of a variable takes a column or a domain, \
     and not both.",
);

const ZERO: Source = Source::Scale(
    "zero",
    "Whether the fitted domain contains zero. When unset, it does not.",
);

const NICE: Source = Source::Scale(
    "nice",
    "Whether the fitted domain has nice ends, which are round values, or the count of the values \
     that the ends round to, as for the `nice` of a scale. When unset, the ends are the least \
     and the greatest value.",
);

const PIN: Source = Source::Scale(
    "pin",
    "A value that the fitted domain holds exactly at its low end, its middle, or its high end, \
     as `pin(0, position => 'low')`, as for the `pin` of a scale. When unset, the fit finds both \
     ends.",
);

const DOMAIN_EMPTY: Source = Source::Scale(
    "domain_empty",
    "The domain when the widget's column has no values, as a list of its two ends.",
);

const SORT: Source = Source::Scale(
    "sort",
    "The order of the fitted items: `ascending` or `descending`, or a list of items that \
     come first, in its order, before the others, as for the `sort` of a scale. When unset, the \
     items are ascending.",
);

const STEP: Source = Source::Kind(
    "step",
    Some(
        "The step between the values of a thumb, more than 0: a number for a domain of numbers, \
         and for a domain of dates or timestamps, a duration, or an interval of days and \
         smaller units. Without a step the thumb moves continuously.",
    ),
);

const CLEAR_LABEL: Source = Source::Kind(
    "clear_label",
    Some(
        "The label of an item before the others that clears the widget, such as `All regions`, \
         as Typst markup. Choosing it sets the variable to null.",
    ),
);

/// The options of every widget function, which follow the options of its domain and its kind.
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

const SPECS: [Spec; 6] = [
    Spec {
        name: "slider",
        kind: "Slider",
        message: "SliderWidget",
        doc: "A slider over numbers, dates or timestamps. A NULL variable displays the minimum until the first edit.",
        options: &[
            DOMAIN_INTERVAL,
            ZERO,
            NICE,
            PIN,
            DOMAIN_EMPTY,
            STEP,
            Source::Kind("readout", None),
        ],
    },
    Spec {
        name: "range_slider",
        kind: "RangeSlider",
        message: "RangeSliderWidget",
        doc: "A slider that writes both endpoints as a struct with low and high fields. A NULL variable displays the full extent.",
        options: &[
            DOMAIN_INTERVAL,
            ZERO,
            NICE,
            PIN,
            DOMAIN_EMPTY,
            STEP,
            Source::Kind("readout", None),
        ],
    },
    Spec {
        name: "radio",
        kind: "Radio",
        message: "RadioWidget",
        doc: "A radio group sets its variable to the chosen item or NULL when cleared.",
        options: &[
            DOMAIN_ITEMS,
            SORT,
            Source::Kind("labels", None),
            CLEAR_LABEL,
        ],
    },
    Spec {
        name: "checkboxes",
        kind: "Checkboxes",
        message: "CheckboxesWidget",
        doc: "A list of checkboxes that writes the checked items in domain order. NULL starts with none checked.",
        options: &[DOMAIN_ITEMS, SORT, Source::Kind("labels", None)],
    },
    Spec {
        name: "checkbox",
        kind: "Checkbox",
        message: "CheckboxWidget",
        doc: "A checkbox sets a BOOL variable. NULL starts unchecked.",
        options: &[],
    },
    Spec {
        name: "text_input",
        kind: "TextInput",
        message: "TextInputWidget",
        doc: "A single-line STRING editor. Publish each edit by default or choose `update => 'submit'` to publish on Enter. Escape restores the initial draft or the last submitted value in submit mode.",
        options: &[Source::Kind("placeholder", None), Source::Kind("update", None), Source::Kind("clear_on_submit", None), Source::Kind("initial_text", None), Source::Kind("autofocus", None)],
    },
];

/// The documentation of `id`.
const ID_DOC: &str = "The widget ID identifies the control in its chart and stylesheet. Copies in a facet share one ID.";
/// The code of `widget_functions.rs`: for each widget function, its options and the function that
/// applies one of them, and `WIDGETS`, a `WidgetFunction` for each.
pub(super) fn widget_functions(model: &Model) -> Result<String, String> {
    let message = |name: &str| {
        let full = format!("{PACKAGE}.{name}");
        model.message(&full).ok_or(format!("`{name}` has a model"))
    };
    let scale = message("Scale")?;
    let widget = message("Widget")?;
    let mut code = String::new();
    for spec in &SPECS {
        let kind = message(spec.message)?;
        let mut items = Vec::new();
        let mut arms = Vec::new();
        for (index, source) in spec.options.iter().chain(&COMMON).enumerate() {
            let (owner, target, name, renamed, doc) = match source {
                Source::Scale(name, doc) => (scale, "scale", *name, *name, Some(*doc)),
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
                    "        {index} => {{\n            let super::widget::KindBuilder::{}(kind) = &mut options.kind else {{\n                unreachable!(\"the kind of its function\")\n            }};\n            *kind = {apply}(std::mem::take(kind), {param}, arg)?;\n        }}",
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
