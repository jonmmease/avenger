//! Widget functions edit variables or render controlled text fields. The host binds each
//! variable's name and initial value, which supplies the type even when the value is null.

use arrow::{array::ArrayRef, datatypes::DataType};
use prost::{bytes::Bytes, Message};

use super::{generated, Arg, ArgError, FormatSyntaxes, Param};
use crate::{
    builder::{from_fragment, to_fragment, Builder, Value},
    proto::{self, widget},
    Chart, ChartError,
};

/// The kind of a widget function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WidgetKind {
    TextInput,
}

impl WidgetKind {
    /// The type of the value that a widget of the kind sets its variable to.
    pub fn value_type(self, domain: &DataType) -> DataType {
        match self {
            Self::TextInput => domain.clone(),
        }
    }

    /// The type of the variable that a widget of the kind binds, or `None` for an invalid type.
    pub fn domain_type(self, variable: &DataType) -> Option<DataType> {
        match (self, variable) {
            (Self::TextInput, DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8) => {
                Some(variable.clone())
            }
            _ => None,
        }
    }
}

/// A widget function: its name, its kind, its documentation, and its options, which a call gives
/// by name after its target.
pub struct WidgetFunction {
    pub name: &'static str,
    pub kind: WidgetKind,
    pub doc: &'static str,
    pub params: &'static [Param],
    pub(crate) apply: fn(&mut Options, usize, &Arg) -> Result<(), ArgError>,
}

impl std::fmt::Debug for WidgetFunction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WidgetFunction")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The built-in widget functions, including their arguments and output bindings.
pub fn widgets() -> &'static [WidgetFunction] {
    generated::WIDGETS
}

/// The widget function `name`.
pub fn widget(name: &str) -> Option<&'static WidgetFunction> {
    widgets().iter().find(|widget| widget.name == name)
}

/// The builder of the message of a widget's kind, which takes the options of the kind.
pub(crate) enum KindBuilder {
    TextInput(Builder<proto::TextInputWidget>),
}

/// The options of a call, as the generated functions apply them: the options of every widget and
/// the options of its kind.
pub(crate) struct Options {
    pub(crate) widget: Builder<proto::Widget>,
    pub(crate) kind: KindBuilder,
}

/// The target of a call: what the widget writes and its initial value.
struct Target {
    variable: String,
    initial: ArrayRef,
    column: bool,
    data_type: Option<DataType>,
}

/// A named OUT argument. Its initial value also determines its SQL type.
#[derive(Debug)]
pub struct WidgetOutput {
    pub name: &'static str,
    pub doc: &'static str,
    pub initial: fn() -> ArrayRef,
}

impl WidgetFunction {
    /// Optional outputs follow the primary target in declaration order.
    pub fn outputs(&self) -> &'static [WidgetOutput] {
        match self.kind {
            WidgetKind::TextInput => &[WidgetOutput {
                name: "submissions",
                doc: "An OUT INT64 variable without DEFAULT. Starts at zero and increments on each Enter, even for identical or empty text.",
                initial: || std::sync::Arc::new(arrow::array::Int64Array::from(vec![0])),
            }],
        }
    }

    pub fn options_start(&self) -> usize {
        1 + self.outputs().len()
    }

    /// A call of the widget function, without arguments.
    pub fn call(&'static self) -> WidgetCall {
        let kind = match self.kind {
            WidgetKind::TextInput => KindBuilder::TextInput(Builder::default()),
        };
        WidgetCall {
            function: self,
            options: Options {
                widget: Builder::default(),
                kind,
            },
            outputs: Vec::new(),
            target: None,
        }
    }
}

/// A call of a widget function, which takes its target and its options. Each step fails with the
/// first error of its arguments.
pub struct WidgetCall {
    function: &'static WidgetFunction,
    options: Options,
    outputs: Vec<Bytes>,
    target: Option<Target>,
}

impl WidgetCall {
    /// Bind a supplied output to a variable with its current value.
    pub fn output(&mut self, role: &str, name: &str, initial: ArrayRef) -> Result<(), ArgError> {
        match (&mut self.options.kind, role) {
            (KindBuilder::TextInput(input), "submissions")
                if input.message.submissions.is_none() =>
            {
                input.message.submissions = Some(name.to_owned());
            }
            _ => return Err(ArgError::widget(format!("invalid output `{role}`"))),
        }
        let variable = proto::Variable::new(name, Value::scalar(initial));
        self.outputs.push(
            to_fragment(variable)
                .map_err(ArgError::invalid)?
                .encode_to_vec()
                .into(),
        );
        Ok(())
    }

    /// Sets the target of the call to the variable `variable`, which the widget sets. `initial`
    /// is the value of the variable when the call runs, in the type of the variable, which the
    /// chart declares as the first value of the variable.
    pub fn variable(&mut self, variable: &str, initial: ArrayRef, column: bool) {
        self.target = Some(Target {
            data_type: self.function.kind.domain_type(initial.data_type()),
            variable: variable.to_string(),
            initial,
            column,
        });
    }

    /// Sets the options of the call from `args`, in the order of the function's options.
    pub fn options(&mut self, args: &[Option<Arg>]) -> Result<(), ArgError> {
        let params = self.function.params;
        if args.len() > params.len() {
            return Err(ArgError::arity(params.len(), args.len()));
        }
        for (index, (param, arg)) in params.iter().zip(args).enumerate() {
            if let Some(arg) = arg {
                (self.function.apply)(&mut self.options, index, arg)
                    .map_err(|error| error.within(param.name))?;
            }
        }
        Ok(())
    }

    /// Finish an editor whose value comes from the query. There is no variable
    /// to initialize, but its ordinary display options apply.
    pub fn controlled(self, value: String, syntaxes: FormatSyntaxes) -> Result<Chart, ChartError> {
        if self.target.is_some() || !self.outputs.is_empty() {
            return Err(ChartError::invalid(
                "",
                "a controlled field cannot bind variables",
            ));
        }
        let mut builder = self.options.widget;
        let KindBuilder::TextInput(input) = self.options.kind;
        let mut input = builder.parts.embed("text_input", input);
        input.value = Some(value);
        builder.message.kind = Some(widget::Kind::TextInput(input));
        syntaxes.builder(proto::WidgetNode::new(builder)).build()
    }

    /// Validate the variable and build a template for this call.
    pub fn bind(self, syntaxes: FormatSyntaxes) -> Result<WidgetTemplate, ArgError> {
        let name = self.function.name;
        let fail = |message: String| Err(ArgError::widget(message));
        let Some(target) = self.target else {
            return fail(format!("{name}() takes a variable as its target"));
        };
        let Options {
            widget: mut builder,
            kind: kind_builder,
        } = self.options;
        let Target {
            variable,
            initial,
            column,
            data_type,
        } = target;
        if data_type.is_none() {
            return fail(format!(
                "{name}() sets a STRING, and the variable `{variable}` holds {}",
                initial.data_type()
            ));
        }
        if column {
            return fail("text_input() takes no column".into());
        }
        let declared = proto::Variable::new(variable.as_str(), Value::scalar(initial));
        let declared = to_fragment(declared).map_err(ArgError::invalid)?;
        let parts = &mut builder.parts;
        let KindBuilder::TextInput(kind) = kind_builder;
        let mut kind = parts.embed("text_input", kind);
        kind.variable = variable;
        builder.message.kind = Some(widget::Kind::TextInput(kind));
        let fragment = to_fragment(builder).map_err(ArgError::invalid)?;
        let template = WidgetTemplate {
            name,
            widget: fragment.encode_to_vec().into(),
            variables: std::iter::once(declared.encode_to_vec().into())
                .chain(self.outputs)
                .collect(),
        };
        template
            .chart(None, syntaxes)
            .map_err(|error| ArgError::widget(describe(error)))?;
        Ok(template)
    }
}

/// The reason of the error `error` of the chart of a widget, after the option of the call that
/// holds the invalid field, in place of the path of the field in the chart, which a call does not
/// write.
fn describe(error: ChartError) -> String {
    match error {
        ChartError::Invalid { path, reason } => {
            // The path is that of the leaf, its widget, its kind, and then the kind's field.
            let option = (path.split('.'))
                .map(|step| step.split('[').next().unwrap_or(step))
                .find(|step| !matches!(*step, "root" | "widget") && widget(step).is_none());
            match option {
                Some(option) if option != "target" => format!("`{option}`: {reason}"),
                _ => reason,
            }
        }
        error => error.to_string(),
    }
}

/// A checked call of a widget function: the encoded fragment of its widget and the variables that
/// the widget sets.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WidgetTemplate {
    name: &'static str,
    widget: Bytes,
    /// Encoded output variables with their initial values.
    variables: Vec<Bytes>,
}

/// A widget template as bytes: the fields of [`WidgetTemplate`], which
/// [`WidgetTemplate::from_bytes`] reads, as a host that sends a plan of a chart writes them.
#[derive(Clone, PartialEq, Message)]
struct TemplateBytes {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bytes = "bytes", tag = "2")]
    widget: Bytes,
    /// Kept as tag 3 for compatibility with earlier encoded plans; always 0.
    #[prost(uint32, tag = "3")]
    summary: u32,
    /// The primary variable followed by bound outputs in role order.
    #[prost(bytes = "bytes", repeated, tag = "4")]
    variables: Vec<Bytes>,
}

impl WidgetTemplate {
    /// The template as bytes, which [`WidgetTemplate::from_bytes`] reads.
    pub fn to_bytes(&self) -> Vec<u8> {
        TemplateBytes {
            name: self.name.to_string(),
            widget: self.widget.clone(),
            summary: 0,
            variables: self.variables.clone(),
        }
        .encode_to_vec()
    }

    /// The template of the bytes `bytes`, as [`WidgetTemplate::to_bytes`] writes them, or an error
    /// for bytes of no template, or of a widget function that this build does not know.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ChartError> {
        let invalid = |message: String| ChartError::invalid("", message);
        let decoded = TemplateBytes::decode(bytes).map_err(|error| invalid(error.to_string()))?;
        let function = super::widget(&decoded.name)
            .ok_or_else(|| invalid(format!("no widget function `{}`", decoded.name)))?;
        if decoded.summary != 0 {
            return Err(invalid(format!(
                "no summary of a widget's column {}",
                decoded.summary
            )));
        }
        Ok(WidgetTemplate {
            name: function.name,
            widget: decoded.widget,
            variables: decoded.variables,
        })
    }

    /// The name of the widget function.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// The chart of the widget, whose root is a widget leaf, with the format syntaxes `syntaxes`.
    /// The chart declares the widget's variables with their initial values.
    pub fn chart(
        &self,
        values: Option<ArrayRef>,
        syntaxes: FormatSyntaxes,
    ) -> Result<Chart, ChartError> {
        if values.is_some() {
            return Err(ChartError::invalid(
                "",
                format!("{}() takes no summary values", self.name),
            ));
        }
        let fragment = proto::Fragment::decode(self.widget.clone())
            .map_err(|error| ChartError::invalid("", error.to_string()))?;
        let builder = from_fragment::<proto::Widget>(&fragment)?;
        let variables = self
            .variables
            .iter()
            .map(|bytes| {
                let fragment = proto::Fragment::decode(bytes.clone())
                    .map_err(|error| ChartError::invalid("", error.to_string()))?;
                from_fragment::<proto::Variable>(&fragment)
            })
            .collect::<Result<Vec<_>, _>>()?;
        syntaxes
            .builder(proto::WidgetNode::new(builder))
            .variables(variables)
            .build()
    }
}
