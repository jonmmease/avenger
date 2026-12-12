# avenger-sql-language

Editor features of avenger-sql scripts: diagnostics, semantic highlighting, the outline, folding and selection ranges, go to definition, references, rename, hover, completion, signature help, and formatting.

A `Document` combines parsing and analysis of a script or module. A `Project` adds imports, file schemas and cross-file requests.

```rust
use std::sync::Arc;

use avenger_sql::{analysis::Options, catalog::MemoryCatalog, library::Library};
use avenger_sql_language::{Document, Role};
use datafusion::arrow::datatypes::{DataType, Field, Schema};

let schema = Schema::new(vec![Field::new("species", DataType::Utf8, true)]);
let catalog = MemoryCatalog::new().with_schema(&["penguins"], Arc::new(schema));
let text = "FROM penguins |> WHERE ";
let document = Document::new(
    text,
    Role::Script,
    Arc::new(catalog),
    Arc::new(Library::new()),
    Options::default(),
);
for item in document.completions((text.len() as u32).into()).items {
    println!("{} {:?} {:?}", item.label, item.kind, item.detail);
}
```

## The requests

Each request of a `Document` reads its file alone. A `Project` answers the requests that cross files, by the path of the file and an offset in it, and each of its results names the file that it is in. The other requests of a project's file are those of its `document(path)`.

| Request | Result | In a `Project` |
|---|---|---|
| `diagnostics()` | Syntax and analysis diagnostics, with fixes where available. | Project and document diagnostics. |
| `highlights()` | Token classes refined by semantic analysis. | Semantic highlights for module and local names. |
| `symbols()` | An outline of statements and query operators. | Includes imports and module declarations. |
| `folding_ranges()` | The statements, parenthesized queries, and argument lists that span lines, and the comments that span lines. | |
| `selection_ranges(offset)` | The ranges of the token at the offset and of the nodes around it, innermost first. | |
| `definition(offset)` | The name at the offset and the range that defines it. | Follows imports to a module member and stylesheet paths to files. |
| `references(offset)` | The uses of the definition of the name at the offset, and the name that defines it. | Finds uses in other files. |
| `prepare_rename(offset)`, `rename(offset, name)` | The name that a rename changes, or the reason that it can't, and the edits of the rename. A rename that would add an error, or change what a name refers to, fails. | `prepare_rename(path, offset)`, `rename(path, offset, name)`: a table's name in the statements that create or load it and in every script that reads it, as the edits of each file, and a chart script's own table in the chart alone. The last name of a path changes, so a table keeps its schema. A rename fails when the new name is another table's, of the project, of the host, or a `TEMP` table of a script that reads the table, when a module reads the table, since a rename changes no module, and a table of the host has no rename. Another name renames as in its document, and any rename fails when a file of the project has an error after it that it lacked before, such as a rename of a column that a chart reads. A module's member renames in its module and in each qualified name of it, and fails when another function or constant of the module has the new name. A qualifier renames its import's alias and its uses, and an import without an alias gains one. |
| `hover(offset)` | Documentation and type information for a name or argument. | Includes the defining module. |
| `completions(offset)` | Suggestions with insert and replacement ranges. | Offers imported names and stylesheet paths. |
| `signature_help(offset)` | The forms of the call at the offset, each with the ranges of its parameters, the form that the call takes, and the parameter at the offset. | `signature_help(path, offset)`: a call of a module's member, as its `CREATE` writes its parameters. |
| `formatting()` | The edit that formats the text in the style of `avenger-sql/STYLE.md`, by its role, or none when it is formatted. A statement with an error stays as written. | |
| `on_type(offset, ch)` | The edits after a typed character, as on-type formatting sends them, for `ON_TYPE_TRIGGERS`: on Return, the new line's indentation by `avenger_sql_syntax::indent::depth`, and the emptying of a line of spaces that Return left; on `)`, `]`, or the `>` of `|>` that is the first token of its line, and on the space after the keywords of an operator's clause, as `GROUP BY` or `ON`, or after an `AND` or `OR`, that start the line, the line's indentation; on Return, also the indentation of a closer on the line after the cursor, as between autoclosed brackets. The edits insert or delete spaces at the start of the line, before the cursor, and never insert at the cursor. None inside a string or a comment, for a character in the middle of a line, or when the line has its depth. | |

## Projects

A `Project` holds documents by path. A `FileRole` identifies a script, the cells of a document or a module with its declared path.

The host supplies source text, file schemas and paths. Analysis performs no file I/O.

A module's **member** is a public function, constant, component, schema, view or table of its file, which a script, a cell, or another module reaches by a qualified name after it imports the module: the import's alias, or the last name of the module's path without one, then the member's name, as `weather.warm`. One resolution in the project gives each request: `definition`, `references`, and `rename` take a member before a document's own names, and `hover(path, offset)`, `signature_help(path, offset)`, and `completions(path, offset)` give a member's header, its module and its leading comment, its parameters, and after a qualifier and `.`, its module's public members, and otherwise what the file's document gives. A qualified name in an expression whose qualifier the analysis reads as a column or a range variable is that, not a member, and a `PRIVATE` member, which only its module reads, takes none of them. A module's document has no analysis, so a member's uses in its module are the calls and the names of its name there that the analysis doesn't read as columns or variables.

`add`, `set_texts` and `remove` update the files and their dependents. An imported table can be a view over a private helper in a different file. Only public members are available through the import.

A URI is relative to the project's data root, which holds the files that the project reads. A URI outside the data root has a warning, since another machine may not have its files: an absolute path, of Unix or of Windows, a `file:` URL, or a relative path whose `..` names go above the data root, as `data/../../sales.csv` or `data\..\..\sales.csv`, since `/` and `\` both separate the names of a path.

A `Document` and a `Project` are `Send` and `Sync`. After an edit the project constructs a new document. Use `analysis()` for a script and `module_analysis()` for a module.

A document does no I/O. A host gives it the paths of the files under the project's data root with `with_paths`, relative to that root and separated by `/`, as `sales.csv` or `regions/west.csv`. Completion in a URI offers the paths that extend the value of the string before the cursor by one segment, the directories ending with `/`, and inserts each with the escapes that the string needs. The files that a directory of the statement's format and compression reads come first, as `.csv` for CSV and `.csv.gz` for CSV with `GZIP`, and the other files after them, since a URI of one file reads it whatever its name.

`quote(name)` writes a name as a script writes it, as completion inserts it: as it is when it is a plain name, and in backticks otherwise, or when it is a reserved word, such as `` `unit price` `` or `` `order` ``. Names are case-insensitive, so `PetalLengthCm` stays as it is.

For a file-based editor, use the nearest manifest to determine ownership and roles. `Project::with_modules_root` lets the editor suggest the correct filename when the declaration and import path disagree. Hosts without a modules root still get the name check. The project loader can pass `Analysis::chart_input` to `Loader::read_chart_files` and apply the result to check a chart's own files without running the chart. Ignore results from a previous project or an earlier edit.

## Completion

Completion offers what the grammar takes at the cursor, as avenger-sql-syntax's `expected_at` gives it, filled with the names that the analysis and the catalog know there. The analysis's place at the cursor decides the names and functions: a `WHERE` takes the columns of its input and scalar and window functions, an item of `|> AGGREGATE` takes aggregates and marks but no column by itself, `LIMIT` takes no column, and the functions of `MATCH_RECOGNIZE` stand only in its clauses, by the same rules that the analysis reports as errors. After a named argument, an argument takes only the name of a parameter. A subquery takes the columns and the range variables of the queries that it can read, after its own. Columns of the type that the place expects, such as `BOOL` in a `WHERE`, come first. At the start of an argument, the constructors that its parameter takes come first, under the names that the parameter gives them: the constructor named after the argument, then those one level down, as `scale`, `type`, and `pin` after `scale => `, then the values of the parameter's set, before the other items, and in a string, every value of the set. After `keys.` or `inverted.` in a script that reads `avenger.events`, completion offers the marks of the script that have a field there, and after `facet.` its facets with an `id`, each with the struct of its field, since the column of a statement holds only the marks and the facets that the statement names.

`tests/completion_eval.rs` exercises suggestions at different locations in the sample SQL.

## Positions

Positions and ranges are byte offsets of the text, as in avenger-sql-syntax. A host converts them to its own units: the Language Server Protocol takes UTF-16 positions, or UTF-8 positions with a client that offers them, and a text widget can take characters. A request takes an offset at a character boundary, and an offset past the end reads as the end.

## Known gaps

- The crate has no server of the Language Server Protocol.
- A module's document has no analysis, so it has the requests of its syntax alone.
- The text of a module isn't in a script's document: a module's functions have no definition, and completion offers no module paths and no functions of a module. A `Project` gives a qualified name of a module's member its definition, hover, signature help, completion, references, and rename, and `IMPORT MODULE` the module's file as its definition.
- A project renames tables, not schemas. A URI that matches no file has its error from the host's loader, not from the project.
- The analysis records no use of a temporary function's parameters in its body, of a named window, or of a field after a pattern variable, as `s` in `p.s`. These names have no definition, references, rename, or hover. Completion offers the parameters of a function in its body.
- Every edit analyzes the whole script again.
