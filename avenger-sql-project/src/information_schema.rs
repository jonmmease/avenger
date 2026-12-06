//! The tables of `INFORMATION_SCHEMA`, in the shape of BigQuery's views of the same names, with
//! four tables of avenger's own for modules and constants: the schemas, the tables, and the
//! views of a project's data scripts, and the modules of the project with their public functions
//! and constants. `avenger query` gives them to a query of its command line, and no other script
//! sees them.
//!
//! Each table keeps the columns of BigQuery's view that avenger has a fact for, in BigQuery's
//! order, with flags as the strings `YES` and `NO`, types as the text of their GoogleSQL names,
//! and options as the text of GoogleSQL literals. The second column of every table is the schema
//! of its rows, which a path of a schema's `INFORMATION_SCHEMA` filters by.

use std::sync::Arc;

use avenger_sql::{
    catalog::{same_path, InformationSchema, Table},
    data::{option_literals, partition_keys, Definition, DefinitionKind, Files, Partitions},
    types::{arrow_type, googlesql_name},
};
use avenger_sql_language::{quote, FileRole};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt, FunctionKind, Scope},
    SyntaxKind, SyntaxNode, TextRange,
};
use datafusion::{
    arrow::{
        array::{ArrayRef, Int64Array, RecordBatch, StringViewArray},
        datatypes::{DataType, Field, Schema},
    },
    datasource::MemTable,
};

use crate::{Analysis, LoadState};

/// The schema of the tables, which a path names before the name of a table.
pub const SCHEMA: &str = "INFORMATION_SCHEMA";

/// The path of a chart script that finds the type of a member of a module, which the analysis
/// holds while it plans the script.
const PROBE_PATH: &str = "<information_schema>";

/// The tables of `INFORMATION_SCHEMA` of the project of `analysis`, whose name is `name`, with
/// a table of one name in the schema `default_schema`, and the tables of the files of `state`,
/// which give the keys of a Hive layout. Each table has the path `INFORMATION_SCHEMA.NAME`.
pub fn tables(
    analysis: &mut Analysis,
    state: &LoadState,
    name: &str,
    default_schema: &str,
) -> InformationSchema {
    let mut rows = Rows::new(name);
    let data: Vec<String> = (analysis.project().files())
        .filter(|path| matches!(analysis.project().role(path), Some(FileRole::Data)))
        .map(str::to_string)
        .collect();
    for path in &data {
        let Some(document) = analysis.project().document(path) else {
            continue;
        };
        let Some(script) = document.data_analysis() else {
            continue;
        };
        let root = document.root();
        for definition in script.exported() {
            let Some(statement) = statement(&root, definition.range) else {
                continue;
            };
            rows.definition(path, definition, &statement, state, default_schema);
        }
    }
    let modules: Vec<(String, Vec<String>)> = (analysis.project().files())
        .filter_map(|path| match analysis.project().role(path) {
            Some(FileRole::Module { names }) => Some((path.to_string(), names.clone())),
            _ => None,
        })
        .collect();
    for (path, names) in &modules {
        let Some(root) = analysis.project().document(path).map(|d| d.root()) else {
            continue;
        };
        rows.module(analysis, path, names, root);
    }
    rows.finish()
}

/// The statement of `root` at `range`.
fn statement(root: &SyntaxNode, range: TextRange) -> Option<SyntaxNode> {
    root.children().find(|node| node.text_range() == range)
}

/// The values of a row: strings or `NULL`s, and integers.
enum Value {
    Text(Option<String>),
    Int(i64),
}

impl From<&str> for Value {
    fn from(text: &str) -> Value {
        Value::Text(Some(text.to_string()))
    }
}

impl From<String> for Value {
    fn from(text: String) -> Value {
        Value::Text(Some(text))
    }
}

impl From<Option<String>> for Value {
    fn from(text: Option<String>) -> Value {
        Value::Text(text)
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Value {
        Value::Int(value)
    }
}

/// The rows of one table, by its columns.
struct TableRows {
    name: &'static str,
    columns: &'static [&'static str],
    rows: Vec<Vec<Value>>,
}

/// The columns of each table that hold integers. Every other column holds strings.
const INTEGERS: &[&str] = &["ordinal_position"];

impl TableRows {
    fn new(name: &'static str, columns: &'static [&'static str]) -> Self {
        TableRows {
            name,
            columns,
            rows: Vec::new(),
        }
    }

    fn push(&mut self, row: Vec<Value>) {
        debug_assert_eq!(row.len(), self.columns.len(), "{}", self.name);
        self.rows.push(row);
    }

    /// The table of the rows, as a table of the path `INFORMATION_SCHEMA.NAME`.
    fn table(self) -> Table {
        let fields: Vec<Field> = (self.columns.iter())
            .map(|column| match INTEGERS.contains(column) {
                true => Field::new(*column, DataType::Int64, true),
                false => Field::new(*column, DataType::Utf8View, true),
            })
            .collect();
        let schema = Arc::new(Schema::new(fields));
        let arrays: Vec<ArrayRef> = (0..self.columns.len())
            .map(|index| -> ArrayRef {
                match INTEGERS.contains(&self.columns[index]) {
                    true => Arc::new(Int64Array::from_iter(self.rows.iter().map(
                        |row| match &row[index] {
                            Value::Int(value) => Some(*value),
                            Value::Text(_) => None,
                        },
                    ))),
                    false => {
                        Arc::new(StringViewArray::from_iter(self.rows.iter().map(
                            |row| match &row[index] {
                                Value::Text(text) => text.clone(),
                                Value::Int(value) => Some(value.to_string()),
                            },
                        )))
                    }
                }
            })
            .collect();
        let batch = RecordBatch::try_new(schema.clone(), arrays)
            .expect("the columns of a table of INFORMATION_SCHEMA match its schema");
        let provider = MemTable::try_new(schema, vec![vec![batch]])
            .expect("a table of INFORMATION_SCHEMA holds a batch of its schema");
        Table {
            names: vec![SCHEMA.to_string(), self.name.to_string()],
            provider: Arc::new(provider),
        }
    }
}

/// The rows of every table, which the definitions of the project add to.
struct Rows {
    catalog: String,
    schemata: TableRows,
    schemata_options: TableRows,
    tables: TableRows,
    table_options: TableRows,
    columns: TableRows,
    column_field_paths: TableRows,
    views: TableRows,
    routines: TableRows,
    routine_options: TableRows,
    parameters: TableRows,
    modules: TableRows,
    module_options: TableRows,
    constants: TableRows,
    constant_options: TableRows,
    /// The schemas that hold a table without a `CREATE SCHEMA`, which have a row of `SCHEMATA`
    /// without a `ddl`.
    implicit_schemas: Vec<String>,
}

impl Rows {
    fn new(catalog: &str) -> Self {
        Rows {
            catalog: catalog.to_string(),
            schemata: TableRows::new("SCHEMATA", &["catalog_name", "schema_name", "ddl"]),
            schemata_options: TableRows::new(
                "SCHEMATA_OPTIONS",
                &[
                    "catalog_name",
                    "schema_name",
                    "option_name",
                    "option_type",
                    "option_value",
                ],
            ),
            tables: TableRows::new(
                "TABLES",
                &[
                    "table_catalog",
                    "table_schema",
                    "table_name",
                    "table_type",
                    "is_insertable_into",
                    "ddl",
                    "table_file",
                ],
            ),
            table_options: TableRows::new(
                "TABLE_OPTIONS",
                &[
                    "table_catalog",
                    "table_schema",
                    "table_name",
                    "option_name",
                    "option_type",
                    "option_value",
                ],
            ),
            columns: TableRows::new(
                "COLUMNS",
                &[
                    "table_catalog",
                    "table_schema",
                    "table_name",
                    "column_name",
                    "ordinal_position",
                    "is_nullable",
                    "data_type",
                    "is_hidden",
                    "is_partitioning_column",
                ],
            ),
            column_field_paths: TableRows::new(
                "COLUMN_FIELD_PATHS",
                &[
                    "table_catalog",
                    "table_schema",
                    "table_name",
                    "column_name",
                    "field_path",
                    "data_type",
                    "description",
                ],
            ),
            views: TableRows::new(
                "VIEWS",
                &[
                    "table_catalog",
                    "table_schema",
                    "table_name",
                    "view_definition",
                    "use_standard_sql",
                ],
            ),
            routines: TableRows::new(
                "ROUTINES",
                &[
                    "specific_catalog",
                    "specific_schema",
                    "specific_name",
                    "routine_catalog",
                    "routine_schema",
                    "routine_name",
                    "routine_type",
                    "data_type",
                    "routine_body",
                    "routine_definition",
                    "external_language",
                    "ddl",
                ],
            ),
            routine_options: TableRows::new(
                "ROUTINE_OPTIONS",
                &[
                    "specific_catalog",
                    "specific_schema",
                    "specific_name",
                    "option_name",
                    "option_type",
                    "option_value",
                ],
            ),
            parameters: TableRows::new(
                "PARAMETERS",
                &[
                    "specific_catalog",
                    "specific_schema",
                    "specific_name",
                    "ordinal_position",
                    "is_result",
                    "parameter_name",
                    "data_type",
                ],
            ),
            modules: TableRows::new(
                "MODULES",
                &["module_catalog", "module_name", "module_file", "ddl"],
            ),
            module_options: TableRows::new(
                "MODULE_OPTIONS",
                &[
                    "module_catalog",
                    "module_name",
                    "option_name",
                    "option_type",
                    "option_value",
                ],
            ),
            constants: TableRows::new(
                "CONSTANTS",
                &[
                    "constant_catalog",
                    "constant_schema",
                    "constant_name",
                    "data_type",
                    "constant_definition",
                    "ddl",
                ],
            ),
            constant_options: TableRows::new(
                "CONSTANT_OPTIONS",
                &[
                    "constant_catalog",
                    "constant_schema",
                    "constant_name",
                    "option_name",
                    "option_type",
                    "option_value",
                ],
            ),
            implicit_schemas: Vec::new(),
        }
    }

    fn catalog(&self) -> Value {
        self.catalog.as_str().into()
    }

    /// Adds the rows of `definition`, a definition of the data script at `path` whose statement
    /// is `statement`.
    fn definition(
        &mut self,
        path: &str,
        definition: &Definition,
        statement: &SyntaxNode,
        state: &LoadState,
        default_schema: &str,
    ) {
        let ddl = statement.text().to_string();
        let options = statement_options(statement);
        if let DefinitionKind::Schema = definition.kind {
            let schema = definition.names.join(".");
            self.schemata
                .push(vec![self.catalog(), schema.as_str().into(), ddl.into()]);
            for (name, ty, value) in options {
                let row = vec![self.catalog(), schema.as_str().into()];
                self.schemata_options
                    .push(row.into_iter().chain(option_row(name, ty, value)).collect());
            }
            return;
        }
        let (schema, table) = match definition.names.as_slice() {
            [table] => (default_schema.to_string(), table.clone()),
            [schema, table] => (schema.clone(), table.clone()),
            _ => return,
        };
        if !self.implicit_schemas.contains(&schema) {
            self.implicit_schemas.push(schema.clone());
        }
        let key = || -> Vec<Value> {
            vec![
                self.catalog.as_str().into(),
                schema.as_str().into(),
                table.as_str().into(),
            ]
        };
        let table_type = match &definition.kind {
            DefinitionKind::ExternalTable { .. } => "EXTERNAL",
            DefinitionKind::View { .. } => "VIEW",
            _ => "BASE TABLE",
        };
        let mut row = key();
        row.extend([table_type.into(), "NO".into(), ddl.into(), path.into()]);
        self.tables.push(row);
        for (name, ty, value) in options {
            let row = key()
                .into_iter()
                .chain(option_row(name, ty, value))
                .collect();
            self.table_options.push(row);
        }
        if let Some(view) = ast::CreateViewStmt::cast(statement.clone()) {
            let query = view.query().map(|query| query_text(&query));
            let mut row = key();
            row.extend([query.into(), "YES".into()]);
            self.views.push(row);
        }
        // The schema that the loader registered, whose types are the session's, or the
        // analysis's of a table that did not load.
        let loaded = (state.scripts.iter())
            .filter(|script| script.path == path)
            .flat_map(|script| &script.tables)
            .find(|loaded| same_path(&loaded.names, &definition.names))
            .map(|loaded| &loaded.schema);
        let Some(schema) = loaded.or(definition.schema.as_ref()) else {
            return;
        };
        let partitions = partition_columns(definition, state);
        for (index, field) in schema.fields().iter().enumerate() {
            let name = field.name();
            let partition = (partitions.iter()).any(|key| key.eq_ignore_ascii_case(name));
            let mut row = key();
            row.extend([
                name.as_str().into(),
                (index as i64 + 1).into(),
                yes(field.is_nullable()),
                googlesql_name(field.data_type()).into(),
                "NO".into(),
                yes(partition),
            ]);
            self.columns.push(row);
            let description = (definition.column_descriptions.iter())
                .find(|(column, _)| column.eq_ignore_ascii_case(name))
                .map(|(_, description)| description.clone());
            let mut row = key();
            row.extend([
                name.as_str().into(),
                name.as_str().into(),
                googlesql_name(field.data_type()).into(),
                description.into(),
            ]);
            self.column_field_paths.push(row);
            for (path, ty) in field_paths(name, field.data_type()) {
                let mut row = key();
                row.extend([
                    name.as_str().into(),
                    path.into(),
                    googlesql_name(&ty).into(),
                    Value::Text(None),
                ]);
                self.column_field_paths.push(row);
            }
        }
    }

    /// Adds the rows of the module at `path`, at the module path `names`, whose syntax is
    /// `root`, with the types of its public functions and constants from `analysis`.
    fn module(&mut self, analysis: &mut Analysis, path: &str, names: &[String], root: SyntaxNode) {
        let Some(module) = ast::Module::cast(root) else {
            return;
        };
        let module_name = names.join(".");
        let schema = || -> Value { module_name.as_str().into() };
        let ddl = module
            .module_stmt()
            .map(|stmt| stmt.syntax().text().to_string());
        self.modules
            .push(vec![self.catalog(), schema(), path.into(), ddl.into()]);
        let options = (module.module_stmt().and_then(|stmt| stmt.options()))
            .map(|options| option_literals(options.syntax()))
            .unwrap_or_default();
        for (name, ty, value) in options {
            let row = vec![self.catalog(), schema()];
            self.module_options
                .push(row.into_iter().chain(option_row(name, ty, value)).collect());
        }
        for node in module.syntax().children() {
            if let Some(create) = ast::CreateFunctionStmt::cast(node.clone()) {
                if create.scope_kind() == Some(Scope::Public) {
                    self.function(analysis, names, &create);
                }
            } else if let Some(create) = ast::CreateConstantStmt::cast(node) {
                if create.scope_kind() == Some(Scope::Public) {
                    self.constant(analysis, names, &create);
                }
            }
        }
    }

    /// Adds the rows of `create`, a public function of the module at `names`.
    fn function(
        &mut self,
        analysis: &mut Analysis,
        names: &[String],
        create: &ast::CreateFunctionStmt,
    ) {
        let Some(name) = member_name(create.path()) else {
            return;
        };
        let module_name = names.join(".");
        let key = || -> Vec<Value> {
            vec![
                self.catalog.as_str().into(),
                module_name.as_str().into(),
                name.as_str().into(),
            ]
        };
        let kind = create.function_kind();
        let params: Vec<(Option<String>, Param)> = (create.param_list().into_iter())
            .flat_map(|list| list.parameters().collect::<Vec<_>>())
            .map(|param| {
                let name = (param.name()).and_then(|name| name.text());
                (name, Param::of(param.param_type()))
            })
            .collect();
        let data_type = match kind {
            FunctionKind::Table => None,
            _ => function_type(analysis, names, &name, kind, &params).or_else(|| {
                let returns = create.returns_clause()?.ty()?;
                Some(type_name(&returns))
            }),
        };
        let routine_type = match kind {
            FunctionKind::Scalar => "FUNCTION",
            FunctionKind::Aggregate => "AGGREGATE FUNCTION",
            FunctionKind::Table => "TABLE FUNCTION",
        };
        let definition = (create.function_body()).map(|body| match (body.expr(), body.query()) {
            (Some(expr), _) => expr.syntax().text().to_string(),
            (None, Some(query)) => query_text(&query),
            (None, None) => String::new(),
        });
        let mut row = key();
        row.extend(key());
        row.extend([
            routine_type.into(),
            data_type.clone().into(),
            "SQL".into(),
            definition.into(),
            Value::Text(None),
            create.syntax().text().to_string().into(),
        ]);
        self.routines.push(row);
        let options = (create.options())
            .map(|options| option_literals(options.syntax()))
            .unwrap_or_default();
        for (option, ty, value) in options {
            let row = key()
                .into_iter()
                .chain(option_row(option, ty, value))
                .collect();
            self.routine_options.push(row);
        }
        let result = match kind {
            FunctionKind::Table => (create.returns_clause())
                .and_then(|returns| returns.table_type())
                .map(|table| collapse(&table.syntax().text().to_string())),
            _ => data_type,
        };
        let mut row = key();
        row.extend([0.into(), "YES".into(), Value::Text(None), result.into()]);
        self.parameters.push(row);
        for (index, (param, ty)) in params.into_iter().enumerate() {
            let mut row = key();
            row.extend([
                (index as i64 + 1).into(),
                "NO".into(),
                param.into(),
                ty.text().into(),
            ]);
            self.parameters.push(row);
        }
    }

    /// Adds the rows of `create`, a public constant of the module at `names`.
    fn constant(
        &mut self,
        analysis: &mut Analysis,
        names: &[String],
        create: &ast::CreateConstantStmt,
    ) {
        let Some(name) = member_name(create.path()) else {
            return;
        };
        let module_name = names.join(".");
        let key = || -> Vec<Value> {
            vec![
                self.catalog.as_str().into(),
                module_name.as_str().into(),
                name.as_str().into(),
            ]
        };
        let probe = format!(
            "{}\nFROM one_row |> SELECT m.{} AS value",
            import(names),
            quote(&name)
        );
        let data_type = probe_type(analysis, &probe);
        let definition = create.expr().map(|expr| expr.syntax().text().to_string());
        let mut row = key();
        row.extend([
            data_type.into(),
            definition.into(),
            create.syntax().text().to_string().into(),
        ]);
        self.constants.push(row);
        let options = (create.options())
            .map(|options| option_literals(options.syntax()))
            .unwrap_or_default();
        for (option, ty, value) in options {
            let row = key()
                .into_iter()
                .chain(option_row(option, ty, value))
                .collect();
            self.constant_options.push(row);
        }
    }

    /// The tables of the rows, with a row of `SCHEMATA` without a `ddl` for each schema that
    /// holds a table and that no data script creates.
    fn finish(mut self) -> InformationSchema {
        let created: Vec<String> = (self.schemata.rows.iter())
            .filter_map(|row| match &row[1] {
                Value::Text(Some(schema)) => Some(schema.clone()),
                _ => None,
            })
            .collect();
        for schema in std::mem::take(&mut self.implicit_schemas) {
            if !created
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&schema))
            {
                let row = vec![self.catalog(), schema.into(), Value::Text(None)];
                self.schemata.push(row);
            }
        }
        let tables = [
            self.schemata,
            self.schemata_options,
            self.tables,
            self.table_options,
            self.columns,
            self.column_field_paths,
            self.views,
            self.routines,
            self.routine_options,
            self.parameters,
            self.modules,
            self.module_options,
            self.constants,
            self.constant_options,
        ];
        let mut schemas: Vec<String> = Vec::new();
        for row in tables.iter().flat_map(|table| &table.rows) {
            if let Some(Value::Text(Some(schema))) = row.get(1) {
                if !schemas
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(schema))
                {
                    schemas.push(schema.clone());
                }
            }
        }
        InformationSchema {
            tables: tables.into_iter().map(TableRows::table).collect(),
            schemas,
        }
    }
}

/// `YES` or `NO`, as BigQuery's tables write a flag.
fn yes(flag: bool) -> Value {
    match flag {
        true => "YES".into(),
        false => "NO".into(),
    }
}

/// The values of the option columns of an option.
fn option_row(name: String, ty: String, value: String) -> Vec<Value> {
    vec![name.into(), ty.into(), value.into()]
}

/// The options of the statement `statement` of a definition, as [`option_literals`] gives them:
/// of its `OPTIONS`, and of the `FROM FILES` of a `LOAD DATA`, which are options of its files,
/// and not the options of its columns.
fn statement_options(statement: &SyntaxNode) -> Vec<(String, String, String)> {
    (statement.children())
        .filter(|node| matches!(node.kind(), SyntaxKind::OPTIONS | SyntaxKind::FROM_FILES))
        .flat_map(|list| option_literals(&list))
        .collect()
}

/// The names of the partition columns of the table of `definition`: the columns of its `WITH
/// PARTITION COLUMNS`, or without a list, the keys of the Hive layout of its files, as the table
/// of its files in `state` reads them.
fn partition_columns(definition: &Definition, state: &LoadState) -> Vec<String> {
    let files: Option<&Files> = match &definition.kind {
        DefinitionKind::ExternalTable { files } | DefinitionKind::LoadData { files, .. } => {
            files.as_ref()
        }
        _ => None,
    };
    match files.and_then(|files| files.partitions.as_ref()) {
        Some(Partitions::Columns(fields)) => fields.iter().map(|f| f.name().clone()).collect(),
        Some(Partitions::Inferred) => (state.file_tables.iter())
            .find(|(read, _)| Some(read) == files)
            .and_then(|(_, table)| table.as_ref().ok())
            .map(|table| partition_keys(table.as_ref()))
            .unwrap_or_default(),
        None => Vec::new(),
    }
}

/// The text of `query` without the parentheses around all of it, as `AS (query)` writes them.
fn query_text(query: &ast::Query) -> String {
    let mut node = query.syntax().clone();
    loop {
        let children: Vec<SyntaxNode> = node.children().collect();
        let inner = match children.as_slice() {
            [paren] if paren.kind() == SyntaxKind::PAREN_QUERY => paren
                .children()
                .find(|child| child.kind() == SyntaxKind::QUERY),
            _ => None,
        };
        match inner {
            Some(inner) => node = inner,
            None => return node.text().to_string(),
        }
    }
}

/// The dotted paths of the fields inside the column `column` of the type `ty`, at any depth,
/// with their types: the fields of a struct, and of the structs of an array.
fn field_paths(column: &str, ty: &DataType) -> Vec<(String, DataType)> {
    let fields = match ty {
        DataType::Struct(fields) => fields,
        DataType::List(item) | DataType::LargeList(item) => match item.data_type() {
            DataType::Struct(fields) => fields,
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    let mut paths = Vec::new();
    for field in fields.iter() {
        let path = format!("{column}.{}", field.name());
        paths.push((path.clone(), field.data_type().clone()));
        paths.extend(field_paths(&path, field.data_type()));
    }
    paths
}

/// The type of a parameter of a function.
enum Param {
    /// A type, as its GoogleSQL name, and the text that a cast to it writes.
    Type { name: String, text: String },
    /// `ANY TYPE`, `ANY TABLE`, or `TABLE<...>`, as text.
    Other(String),
}

impl Param {
    fn of(ty: Option<ast::ParamType>) -> Param {
        match ty {
            Some(ast::ParamType::Type(ty)) => Param::Type {
                name: type_name(&ty),
                text: ty.syntax().text().to_string(),
            },
            Some(ast::ParamType::AnyType(_)) => Param::Other("ANY TYPE".to_string()),
            Some(ast::ParamType::AnyTable(_)) => Param::Other("ANY TABLE".to_string()),
            Some(ast::ParamType::TableType(table)) => {
                Param::Other(collapse(&table.syntax().text().to_string()))
            }
            None => Param::Other(String::new()),
        }
    }

    fn text(&self) -> String {
        match self {
            Param::Type { name, .. } => name.clone(),
            Param::Other(text) => text.clone(),
        }
    }
}

/// The GoogleSQL name of the type `ty`, or its text when it names no type.
fn type_name(ty: &ast::Type) -> String {
    match arrow_type(ty) {
        Ok(data_type) => googlesql_name(&data_type),
        Err(_) => collapse(&ty.syntax().text().to_string()),
    }
}

/// `text` with each run of whitespace as one space.
fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The name of a member of a module, the last name of the path of its `CREATE`.
fn member_name(path: Option<ast::Path>) -> Option<String> {
    path?.names()?.pop()
}

/// The `IMPORT MODULE` of a probe of the module at `names`, with the alias `m`.
fn import(names: &[String]) -> String {
    let path: Vec<String> = names.iter().map(|name| quote(name)).collect();
    format!("IMPORT MODULE {} AS m;", path.join("."))
}

/// The type of the result of the function `name` of the module at `names` of the kind `kind`,
/// whose parameters are `params`, as the analysis plans a call with a `NULL` of each parameter's
/// type, or `None` for a parameter without a type of its own, such as `ANY TYPE`.
fn function_type(
    analysis: &mut Analysis,
    names: &[String],
    name: &str,
    kind: FunctionKind,
    params: &[(Option<String>, Param)],
) -> Option<String> {
    let mut args = Vec::new();
    for (_, param) in params {
        match param {
            Param::Type { text, .. } => args.push(format!("CAST(NULL AS {text})")),
            Param::Other(_) => return None,
        }
    }
    let call = format!("m.{}({})", quote(name), args.join(", "));
    let operator = match kind {
        FunctionKind::Aggregate => "AGGREGATE",
        _ => "SELECT",
    };
    let probe = format!(
        "{}\nFROM one_row |> {operator} {call} AS value",
        import(names)
    );
    probe_type(analysis, &probe)
}

/// The GoogleSQL type of the one column of the last query of `text`, a chart script that the
/// analysis plans as a file of the project, or `None` when the script has errors.
fn probe_type(analysis: &mut Analysis, text: &str) -> Option<String> {
    let project = analysis.project_mut();
    project.add(PROBE_PATH, FileRole::Chart, text);
    let ty = (project.document(PROBE_PATH))
        .and_then(|document| document.analysis())
        .filter(|analysis| analysis.diagnostics.is_empty())
        .and_then(|analysis| analysis.plan.as_ref())
        .and_then(|plan| match plan.schema().fields().as_ref() {
            [field] => Some(googlesql_name(field.data_type())),
            _ => None,
        });
    project.remove(PROBE_PATH);
    ty
}
