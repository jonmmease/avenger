//! The options of files: the table of the options that `CREATE EXTERNAL TABLE ... OPTIONS (...)`
//! and `LOAD DATA ... FROM FILES (...)` take, the options of BigQuery that a module rejects,
//! and the reading of a statement's options into [`Files`].

use crate::library::{
    search::{closest_name, did_you_mean},
    Need,
};
use std::fmt;

use avenger_sql_syntax::{
    ast::{self, AstNode, LiteralKind, PrefixOp},
    SyntaxKind, SyntaxNode, TextRange,
};
use datafusion::arrow::datatypes::{Field, Fields};

use super::{Compression, CsvOptions, Files, Format, Partitions};
use crate::analysis::Diagnostic;

/// The GoogleSQL type of the value of an option.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OptionType {
    String,
    Int64,
    Bool,
    /// `ARRAY<STRING>`.
    StringArray,
    /// An array of literals of the type of the parameter that the option belongs to.
    ParameterArray,
    /// `ARRAY<STRUCT<STRING, STRING>>`, as pairs of a query and its result.
    Examples,
    /// The value of the option of a channel function of the option's name, as `scale(...)` or
    /// `'log'` for `scale`, which the analysis plans.
    ChannelOption,
}

impl fmt::Display for OptionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            OptionType::String => "STRING",
            OptionType::Int64 => "INT64",
            OptionType::Bool => "BOOL",
            OptionType::StringArray => "ARRAY<STRING>",
            OptionType::ParameterArray => "ARRAY of the parameter's type",
            OptionType::Examples => "ARRAY<STRUCT<STRING, STRING>>",
            OptionType::ChannelOption => "the value of a channel function's option",
        })
    }
}

/// Where an option goes: with the options of the files, of the table, or of another definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OptionPlace {
    /// The options of the files that a table reads: an external table's `OPTIONS (...)` and
    /// `FROM FILES (...)` of a `LOAD DATA`.
    Files,
    /// The options of a table: an external table's `OPTIONS (...)`, and the `OPTIONS (...)` of a
    /// `LOAD DATA`, a view, a table and a schema.
    Table,
    /// The options of a column: the `OPTIONS (...)` of a column of a column list, and of an
    /// `ALTER COLUMN ... SET OPTIONS`.
    Column,
    /// The options of a function: the `OPTIONS (...)` of a `CREATE FUNCTION`.
    Function,
    /// The options of a window function: the `OPTIONS (...)` of a `CREATE FUNCTION` whose
    /// parameters an `OVER` follows.
    WindowFunction,
    JsInlineFunction,
    WasmFunction,
    /// The options of a module: the `OPTIONS (...)` of its `MODULE` statement.
    Module,
    /// The options of a variable: the `OPTIONS (...)` of a `DECLARE` of a type other than
    /// `SELECTION`.
    Variable,
    /// The options of a selection: the `OPTIONS (...)` of a `DECLARE ... SELECTION`.
    Selection,
    /// The options of a constant: the `OPTIONS (...)` of a `CREATE CONSTANT`.
    Constant,
    /// The description of a structural type alias.
    Type,
    /// The options of a parameter of a function: the `OPTIONS (...)` of a parameter of a
    /// `CREATE FUNCTION`.
    Parameter,
    /// The options of a component or tool: the `OPTIONS (...)` of a `CREATE COMPONENT` or
    /// `CREATE TOOL`.
    Component,
}

/// The places of `description`: every definition that a reader describes.
const DESCRIBED: &[OptionPlace] = &[
    OptionPlace::Table,
    OptionPlace::Column,
    OptionPlace::Function,
    OptionPlace::Module,
    OptionPlace::Variable,
    OptionPlace::Selection,
    OptionPlace::Constant,
    OptionPlace::Type,
    OptionPlace::Parameter,
    OptionPlace::Component,
];

/// An option of files or of a table, in a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileOption {
    /// The name, as BigQuery names it. Names match without regard to case.
    pub name: &'static str,
    pub ty: OptionType,
    /// Whether a statement that reads files takes it.
    pub required: bool,
    /// The lists that take it.
    pub places: &'static [OptionPlace],
    /// The formats of the files that it applies to.
    pub formats: &'static [Format],
    /// What it means, in one sentence.
    pub meaning: &'static str,
    /// The values that it takes, when they are a list: in upper case for an option of files or of
    /// a table, as BigQuery spells them, and in lower case for an option of a selection. Values
    /// match without regard to case.
    pub values: &'static [&'static str],
}

/// The options of files and of tables that a module takes, whose names and types are
/// BigQuery's, and the options of a selection.
pub const FILE_OPTIONS: &[FileOption] = &[
    FileOption {
        name: "format",
        ty: OptionType::String,
        required: true,
        places: &[OptionPlace::Files],
        formats: &Format::ALL,
        meaning: "The format of the files: CSV, NEWLINE_DELIMITED_JSON (or JSON), PARQUET, AVRO, or ARROW for Arrow IPC files.",
        values: &[
            "CSV",
            "NEWLINE_DELIMITED_JSON",
            "JSON",
            "PARQUET",
            "AVRO",
            "ARROW",
        ],
    },
    FileOption {
        name: "uris",
        ty: OptionType::StringArray,
        required: true,
        places: &[OptionPlace::Files],
        formats: &Format::ALL,
        meaning: "The files, each a path or a `file:` URL with one `*` at most, which a loader reads from the data root of its project when it is relative. A `*` matches the names of the files of one directory, and a URI that ends with `/` or `\\` reads the files of its directory with the format's extension. A `file:` URL follows the syntax of URLs, so `?` and `#` start its query and its fragment, while in a path they are characters of a name.",
        values: &[],
    },
    FileOption {
        name: "skip_leading_rows",
        ty: OptionType::Int64,
        required: false,
        places: &[OptionPlace::Files],
        formats: &[Format::Csv],
        meaning: "The rows before the data: 1 for a header that a column list names in its place.",
        values: &[],
    },
    FileOption {
        name: "field_delimiter",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Files],
        formats: &[Format::Csv],
        meaning: "The character between the fields of a row, `,` by default.",
        values: &[],
    },
    FileOption {
        name: "quote",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Files],
        formats: &[Format::Csv],
        meaning: "The character that quotes a field, `\"` by default.",
        values: &[],
    },
    FileOption {
        name: "null_marker",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Files],
        formats: &[Format::Csv],
        meaning: "The text of a null value.",
        values: &[],
    },
    FileOption {
        name: "allow_quoted_newlines",
        ty: OptionType::Bool,
        required: false,
        places: &[OptionPlace::Files],
        formats: &[Format::Csv],
        meaning: "Whether a quoted field can hold a line break.",
        values: &[],
    },
    FileOption {
        name: "compression",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Files],
        formats: &[Format::Csv, Format::Json],
        meaning: "The compression of the files: GZIP, BZIP2, XZ, or ZSTD.",
        values: &["GZIP", "BZIP2", "XZ", "ZSTD"],
    },
    FileOption {
        name: "hive_partition_uri_prefix",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Files],
        formats: &Format::ALL,
        meaning: "The prefix of the URIs before the partition keys of a Hive layout, such as `year=2025/`, which `WITH PARTITION COLUMNS` reads.",
        values: &[],
    },
    FileOption {
        name: "description",
        ty: OptionType::String,
        required: false,
        places: DESCRIBED,
        formats: &Format::ALL,
        meaning: "The description of the definition, which hover and completion show.",
        values: &[],
    },
    FileOption {
        name: "stylesheet",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Module],
        formats: &Format::ALL,
        meaning: "The path of a module-level default stylesheet, relative to the module file.",
        values: &[],
    },
    FileOption {
        name: "title",
        ty: OptionType::ChannelOption,
        required: false,
        places: &[OptionPlace::Column],
        formats: &Format::ALL,
        meaning: "The title of a mark channel that shows the column, a string, as a channel function's `title` sets it.",
        values: &[],
    },
    FileOption {
        name: "scale",
        ty: OptionType::ChannelOption,
        required: false,
        places: &[OptionPlace::Column],
        formats: &Format::ALL,
        meaning: "The scale of a mark channel that shows the column, as a channel function's `scale` sets it: `scale(...)` or a shorthand, as `'log'`.",
        values: &[],
    },
    FileOption {
        name: "axis",
        ty: OptionType::ChannelOption,
        required: false,
        places: &[OptionPlace::Column],
        formats: &Format::ALL,
        meaning: "The axis of a position that shows the column, as a channel function's `axis` sets it: `axis(...)` or a shorthand, as `FALSE`. A channel without an axis skips it.",
        values: &[],
    },
    FileOption {
        name: "legend",
        ty: OptionType::ChannelOption,
        required: false,
        places: &[OptionPlace::Column],
        formats: &Format::ALL,
        meaning: "The legend of a channel other than a position that shows the column, as a channel function's `legend` sets it: `legend(...)` or a shorthand, as `FALSE`. A position skips it.",
        values: &[],
    },
    FileOption {
        name: "mark_window",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::WindowFunction],
        formats: &[],
        meaning: "The window that a call of a window function without `OVER` takes in a mark's channel: 'panel', 'position', or 'series', as `stack(COUNT(*))` takes 'position'. Without it, a call takes `OVER` everywhere.",
        values: &["panel", "position", "series"],
    },
    FileOption {
        name: "order_by",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::WindowFunction],
        formats: &[],
        meaning: "Whether the `OVER` of a call of a window function takes an `ORDER BY`: 'required', 'allowed', or 'forbidden'. Without it, 'allowed'. A call in a mark's channel without `OVER`, or over a window of the mark call, takes the default order of the mark call's window.",
        values: &["required", "allowed", "forbidden"],
    },
    FileOption {
        name: "instance",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::WasmFunction],
        formats:&[],
        meaning:"Reuse an idle instance or start a fresh instance for each call.",
        values: &["reuse", "fresh"],
    },
    FileOption {
        name: "entry_point",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::WasmFunction],
        formats: &[],
        meaning: "Exact component export path or grouped aggregate interface.",
        values: &[],
    },
    FileOption {
        name: "library",
        ty: OptionType::StringArray,
        required: false,
        places: &[OptionPlace::JsInlineFunction],
        formats: &[],
        meaning: "Public npm packages for an inline JavaScript function. Use libraries[\"package\"].name to read a named export.",
        values: &[],
    },
    FileOption {
        name: "mark_title",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Function],
        formats: &[],
        meaning: "The parameter whose argument titles a call in a mark's channel, as `stack(COUNT(*))` is titled `COUNT(*)`: a call of `f(v)` with `mark_title = 'v'` takes the title of its argument for `v`. Without it, the text of the call titles it.",
        values: &[],
    },
    FileOption {
        name: "inherit_scales",
        ty: OptionType::StringArray,
        required: false,
        places: &[OptionPlace::Component],
        formats: &[],
        meaning: "Non-position scales a component may read from its host, such as ['color', 'size']. A missing channel keeps its local scale.",
        values: &[],
    },
    FileOption {
        name: "orient",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Component],
        formats: &[],
        meaning: "The default side for a component in controls. A call can override it.",
        values: &["top", "bottom", "left", "right"],
    },
    FileOption {
        name: "focusable",
        ty: OptionType::Bool,
        required: false,
        places: &[OptionPlace::Component],
        formats: &[],
        meaning: "Allow the component or tool to take keyboard focus.",
        values: &[],
    },
    FileOption {
        name: "at_least_one_of",
        ty: OptionType::StringArray,
        required: false,
        places: &[OptionPlace::Component],
        formats: &[],
        meaning: "Callers must supply at least one of the listed optional input parameters. They may supply more than one.",
        values: &[],
    },
    FileOption {
        name: "activation_keys",
        ty: OptionType::StringArray,
        required: false,
        places: &[OptionPlace::Component],
        formats: &[],
        meaning: "Keys that give a focused component or tool :active styling while held.",
        values: &[],
    },
    FileOption {
        name: "focus_ring",
        ty: OptionType::Bool,
        required: false,
        places: &[OptionPlace::Component],
        formats: &[],
        meaning: "Draw the default outline when the instance has visible keyboard focus. Requires focusable = TRUE.",
        values: &[],
    },
    FileOption {
        name: "examples",
        ty: OptionType::Examples,
        required: false,
        places: &[OptionPlace::Function, OptionPlace::Component],
        formats: &[],
        meaning: "Examples of calls of the function, each a pair of a query and its result, as `[('FROM UNNEST([1, 2]) AS x |> SELECT twice(x) AS y', 'y\\n2\\n4')]`. The result is a line of the column names, then a line for each row, with values separated by ` | `. The example of a scalar function can be an expression and its value.",
        values: &[],
    },
    FileOption {
        name: "excludes",
        ty: OptionType::StringArray,
        required: false,
        places: &[OptionPlace::Parameter],
        formats: &[],
        meaning: "Other component arguments that cannot be supplied together with this parameter.",
        values: &[],
    },
    FileOption {
        name: "values",
        ty: OptionType::ParameterArray,
        required: false,
        places: &[OptionPlace::Parameter],
        formats: &[],
        meaning: "The values that the argument of the parameter can take, as `values = ['zero', 'center']`. A literal argument outside them is an error of the call, and any other argument outside them fails the query when it runs.",
        values: &[],
    },
    FileOption {
        name: "resolution",
        ty: OptionType::String,
        required: false,
        places: &[OptionPlace::Selection],
        formats: &[],
        meaning: "How the selection combines the clauses of the marks that write it: 'global' holds one clause, which a new gesture in any chart replaces, 'union' selects a row that some mark's clause selects, and 'intersect' a row that every mark's clause selects. When omitted, it is 'intersect'.",
        values: &["global", "union", "intersect"],
    },
];

/// A literal value of an option, in the table of the options that a module rejects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionValue {
    /// A string, in upper case, which matches without regard to case.
    String(&'static str),
    Int64(i64),
    Bool(bool),
}

impl OptionValue {
    /// Whether `value` is this value: a string of equal text without regard to case, or an equal
    /// integer or boolean.
    fn matches(self, value: &Value) -> bool {
        match (self, value) {
            (OptionValue::String(text), Value::String(value)) => text.eq_ignore_ascii_case(value),
            (OptionValue::Int64(int), Value::Int(value)) => int == *value,
            (OptionValue::Bool(bool), Value::Bool(value)) => bool == *value,
            _ => false,
        }
    }
}

/// The value as GoogleSQL writes it, as `'UTF8'`, `0`, or `FALSE`.
impl fmt::Display for OptionValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OptionValue::String(text) => write!(f, "'{text}'"),
            OptionValue::Int64(value) => write!(f, "{value}"),
            OptionValue::Bool(true) => f.write_str("TRUE"),
            OptionValue::Bool(false) => f.write_str("FALSE"),
        }
    }
}

/// An option of BigQuery or GoogleSQL that a script rejects as unsupported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnsupportedOption {
    pub name: &'static str,
    /// The places of the lists that take it. An option of the files or of a table is one of each
    /// list, and another option is one of the lists of its places only.
    pub places: &'static [OptionPlace],
    /// Why a module doesn't take it.
    pub reason: &'static str,
    /// The values that a module accepts anyway, because they are what it does without the
    /// option.
    pub accepts: &'static [OptionValue],
}

const fn unsupported(name: &'static str, reason: &'static str) -> UnsupportedOption {
    accepting(name, reason, &[])
}

/// An unsupported option of files that takes the values `accepts`, which are what a module
/// does without it.
const fn accepting(
    name: &'static str,
    reason: &'static str,
    accepts: &'static [OptionValue],
) -> UnsupportedOption {
    UnsupportedOption {
        name,
        places: &[OptionPlace::Files],
        reason,
        accepts,
    }
}

const fn table_unsupported(name: &'static str, reason: &'static str) -> UnsupportedOption {
    UnsupportedOption {
        name,
        places: &[OptionPlace::Table],
        reason,
        accepts: &[],
    }
}

/// The text of the formats of dates and times, which DataFusion's readers don't take.
const TIME_FORMATS: &str =
    "its format elements differ from the formats that DataFusion's CSV and JSON readers take";

/// The options of BigQuery's external tables, loads, and tables that a module rejects, and
/// the options of GoogleSQL's modules and functions that a script rejects.
pub const UNSUPPORTED_OPTIONS: &[UnsupportedOption] = &[
    accepting(
        "allow_jagged_rows",
        "DataFusion's CSV reader reads rows of equal length",
        &[OptionValue::Bool(false)],
    ),
    // A module's function reads what GoogleSQL's default scope, 'builtin', gives it.
    UnsupportedOption {
        name: "allowed_references",
        places: &[OptionPlace::Module, OptionPlace::Function],
        reason: "a module's function reads only its module, the public items of its imports, and the library",
        accepts: &[OptionValue::String("BUILTIN")],
    },
    unsupported(
        "bigtable_options",
        "Avenger reads files, not Bigtable",
    ),
    unsupported(
        "column_name_character_map",
        "a column takes the name that its file gives",
    ),
    unsupported(
        "decimal_target_types",
        "a decimal column keeps the type that its file gives",
    ),
    unsupported(
        "enable_list_inference",
        "a Parquet list keeps the type that its file gives",
    ),
    unsupported(
        "enable_logical_types",
        "an Avro logical type keeps the type that DataFusion's reader gives",
    ),
    accepting(
        "encoding",
        "DataFusion reads UTF-8 files only",
        &[OptionValue::String("UTF8"), OptionValue::String("UTF-8")],
    ),
    unsupported(
        "enum_as_string",
        "a Parquet enum keeps the type that DataFusion's reader gives",
    ),
    accepting(
        "file_set_spec_type",
        "the URIs name the files, not manifests",
        &[OptionValue::String("FILE_SYSTEM_MATCH")],
    ),
    accepting(
        "ignore_unknown_values",
        "DataFusion's readers read every column of a file",
        &[OptionValue::Bool(false)],
    ),
    unsupported("json_extension", "Avenger reads no GeoJSON files"),
    accepting(
        "max_bad_records",
        "DataFusion's readers stop at a bad record",
        &[OptionValue::Int64(0)],
    ),
    unsupported(
        "max_staleness",
        "Avenger caches no metadata of its files",
    ),
    unsupported(
        "metadata_cache_mode",
        "Avenger caches no metadata of its files",
    ),
    unsupported("null_markers", "a table takes one null_marker"),
    unsupported("object_metadata", "Avenger makes no object tables"),
    unsupported(
        "preserve_ascii_control_characters",
        "DataFusion's CSV reader keeps the characters of its fields",
    ),
    unsupported(
        "projection_fields",
        "Avenger reads no Datastore exports",
    ),
    unsupported(
        "reference_file_schema_uri",
        "a table takes the schema of its first file or of its column list",
    ),
    accepting(
        "require_hive_partition_filter",
        "a query can read every partition of a table",
        &[OptionValue::Bool(false)],
    ),
    unsupported("sheet_range", "Avenger reads no Google Sheets"),
    unsupported(
        "source_column_match",
        "a column list names the columns of a file by their position",
    ),
    unsupported(
        "time_zone",
        "a timestamp without a zone keeps the type that its file gives",
    ),
    unsupported("date_format", TIME_FORMATS),
    unsupported("datetime_format", TIME_FORMATS),
    unsupported("time_format", TIME_FORMATS),
    unsupported("timestamp_format", TIME_FORMATS),
    table_unsupported(
        "expiration_timestamp",
        "a project loads its tables again from their files",
    ),
    table_unsupported("friendly_name", "a table's name is the one that it has"),
    table_unsupported("labels", "Avenger keeps no labels of tables"),
    table_unsupported("tags", "Avenger keeps no tags of tables"),
    table_unsupported("kms_key_name", "Avenger does not encrypt tables"),
    table_unsupported(
        "partition_expiration_days",
        "Avenger tables have no expiring partitions",
    ),
    UnsupportedOption {
        name: "require_partition_filter",
        places: &[OptionPlace::Table],
        reason: "a query can read every partition of a table",
        accepts: &[OptionValue::Bool(false)],
    },
    table_unsupported(
        "default_rounding_mode",
        "a table's numbers keep the rounding of their computation",
    ),
];

/// The option of [`FILE_OPTIONS`] named `name`, without regard to case.
pub fn file_option(name: &str) -> Option<&'static FileOption> {
    (FILE_OPTIONS.iter()).find(|option| option.name.eq_ignore_ascii_case(name))
}

/// The option of [`UNSUPPORTED_OPTIONS`] named `name`, without regard to case.
pub fn unsupported_option(name: &str) -> Option<&'static UnsupportedOption> {
    (UNSUPPORTED_OPTIONS.iter()).find(|option| option.name.eq_ignore_ascii_case(name))
}

/// The places of the options that the list `list` takes, when it is the `OPTIONS (...)` or the
/// `FROM FILES (...)` of a statement that reads its options: an external table's `OPTIONS` takes
/// the options of its files and of its table, a `FROM FILES` those of the files, the `OPTIONS` of
/// a `LOAD DATA`, a view, a table, and a schema those of a table, and the `OPTIONS` of a column,
/// a function, a module, a variable, a selection, and a constant those of each.
pub fn option_places(list: &SyntaxNode) -> Option<&'static [OptionPlace]> {
    use SyntaxKind::*;
    let parent = list.parent()?;
    let places: &'static [OptionPlace] = match (list.kind(), parent.kind()) {
        (FROM_FILES, LOAD_DATA_STMT) => &[OptionPlace::Files],
        (OPTIONS, CREATE_EXTERNAL_TABLE_STMT) => &[OptionPlace::Files, OptionPlace::Table],
        (OPTIONS, LOAD_DATA_STMT | CREATE_VIEW_STMT | CREATE_TABLE_STMT | CREATE_SCHEMA_STMT) => {
            &[OptionPlace::Table]
        }
        (OPTIONS, COLUMN_DEF | ALTER_COLUMN) => &[OptionPlace::Column],
        (OPTIONS, CREATE_FUNCTION_STMT) => {
            let create = ast::CreateFunctionStmt::cast(parent)?;
            if create.wasm_language().is_some() {
                return Some(if create.caller_window().is_some() {
                    &[
                        OptionPlace::Function,
                        OptionPlace::WindowFunction,
                        OptionPlace::WasmFunction,
                    ]
                } else {
                    &[OptionPlace::Function, OptionPlace::WasmFunction]
                });
            }
            let inline = create.js_language().is_some()
                && create.function_body().is_none_or(|b| b.js_file().is_none());
            match (create.caller_window().is_some(), inline) {
                (true, true) => &[
                    OptionPlace::Function,
                    OptionPlace::WindowFunction,
                    OptionPlace::JsInlineFunction,
                ],
                (true, false) => &[OptionPlace::Function, OptionPlace::WindowFunction],
                (false, true) => &[OptionPlace::Function, OptionPlace::JsInlineFunction],
                (false, false) => &[OptionPlace::Function],
            }
        }
        (OPTIONS, MODULE_STMT) => &[OptionPlace::Module],
        (OPTIONS, PARAMETER) => &[OptionPlace::Parameter],
        (OPTIONS, CREATE_COMPONENT_STMT) => &[OptionPlace::Component],
        (OPTIONS, CREATE_TYPE_STMT) => &[OptionPlace::Type],
        (OPTIONS, CREATE_CONSTANT_STMT) => &[OptionPlace::Constant],
        (OPTIONS, DECLARE_STMT) => {
            match ast::DeclareStmt::cast(parent).is_some_and(|d| declares_selection(&d)) {
                true => &[OptionPlace::Selection],
                false => &[OptionPlace::Variable],
            }
        }
        _ => return None,
    };
    Some(places)
}

/// Whether `declare` declares selections, as `DECLARE brush SELECTION` does, and not variables.
pub(crate) fn declares_selection(declare: &ast::DeclareStmt) -> bool {
    let Some(ast::Type::NamedType(named)) = declare.ty() else {
        return false;
    };
    let name = (named.name_ref()).and_then(|name| name.text());
    name.is_some_and(|name| name.eq_ignore_ascii_case("SELECTION"))
        && named.type_params().is_none()
        && named.type_args().is_none()
}

/// The format that the option `format` of the list of options `list` names, and the range of its
/// value, when the value is a string literal of a format of a module, whether this build
/// reads the format or not. A list that sets `format` twice names the format of the first.
pub fn option_format(list: &SyntaxNode) -> Option<(Format, TextRange)> {
    let entry = (list.children().filter_map(ast::OptionEntry::cast)).find(|entry| {
        (entry.name().and_then(|name| name.text()))
            .is_some_and(|name| name.eq_ignore_ascii_case("format"))
    })?;
    let expr = entry.expr()?;
    match &expr {
        ast::Expr::Literal(literal) => {
            let format = Format::parse(&literal.string_value()?)?;
            Some((format, expr.range()))
        }
        _ => None,
    }
}

/// What a URI of `uris` names, as its text alone tells it, on any machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UriKind {
    /// A path relative to the project's data root, under that root.
    Relative,
    /// A path relative to the project's data root whose `..` names go above that root.
    AboveRoot,
    /// An absolute path of Unix, as `/data/sales.csv`, or of Windows, as `C:/data/sales.csv` or
    /// `\data\sales.csv`.
    Absolute,
    /// A `file:` URL.
    FileUrl,
    /// A URL of another scheme, such as `https:`, which names no file of the machine.
    Url,
}

/// What the URI `uri` names. A path separates its names with `/` or `\`, as on Windows, and `..`
/// names the parent directory. A scheme is a letter and then letters, digits, `+`, `-`, and `.`,
/// before a `:`, and a single letter before `:` is the drive of a Windows path.
pub fn uri_kind(uri: &str) -> UriKind {
    let bytes = uri.as_bytes();
    let drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if drive || uri.starts_with(['/', '\\']) {
        return UriKind::Absolute;
    }
    if let Some((scheme, _)) = uri.split_once(':') {
        let is_scheme = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && (scheme.chars()).all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
        if is_scheme {
            return match scheme.eq_ignore_ascii_case("file") {
                true => UriKind::FileUrl,
                false => UriKind::Url,
            };
        }
    }
    let mut depth: usize = 0;
    for name in uri.split(['/', '\\']) {
        match name {
            "" | "." => {}
            ".." => match depth.checked_sub(1) {
                Some(parent) => depth = parent,
                None => return UriKind::AboveRoot,
            },
            _ => depth += 1,
        }
    }
    UriKind::Relative
}

/// The value of an option: a literal, or an array of string literals.
#[derive(Clone, Debug)]
enum Value {
    String(String),
    Int(i64),
    Bool(bool),
    Strings(Vec<(String, TextRange)>),
    /// The elements of an array, which the analysis plans in the type of their parameter.
    Exprs(Vec<ast::Expr>),
    /// The pairs of a query and its result of `examples`.
    Examples(Vec<(String, String)>),
    /// The value of a channel function's option, which the analysis plans.
    Expr(ast::Expr),
    Null,
}

/// An option of a statement, with its value of its type.
#[derive(Clone, Debug)]
struct Entry {
    option: &'static FileOption,
    name: TextRange,
    value: Value,
    value_range: TextRange,
}

/// The value of `expr`, or the GoogleSQL type of a literal that is not a value of an option.
fn value(expr: &ast::Expr) -> Result<Value, Option<String>> {
    match expr {
        ast::Expr::Literal(literal) => match literal.kind() {
            Some(LiteralKind::String) => literal.string_value().map(Value::String).ok_or(None),
            Some(LiteralKind::Int) => (literal.int_value())
                .and_then(|value| i64::try_from(value).ok())
                .map(Value::Int)
                .ok_or(None),
            Some(LiteralKind::True) => Ok(Value::Bool(true)),
            Some(LiteralKind::False) => Ok(Value::Bool(false)),
            Some(LiteralKind::Null) => Ok(Value::Null),
            Some(LiteralKind::Float) => Err(Some("FLOAT64".to_string())),
            Some(LiteralKind::Bytes) => Err(Some("BYTES".to_string())),
            None => Err(None),
        },
        ast::Expr::PrefixExpr(prefix) if prefix.operator() == Some(PrefixOp::Neg) => {
            match prefix.expr().as_ref().map(value) {
                Some(Ok(Value::Int(value))) => Ok(Value::Int(-value)),
                Some(Err(found)) => Err(found),
                _ => Err(None),
            }
        }
        ast::Expr::ArrayExpr(array) => {
            let mut strings = Vec::new();
            for element in array.exprs() {
                match value(&element) {
                    Ok(Value::String(text)) => strings.push((text, element.range())),
                    Ok(Value::Int(_)) => return Err(Some("ARRAY<INT64>".to_string())),
                    Ok(Value::Bool(_)) => return Err(Some("ARRAY<BOOL>".to_string())),
                    _ => return Err(None),
                }
            }
            Ok(Value::Strings(strings))
        }
        _ => Err(None),
    }
}

/// The value of `examples`: an array of pairs of string literals, each a tuple or a `STRUCT`.
fn examples(expr: &ast::Expr) -> Result<Value, Option<String>> {
    let ast::Expr::ArrayExpr(array) = expr else {
        return value(expr).and(Err(None));
    };
    let string = |expr: Option<ast::Expr>| match expr.as_ref().map(value) {
        Some(Ok(Value::String(text))) => Some(text),
        _ => None,
    };
    let mut pairs = Vec::new();
    for element in array.exprs() {
        let parts: Vec<Option<ast::Expr>> = match &element {
            ast::Expr::TupleExpr(tuple) => tuple.exprs().map(Some).collect(),
            ast::Expr::StructExpr(fields) => {
                (fields.aliased_exprs()).map(|field| field.expr()).collect()
            }
            _ => return Err(None),
        };
        let [query, result] = <[Option<ast::Expr>; 2]>::try_from(parts).map_err(|_| None)?;
        match (string(query), string(result)) {
            (Some(query), Some(result)) => pairs.push((query, result)),
            _ => return Err(None),
        }
    }
    Ok(Value::Examples(pairs))
}

/// Whether `value` is a value of the type `ty`.
fn of_type(value: &Value, ty: OptionType) -> bool {
    matches!(
        (value, ty),
        (Value::Null, _)
            | (Value::String(_), OptionType::String)
            | (Value::Int(_), OptionType::Int64)
            | (Value::Bool(_), OptionType::Bool)
            | (Value::Strings(_), OptionType::StringArray)
            | (Value::Exprs(_), OptionType::ParameterArray)
            | (Value::Examples(_), OptionType::Examples)
            | (Value::Expr(_), OptionType::ChannelOption)
    )
}

/// The GoogleSQL type of `value`.
fn type_name(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "STRING",
        Value::Int(_) => "INT64",
        Value::Bool(_) => "BOOL",
        Value::Strings(_) => "ARRAY<STRING>",
        Value::Exprs(_) => "ARRAY",
        Value::Examples(_) => "ARRAY<STRUCT<STRING, STRING>>",
        Value::Expr(_) => "an expression",
        Value::Null => "NULL",
    }
}

/// The name of the option of `places` that is closest to `name`, when one is close.
fn closest(name: &str, places: &[OptionPlace]) -> Option<&'static str> {
    let options = (FILE_OPTIONS.iter())
        .filter(|option| option.places.iter().any(|place| places.contains(place)));
    closest_name(name, options.map(|option| option.name))
}

/// The options of one list, by their names, with the errors of the list.
struct Reader<'a> {
    diagnostics: &'a mut Vec<Diagnostic>,
    /// The options whose values have the options' types.
    entries: Vec<Entry>,
    /// The options that the lists set, with values of their types or not.
    set: Vec<&'static str>,
    /// The options that the lists set to `NULL`.
    nulls: Vec<&'static str>,
}

impl<'a> Reader<'a> {
    /// A reader of no lists yet, whose errors go to `diagnostics`.
    fn new(diagnostics: &'a mut Vec<Diagnostic>) -> Self {
        Reader {
            diagnostics,
            entries: Vec::new(),
            set: Vec::new(),
            nulls: Vec::new(),
        }
    }

    fn error(&mut self, range: TextRange, message: impl Into<String>) {
        self.diagnostics.push(Diagnostic::new(range, message));
    }

    /// Reads the entries of the list of options `list`, which takes the options of its places,
    /// as [`option_places`] gives them, as the options of `what`.
    fn read(&mut self, list: &SyntaxNode, what: &str) {
        let Some(places) = option_places(list) else {
            return;
        };
        for entry in list.children().filter_map(ast::OptionEntry::cast) {
            let (Some(name), Some(expr)) = (entry.name(), entry.expr()) else {
                continue;
            };
            let Some(text) = name.text() else {
                continue;
            };
            let name_range = name.range();
            let Some(option) = file_option(&text) else {
                let data = |places: &[OptionPlace]| {
                    (places.iter())
                        .any(|place| matches!(place, OptionPlace::Files | OptionPlace::Table))
                };
                let unsupported = unsupported_option(&text).filter(|unsupported| {
                    data(unsupported.places)
                        || (unsupported.places.iter()).any(|place| places.contains(place))
                });
                match unsupported {
                    Some(unsupported) => {
                        let accepted = value(&expr).is_ok_and(|value| {
                            (unsupported.accepts.iter()).any(|accepted| accepted.matches(&value))
                        });
                        if !accepted {
                            self.error(
                                name_range,
                                format!(
                                    "avenger-sql doesn't support BigQuery's option {}: {}",
                                    unsupported.name, unsupported.reason
                                ),
                            );
                        }
                    }
                    None => {
                        let message =
                            did_you_mean(format!("Unknown option {text}"), closest(&text, places));
                        self.error(name_range, message);
                    }
                }
                continue;
            };
            if !option.places.iter().any(|place| places.contains(place)) {
                let message = match option.places[0] {
                    OptionPlace::Table => format!(
                        "{} is an option of the table, which goes in the OPTIONS (...) before FROM FILES",
                        option.name
                    ),
                    OptionPlace::Files
                        if list.parent().map(|parent| parent.kind())
                            == Some(SyntaxKind::LOAD_DATA_STMT) =>
                    {
                        format!(
                            "{} is an option of files, which goes in the FROM FILES (...) after OPTIONS",
                            option.name
                        )
                    }
                    OptionPlace::Files => format!(
                        "{} is an option of files, which {what} doesn't read",
                        option.name
                    ),
                    OptionPlace::WasmFunction => "This option requires LANGUAGE wasm AS FILE".to_string(),
                    OptionPlace::JsInlineFunction => "library requires an inline LANGUAGE js function".to_string(),
                    OptionPlace::WindowFunction => format!(
                        "{} is an option of a window function, whose parameters an OVER and the name of its window follow",
                        option.name
                    ),
                    OptionPlace::Function => format!(
                        "{} is an option of a function, which goes in the OPTIONS (...) of its CREATE FUNCTION",
                        option.name
                    ),
                    OptionPlace::Parameter => format!(
                        "{} is an option of a parameter, which goes in the OPTIONS (...) after the parameter's type",
                        option.name
                    ),
                    // The first place of every other option is the table, the files, or a
                    // selection.
                    _ => format!("{} is an option of a DECLARE ... SELECTION", option.name),
                };
                self.error(name_range, message);
                continue;
            }
            if self.set.contains(&option.name) {
                self.error(name_range, format!("Option {} is set twice", option.name));
                continue;
            }
            self.set.push(option.name);
            let value_range = expr.range();
            let value = match option.ty {
                OptionType::ParameterArray => match &expr {
                    ast::Expr::ArrayExpr(array) => Ok(Value::Exprs(array.exprs().collect())),
                    _ => value(&expr),
                },
                OptionType::Examples => examples(&expr),
                OptionType::ChannelOption => match value(&expr) {
                    Ok(Value::Null) => Ok(Value::Null),
                    _ => Ok(Value::Expr(expr.clone())),
                },
                _ => value(&expr),
            };
            let value = match value {
                Ok(value) if of_type(&value, option.ty) => value,
                Ok(value) => {
                    let found = type_name(&value);
                    self.error(
                        value_range,
                        format!("Option {} takes {}; found {found}", option.name, option.ty),
                    );
                    continue;
                }
                Err(found) => {
                    let found = found.map_or(String::new(), |found| format!("; found {found}"));
                    self.error(
                        value_range,
                        format!(
                            "Option {} takes a literal of {}{found}",
                            option.name, option.ty
                        ),
                    );
                    continue;
                }
            };
            if let (Value::String(text), false) = (&value, option.values.is_empty()) {
                if !(option.values.iter()).any(|allowed| allowed.eq_ignore_ascii_case(text)) {
                    self.error(
                        value_range,
                        format!(
                            "Unknown {} '{text}': it is one of {}",
                            option.name,
                            option.values.join(", ")
                        ),
                    );
                    continue;
                }
            }
            if let Value::Null = value {
                if option.required || matches!(option.name, "library" | "entry_point" | "instance")
                {
                    self.error(value_range, format!("Option {} takes a value", option.name));
                }
                self.nulls.push(option.name);
                continue;
            }
            self.entries.push(Entry {
                option,
                name: name_range,
                value,
                value_range,
            });
        }
    }

    fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.option.name == name)
    }

    fn string(&self, name: &str) -> Option<(String, TextRange)> {
        match self.entry(name)? {
            Entry {
                value: Value::String(text),
                value_range,
                ..
            } => Some((text.clone(), *value_range)),
            _ => None,
        }
    }

    /// The description that the list gives, and the range of the option's name.
    fn description(&self) -> Option<(String, TextRange)> {
        let entry = self.entry("description")?;
        let (text, _) = self.string("description")?;
        Some((text, entry.name))
    }
}

/// The description in `options`, the `OPTIONS (...)` of `what`, a definition that takes only a
/// description among its options, such as a view, a column, or a function, with the errors of
/// the options.
pub(crate) fn description(
    options: Option<&ast::Options>,
    what: &str,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<String> {
    let mut reader = Reader::new(diagnostics);
    if let Some(options) = options {
        reader.read(options.syntax(), what);
    }
    reader.description().map(|(text, _)| text)
}

/// The options of a `MODULE` statement: its description and optional default stylesheet path.
#[derive(Clone, Debug, Default)]
pub(crate) struct ModuleOptions {
    pub description: Option<String>,
    #[allow(dead_code)]
    pub stylesheet: Option<(String, TextRange)>,
}

/// Reads `description` and `stylesheet` from `OPTIONS (...)` of a `MODULE` statement.
pub(crate) fn module_options(
    options: Option<&ast::Options>,
    diagnostics: &mut Vec<Diagnostic>,
) -> ModuleOptions {
    let mut reader = Reader::new(diagnostics);
    if let Some(options) = options {
        reader.read(options.syntax(), "a module");
    }
    let description = reader.description().map(|(text, _)| text);
    let stylesheet = reader.string("stylesheet").and_then(|(text, range)| {
        if text.is_empty() {
            reader.error(range, "the `stylesheet` path cannot be empty");
            None
        } else {
            Some((text, range))
        }
    });
    ModuleOptions {
        description,
        stylesheet,
    }
}

/// The options that the `OPTIONS (...)` of a column set, as its syntax writes them: each is
/// `Some(None)` when the list sets it to `NULL`, which an `ALTER COLUMN` reads as its removal,
/// and `None` when the list does not set it.
#[derive(Clone, Debug, Default)]
pub(crate) struct ColumnSyntax {
    pub description: Option<Option<String>>,
    /// The options of a channel function, `title`, `scale`, `axis`, and `legend`, in the list's
    /// order, whose values the analysis plans.
    pub channel: Vec<(&'static str, Option<ast::Expr>)>,
}

/// The options that `options`, the `OPTIONS (...)` of a column, set, with the errors of the list.
pub(crate) fn column_syntax(
    options: Option<&ast::Options>,
    diagnostics: &mut Vec<Diagnostic>,
) -> ColumnSyntax {
    let mut reader = Reader::new(diagnostics);
    if let Some(options) = options {
        reader.read(options.syntax(), "a column");
    }
    let description = match reader.nulls.contains(&"description") {
        true => Some(None),
        false => reader.description().map(|(text, _)| Some(text)),
    };
    let mut channel: Vec<(&'static str, Option<ast::Expr>)> = (reader.entries.iter())
        .filter_map(|entry| match &entry.value {
            Value::Expr(expr) => Some((entry.option.name, Some(expr.clone()))),
            _ => None,
        })
        .collect();
    let nulls = (reader.nulls.iter()).filter(|name| {
        (FILE_OPTIONS.iter())
            .any(|option| option.name == **name && option.ty == OptionType::ChannelOption)
    });
    channel.extend(nulls.map(|name| (*name, None)));
    ColumnSyntax {
        description,
        channel,
    }
}

/// The options of a parameter that the analysis reads, with the errors of the options. Its
/// `description` is for the editor, which reads it from the syntax.
pub(crate) struct ParameterOptions {
    pub excludes: Vec<(String, TextRange)>,
    /// The elements of `values`, and the range of the option's value.
    pub values: Option<(Vec<ast::Expr>, TextRange)>,
}

/// The options of a parameter in `options`, with the errors of the options.
pub(crate) fn parameter_options(
    options: Option<&ast::Options>,
    diagnostics: &mut Vec<Diagnostic>,
) -> ParameterOptions {
    let mut reader = Reader::new(diagnostics);
    if let Some(options) = options {
        reader.read(options.syntax(), "a parameter");
    }
    let values = match reader.entry("values") {
        Some(Entry {
            value: Value::Exprs(exprs),
            value_range,
            ..
        }) => Some((exprs.clone(), *value_range)),
        _ => None,
    };
    let excludes = match reader.entry("excludes") {
        Some(Entry {
            value: Value::Strings(items),
            ..
        }) => items.clone(),
        _ => Vec::new(),
    };
    ParameterOptions { values, excludes }
}

/// The elements of the `values` of `options`, a parameter's options, as their text, without the
/// errors of the list, as an editor reads a parameter from its syntax.
pub fn options_values(options: &ast::Options) -> Vec<String> {
    let values = parameter_options(Some(options), &mut Vec::new()).values;
    let exprs = values.map(|(exprs, _)| exprs).unwrap_or_default();
    exprs
        .iter()
        .map(|expr| expr.syntax().text().to_string())
        .collect()
}

/// The `description` of `options`, when it is a string literal, without the errors of the list,
/// as an editor reads a definition from its syntax.
pub fn options_description(options: &ast::Options) -> Option<String> {
    description(Some(options), "", &mut Vec::new())
}

/// The options that the list `list` sets, an `OPTIONS (...)` or a `FROM FILES (...)`, in its
/// order, as BigQuery's tables of options give them: the name of each option, the GoogleSQL
/// name of its type, and its value as the text of a GoogleSQL literal, as `"Monthly sales"`,
/// `["a.csv", "b.csv"]`, `1`, or `TRUE`. An option that is no option of a module, a value
/// that is no literal of an option's type, and a `NULL`, which sets nothing, have no entry.
pub fn option_literals(list: &SyntaxNode) -> Vec<(String, String, String)> {
    let quote = |text: &str| {
        let mut quoted = String::from('"');
        for c in text.chars() {
            match c {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                '\n' => quoted.push_str("\\n"),
                '\r' => quoted.push_str("\\r"),
                '\t' => quoted.push_str("\\t"),
                c => quoted.push(c),
            }
        }
        quoted.push('"');
        quoted
    };
    let mut options = Vec::new();
    for entry in list.children().filter_map(ast::OptionEntry::cast) {
        let (Some(name), Some(expr)) = (entry.name(), entry.expr()) else {
            continue;
        };
        let Some(option) = name.text().and_then(|text| file_option(&text)) else {
            continue;
        };
        let value = match option.ty {
            OptionType::Examples => examples(&expr),
            _ => value(&expr),
        };
        let Ok(value) = value else {
            continue;
        };
        let literal = match &value {
            Value::String(text) => quote(text),
            Value::Int(value) => value.to_string(),
            Value::Bool(true) => "TRUE".to_string(),
            Value::Bool(false) => "FALSE".to_string(),
            Value::Strings(strings) => {
                let strings: Vec<String> = strings.iter().map(|(text, _)| quote(text)).collect();
                format!("[{}]", strings.join(", "))
            }
            Value::Examples(examples) => {
                let pairs: Vec<String> = (examples.iter())
                    .map(|(query, result)| format!("({}, {})", quote(query), quote(result)))
                    .collect();
                format!("[{}]", pairs.join(", "))
            }
            Value::Exprs(_) | Value::Expr(_) | Value::Null => continue,
        };
        options.push((
            option.name.to_string(),
            type_name(&value).to_string(),
            literal,
        ));
    }
    options
}

/// The options of a `DECLARE ... SELECTION`: its description, and the value of its
/// `resolution`, one of the option's values, with the errors of the options.
pub(crate) fn selection_options(
    options: Option<&ast::Options>,
    diagnostics: &mut Vec<Diagnostic>,
) -> (Option<String>, Option<String>) {
    let mut reader = Reader::new(diagnostics);
    if let Some(options) = options {
        reader.read(options.syntax(), "a selection");
    }
    let description = reader.description().map(|(text, _)| text);
    let resolution = reader.string("resolution").map(|(text, _)| text);
    (description, resolution)
}

/// The options of a function, with the errors of the options.
pub(crate) struct FunctionOptions {
    pub libraries: Vec<String>,
    pub entry_point: Option<String>,
    pub fresh: bool,
    pub description: Option<String>,
    /// The `mark_window` of a window function, in lower case.
    pub mark_window: Option<String>,
    /// The `order_by` of a window function: whether a call's `OVER` takes an `ORDER BY`.
    pub order_by: Need,
    /// The `mark_title`, the name of a parameter, and the range of its value.
    pub mark_title: Option<(String, TextRange)>,
    /// The `examples`: each query and the text of its result.
    pub examples: Vec<(String, String)>,
}

/// The options of a function in `options`, with the errors of the options.
pub fn javascript_libraries(create: &ast::CreateFunctionStmt) -> Result<Vec<String>, String> {
    let mut diagnostics = Vec::new();
    let opts = function_options(create.options().as_ref(), &mut diagnostics);
    if let Some(error) = diagnostics.first() {
        return Err(error.message.clone());
    }
    Ok(opts.libraries)
}

pub(crate) fn function_options(
    options: Option<&ast::Options>,
    diagnostics: &mut Vec<Diagnostic>,
) -> FunctionOptions {
    let mut reader = Reader::new(diagnostics);
    if let Some(options) = options {
        reader.read(options.syntax(), "a function");
    }
    let description = reader.description().map(|(text, _)| text);
    let mark_window = (reader.string("mark_window")).map(|(text, _)| text.to_ascii_lowercase());
    let order_by = match (reader.string("order_by")).map(|(text, _)| text.to_ascii_lowercase()) {
        Some(need) if need == "required" => Need::Required,
        Some(need) if need == "forbidden" => Need::Forbidden,
        _ => Need::Allowed,
    };
    let examples = match reader.entry("examples") {
        Some(Entry {
            value: Value::Examples(examples),
            ..
        }) => examples.clone(),
        _ => Vec::new(),
    };
    let mut libraries = std::collections::BTreeMap::new();
    if let Some(entry) = reader.entry("library") {
        let at = entry.value_range;
        if let Value::Strings(items) = entry.value.clone() {
            if !(1..=16).contains(&items.len()) {
                reader.error(at, "library requires between 1 and 16 package names");
            }
            for (text, range) in items {
                match avenger_lock::specifier(&text) {
                    Ok((name, _)) => {
                        let request = text.strip_suffix("@*").unwrap_or(&text);
                        if libraries
                            .insert(name.to_owned(), request.to_owned())
                            .is_some()
                        {
                            reader.error(range, format!("Duplicate library {name}"));
                        }
                    }
                    Err(e) => reader.error(range, e),
                }
            }
        }
    }
    FunctionOptions {
        libraries: libraries.into_values().collect(),
        fresh: match reader.string("instance") {
            Some((value, _)) if value == "fresh" => true,
            Some((value, at)) if value != "reuse" => {
                reader.error(at, "Expected instance = 'reuse' or 'fresh'");
                false
            }
            _ => false,
        },
        entry_point: reader.string("entry_point").map(|(value, _)| value),
        description,
        mark_window,
        order_by,
        mark_title: reader.string("mark_title"),
        examples,
    }
}

/// A column of a column list, the range of its name, and its options: its description, and the
/// options of a channel function that it sets, which the analysis plans.
#[derive(Clone, Debug)]
pub(crate) struct ColumnDef {
    pub field: Field,
    pub range: TextRange,
    pub description: Option<String>,
    pub channel: Vec<(&'static str, ast::Expr)>,
}

/// The columns of `list`, with the errors of their types, of a name that repeats, and of their
/// options.
pub(crate) fn column_list(
    list: &ast::ColumnList,
    aliases: &crate::aliases::Resolver,
    diagnostics: &mut Vec<Diagnostic>,
) -> Vec<ColumnDef> {
    column_list_with(list, diagnostics, |ty| aliases.resolve(ty))
}

pub(crate) fn column_list_with(
    list: &ast::ColumnList,
    diagnostics: &mut Vec<Diagnostic>,
    resolve: impl Fn(&ast::Type) -> Result<Field, crate::types::TypeError>,
) -> Vec<ColumnDef> {
    let mut columns: Vec<ColumnDef> = Vec::new();
    for column in list.column_defs() {
        let (Some(name), Some(ty)) = (column.name(), column.ty()) else {
            continue;
        };
        let Some(text) = name.text() else {
            continue;
        };
        let ty = match resolve(&ty) {
            Ok(ty) => ty,
            Err(error) => {
                diagnostics.push(Diagnostic::new(error.range, error.message));
                continue;
            }
        };
        if (columns.iter()).any(|column| column.field.name().eq_ignore_ascii_case(&text)) {
            diagnostics.push(Diagnostic::new(
                name.range(),
                format!("Column {text} is named twice"),
            ));
            continue;
        }
        let nullable = column.not_kw().is_none();
        let options = column_syntax(column.options().as_ref(), diagnostics);
        columns.push(ColumnDef {
            field: ty.with_name(text).with_nullable(nullable),
            range: name.range(),
            description: options.description.flatten(),
            channel: (options.channel.into_iter())
                .filter_map(|(name, value)| Some((name, value?)))
                .collect(),
        });
    }
    columns
}

/// The options of the files that a statement reads, and of its table.
pub(crate) struct FileStatement {
    /// The list of the files' options: an external table's `OPTIONS (...)`, which holds the
    /// options of its table too, or the `FROM FILES (...)` of a `LOAD DATA`.
    pub files: SyntaxNode,
    /// The `OPTIONS (...)` of the table of a `LOAD DATA`.
    pub table: Option<SyntaxNode>,
    /// The range of the list of the files' options, where an option that is missing goes.
    pub at: TextRange,
    pub columns: Option<ast::ColumnList>,
    pub partitions: Option<ast::PartitionColumns>,
}

impl FileStatement {
    pub(crate) fn external(statement: &ast::CreateExternalTableStmt) -> Option<Self> {
        let options = statement.options()?;
        Some(FileStatement {
            files: options.syntax().clone(),
            table: None,
            at: options.range(),
            columns: statement.column_list(),
            partitions: statement.partition_columns(),
        })
    }

    pub(crate) fn load(statement: &ast::LoadDataStmt) -> Option<Self> {
        let from = statement.from_files()?;
        Some(FileStatement {
            files: from.syntax().clone(),
            table: statement.options().map(|options| options.syntax().clone()),
            at: from.range(),
            columns: statement.column_list(),
            partitions: statement.partition_columns(),
        })
    }
}

/// What the options of a statement that reads files give.
#[derive(Default)]
pub(crate) struct FileOptions {
    /// The files, when the options have no errors.
    pub files: Option<Files>,
    /// The range of the value of `uris`, where an error of reading the files goes.
    pub uris: Option<TextRange>,
    /// The `description` of the table, and the range of the option's name.
    pub description: Option<(String, TextRange)>,
    /// The columns of the column list and the partition columns, whose options the analysis
    /// plans.
    pub columns: Vec<ColumnDef>,
}

/// The files that `statement` reads, with the errors of its options, its column list and its
/// partition columns.
pub(crate) fn file_options(
    statement: &FileStatement,
    aliases: &crate::aliases::Resolver,
    diagnostics: &mut Vec<Diagnostic>,
) -> FileOptions {
    let errors = diagnostics.len();
    let mut reader = Reader::new(diagnostics);
    reader.read(&statement.files, "the table");
    if let Some(table) = &statement.table {
        reader.read(table, "a table");
    }
    let description = reader.description();
    let format = match option_format(&statement.files) {
        Some((format, range)) if !format.available() => {
            reader.error(
                range,
                format!(
                    "This build of avenger-sql reads no {} files: it lacks the cargo feature {}",
                    format.name(),
                    format.feature().unwrap_or_default()
                ),
            );
            None
        }
        Some((format, _)) => Some(format),
        None => {
            if !reader.set.contains(&"format") {
                reader.error(
                    statement.at,
                    "The files take a format, as in format = 'CSV'",
                );
            }
            None
        }
    };
    let uris_range = reader.entry("uris").map(|entry| entry.value_range);
    let uris = match reader.entry("uris").map(|entry| entry.value.clone()) {
        Some(Value::Strings(uris)) => {
            if uris.is_empty() {
                reader.error(
                    uris_range.unwrap_or(statement.at),
                    "uris takes a URI or more",
                );
            }
            for (uri, range) in &uris {
                check_uri(&mut reader, uri, *range);
            }
            uris
        }
        _ => {
            if !reader.set.contains(&"uris") {
                reader.error(
                    statement.at,
                    "The files take uris, as in uris = ['sales.csv']",
                );
            }
            Vec::new()
        }
    };
    if let Some(format) = format {
        for entry in &reader.entries {
            if !entry.option.formats.contains(&format) {
                let formats: Vec<&str> = (entry.option.formats.iter())
                    .map(|format| format.name())
                    .collect();
                let message = format!(
                    "Option {} applies to {} files, not {}",
                    entry.option.name,
                    formats.join(" and "),
                    format.name()
                );
                reader
                    .diagnostics
                    .push(Diagnostic::new(entry.name, message));
            }
        }
    }
    let columns =
        (statement.columns.as_ref()).map(|list| column_list(list, aliases, reader.diagnostics));
    let skip = match reader
        .entry("skip_leading_rows")
        .map(|e| (e.value.clone(), e.value_range))
    {
        Some((Value::Int(skip), range)) => {
            if skip < 0 {
                reader.error(range, "skip_leading_rows is 0 or more");
            } else if skip > 1 {
                reader.error(
                    range,
                    "avenger-sql doesn't support skip_leading_rows above 1: DataFusion's CSV reader skips a header and no other rows",
                );
            } else if skip == 1 && columns.is_none() {
                reader.error(
                    range,
                    "Without a column list, the first row names the columns, and avenger-sql skips no row before it: skip_leading_rows = 1 skips a header that a column list names in its place",
                );
            }
            skip
        }
        _ => 0,
    };
    let character = |reader: &mut Reader, name: &str, default: u8| -> u8 {
        let Some((text, range)) = reader.string(name) else {
            return default;
        };
        match text.as_bytes() {
            [byte] if byte.is_ascii() => *byte,
            _ => {
                reader.error(range, format!("{name} is one ASCII character"));
                default
            }
        }
    };
    let delimiter = character(&mut reader, "field_delimiter", b',');
    let quote = character(&mut reader, "quote", b'"');
    let compressible = format.is_none_or(|format| matches!(format, Format::Csv | Format::Json));
    let compression = match reader.string("compression").filter(|_| compressible) {
        Some((text, range)) => match Compression::parse(&text) {
            Some(compression) if !compression.available() => {
                reader.error(
                    range,
                    format!(
                        "This build of avenger-sql reads no {} files: it lacks the cargo feature compression",
                        compression.name()
                    ),
                );
                None
            }
            compression => compression,
        },
        None => None,
    };
    let prefix = reader.string("hive_partition_uri_prefix");
    if let Some((prefix, range)) = &prefix {
        // A prefix that names no directory has its own error, and not one at each URI.
        let names_directory = !prefix.trim_matches(['/', '\\']).is_empty();
        if !names_directory {
            reader.error(
                *range,
                "hive_partition_uri_prefix is the path of the directory of a Hive layout, as 'sales/', and not empty or a separator",
            );
        }
        for (uri, uri_range) in &uris {
            if names_directory && !uri.starts_with(prefix.as_str()) {
                reader.error(
                    *uri_range,
                    format!("The URI doesn't start with the hive_partition_uri_prefix '{prefix}'"),
                );
            }
        }
        if statement.partitions.is_none() {
            reader.error(
                *range,
                "hive_partition_uri_prefix goes with WITH PARTITION COLUMNS, which reads the keys after it",
            );
        }
    }
    let mut partition_keys = Vec::new();
    let partitions = statement.partitions.as_ref().map(|clause| {
        if prefix.is_none() {
            reader.error(
                clause.range(),
                "WITH PARTITION COLUMNS reads the keys of the paths after the option hive_partition_uri_prefix, which the files don't set",
            );
        }
        match clause.column_list() {
            None => Partitions::Inferred,
            Some(list) => {
                let keys = column_list(&list, aliases, reader.diagnostics);
                for key in &keys {
                    let named = (columns.iter().flatten())
                        .any(|column| column.field.name().eq_ignore_ascii_case(key.field.name()));
                    if named {
                        reader.error(
                            key.range,
                            format!(
                                "Column {} is both a column of the files and a partition column",
                                key.field.name()
                            ),
                        );
                    }
                }
                let partitions = Partitions::Columns(fields(&keys));
                partition_keys = keys;
                partitions
            }
        }
    });
    let column_defs = (columns.iter().flatten().chain(partition_keys.iter()))
        .cloned()
        .collect();
    // DataFusion 55's CSV reader applies `null_regex` while it infers a schema and not while it
    // reads rows, where an empty field is null.
    if let Some((_, range)) = (reader.string("null_marker")).filter(|(text, _)| !text.is_empty()) {
        reader.error(
            range,
            "avenger-sql doesn't support null_marker other than '': DataFusion's CSV reader reads an empty field as null, and no other text",
        );
    }
    let quoted_newlines = matches!(
        reader
            .entry("allow_quoted_newlines")
            .map(|entry| &entry.value),
        Some(Value::Bool(true))
    );
    let files = match (format, diagnostics.len() == errors) {
        (Some(format), true) => Some(Files {
            format,
            uris: uris.into_iter().map(|(uri, _)| uri).collect(),
            csv: (format == Format::Csv).then(|| CsvOptions {
                header: columns.is_none() || skip == 1,
                delimiter,
                quote,
                quoted_newlines,
            }),
            columns: columns.as_deref().map(fields),
            compression,
            hive_partition_uri_prefix: prefix.map(|(prefix, _)| prefix),
            partitions,
        }),
        _ => None,
    };
    FileOptions {
        files,
        uris: uris_range,
        description,
        columns: column_defs,
    }
}

fn fields(columns: &[ColumnDef]) -> Fields {
    (columns.iter())
        .map(|column| column.field.clone())
        .collect::<Vec<Field>>()
        .into()
}

/// Checks a URI of `uris`: it holds one `*` at most, which no `/` or `\` follows, since it
/// matches the names of the files of one directory, and it is not a URL of a scheme other than
/// `file:`. A loader resolves a relative path against the data root of its project, and decides
/// whether it reads an absolute path, a path above that root, or a `file:` URL.
fn check_uri(reader: &mut Reader, uri: &str, range: TextRange) {
    if uri.matches('*').count() > 1 {
        reader.error(range, "A URI holds one * at most");
    } else if (uri.find('*')).is_some_and(|star| uri[star..].contains(['/', '\\'])) {
        reader.error(
            range,
            "A * matches the names of the files of one directory, so no / or \\ follows it",
        );
    }
    if uri_kind(uri) == UriKind::Url {
        reader.error(
            range,
            "Avenger reads local files, so a URI is a path or a file: URL, and not a URL of another scheme",
        );
    }
}
