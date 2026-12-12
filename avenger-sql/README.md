# avenger-sql

GoogleSQL pipe queries that build avenger charts, planned onto DataFusion. The mark functions of avenger-chart are aggregate functions, so a query builds a chart of its rows, or one chart for each group with `GROUP BY`, in a `BinaryView` column whose field has the extension name `avenger.chart`:

```sql
FROM penguins
|> AGGREGATE count(*) AS n GROUP BY species
|> AGGREGATE mark_bar(x => species, y => n) AS chart
```

`sql(ctx, text)` plans a script over the tables of a DataFusion session and returns the rows of its last query as a DataFrame. avenger-sql-syntax parses the script, and avenger-sql resolves its names and types by GoogleSQL's rules and plans each statement as a DataFusion logical plan. DataFusion's SQL planner takes no part, and the build of avenger-sql holds no sqlparser. `register(ctx)` adds what the plans of the transforms need to run: avenger-sql's query planner, which plans `impute` and the inputs that a plan reads more than once and runs once, and the optimizer rules that compute cheap shared inputs again and group by the fields of a struct, such as a bin.

## The language

[SPEC.md](SPEC.md) is a short guide to the language. [STYLE.md](STYLE.md) is the layout of scripts, which avenger-sql-syntax's formatter writes. A query is GoogleSQL's pipe syntax, the subset that avenger-sql-syntax parses, with a trailing comma allowed in every comma-separated list. It starts with `FROM`, and its pipe operators are `WHERE`, `SELECT`, `EXTEND`, `SET`, `DROP`, `RENAME`, `AS`, `AGGREGATE` with `GROUP BY`, `GROUPING SETS`, `ROLLUP` and `CUBE`, `ORDER BY`, `LIMIT`, `DISTINCT`, the joins, the set operations, `RECURSIVE UNION`, `IF`, `PIVOT`, `UNPIVOT`, `TABLESAMPLE`, `MATCH_RECOGNIZE`, `WITH` and `WITH RECURSIVE`, and `CALL`. A data script also takes `CREATE RECURSIVE VIEW`, and SPEC.md's "Recursive queries" gives the rules of a recursion. SPEC.md's "Choices of a pipeline" gives the rules of an `IF`, whose branches take the place of the node of avenger-datafusion-if when a scalar condition chooses one, and a `UNION ALL` of arms of a shared input when each row goes to a branch. Expressions include subqueries, `UNNEST`, named windows, and the `WINDOW` clause. A subquery in an item of a pipe `AGGREGATE` reads the rows of its group with `FROM GROUP ROWS`, and SPEC.md's "Rows of a group" gives its rules. The analysis plans such subqueries as a node of avenger-datafusion-group-rows beside the aggregate, joined to its rows by the keys of the groups. A standard `SELECT ... FROM` query isn't in the subset, and its error offers a rewrite to pipe syntax for a simple query. GoogleSQL's other syntax outside the subset, such as DDL and DML statements, gets an error that names it as unsupported.

A script is statements separated by `;`. `DECLARE` and `SET` give script variables, `CREATE TEMP TABLE` and `CREATE TEMP FUNCTION` define names for the statements after them, and `IMPORT MODULE` imports the public functions and constants of a module that the catalog holds. `sql` returns the rows of the last query, after the variables that it reads.

The functions are those of the `library`: GoogleSQL's functions, avenger-chart's marks and compositions, and the transforms of avenger-datafusion-transforms, with avenger-chart's constructors, which only the arguments of a chart function call. Each function declares its forms, with GoogleSQL's types and coercion, and documents itself and its parameters. `library::reference` renders the reference of every function, which notes where a function differs from GoogleSQL. A parameter keeps its name when it is a reserved word of GoogleSQL, as `range` of `scale` does, because the parser reads a word that `=>` follows as an argument's name.

## Data scripts

A project's data scripts register its tables with GoogleSQL's `CREATE EXTERNAL TABLE`, `LOAD DATA`, `CREATE VIEW`, `CREATE TABLE ... AS`, and `CREATE SCHEMA`, as [SPEC.md](SPEC.md) describes. avenger-sql-syntax's `parse_data` reads a data script, and `analyze_data` analyzes it into a `data::DataAnalysis`: each definition, with its name, its kind, whether it is `TEMP`, its ranges, its description, its schema, and the plan of the query of a view or a table, the reads of tables that leave the script, and the errors. A read of a table that an earlier statement of the script defines plans a scan of a `data::ScriptTable`, a placeholder of its definition and its schema, which a loader replaces with the table that it registers. `analyze` analyzes a chart script's own tables of files, `CREATE TEMP EXTERNAL TABLE` and `LOAD DATA ... TEMP TABLE`, with the same code, into `Analysis::definitions`, and a read of one plans a scan of its placeholder too. `catalog::references` leaves out the reads of a table that an earlier statement of the script defines, so a catalog loads only the tables that the script reads from outside it.

`data::FILE_OPTIONS` is the table of the options of files, with each option's type, formats, meaning, and values, and `data::UNSUPPORTED_OPTIONS` the options of BigQuery that a data script rejects. The options of a statement give its `data::Files`: the format, the URIs, and how the files read. `data::uri_kind` tells what a URI names from its text alone: a path relative to the project's data root, one that goes above that root, an absolute path of Unix or Windows, a `file:` URL, or a URL of another scheme. Reading the schema of files is I/O, so a loader collects the files of a script with `data::file_reads` before the analysis, and the catalog gives the table of each with `Catalog::files`. `Catalog::has_schema` tells whether the catalog holds a schema, and `Catalog::definition` gives the place that defines a table and its description. `MemoryCatalog` holds tables of files, schemas, and definitions for tests.

The `project` module holds a project's data scripts together, without I/O. `project::Graph` reads, from the parses of the scripts, the names that each defines without `TEMP` and the names that it reads from the others, including the schema of each table in a schema that it defines, and gives the order that they run in: each after the scripts that it reads, and among those that are ready at once, by path. A path of a table of one name is in the default schema that the host gives, so `orders` and `public.orders` are one name when it is `public`. A name that two scripts define, and a cycle, which blocks its scripts and those downstream of it, are its errors, at the definitions and at the reads. `Graph::downstream` gives the scripts that a change of a script reloads, and `Graph::importers` the scripts that import a module, through their `IMPORT MODULE`s and the imports of those modules in turn, which a change of the module reloads. `project::ProjectCatalog` is the catalog of a project: over a base catalog of the host's tables, it holds the tables, views, and schemas that the scripts' analyses export, each with the place that defines it, the tables of the scripts' files, and the modules, and a lookup finds a script's name before the base's, even when the name has no table after an error.

`data::file_table` builds the table of a `Files` over the object stores of a DataFusion session: a `ListingTable` of the format and options of the files, whose URIs are relative to a base URL that the caller gives, the URL of the project's root at a store that the caller registers, such as `memory://project/`. A URI with a `*` lists the directory before it, up to its last `/` or `\`, with a glob pattern of the names of its files in which `[` and `?` are literal, and a URI that ends with `/` or `\` lists its directory with the format's extension, and neither reads the files of a subdirectory. It reads the first character of the first JSON file that is not empty to tell an array from newline-delimited JSON, and the keys of a Hive layout from the paths under `hive_partition_uri_prefix`. When `WITH PARTITION COLUMNS` has no list, each key takes the type that all its values in the paths have, as BigQuery detects the types of keys: `INT64`, else `DATE`, else `TIMESTAMP`, else `STRING`. The scan of a Hive layout writes an equality of a key and a value as `IN` of the value, since DataFusion spells a prefix of the listing from such equalities, which misses a folder spelled otherwise, such as `month=01` for `month = 1`. It parses no file paths on wasm, where an absolute path is an error. A table without partition columns reads the files that its URIs matched when it was built, each by its URL. The scans of a Hive layout list the files under its prefix, and its listings replace those of the session's cache of listings, which DataFusion keeps by default, so a table built again after its files change lists them as they are. `data::lower` lowers an analyzed data script into a `SessionContext`, in the order of the text: the table of the files of an external table, a `MemTable` of the rows of a `LOAD DATA`, with the rows of an append of `LOAD DATA INTO` added in a new `MemTable`, a `ViewTable` of a view, a `MemTable` of the rows of a `CREATE TABLE ... AS`, and a `MemorySchemaProvider` of a schema. Each scan of a `data::ScriptTable` reads the table of the definition whose rows it sees, so a view over a `LOAD DATA` reads the rows in memory. It registers the definitions that the script exports, each table in place of the tables of the same name without regard to case, and returns them, each with the tables that it replaced, which a loader registers again when it removes the table, or the error of each definition that fails, and then registers nothing. A registration that fails leaves the session as it was. `data::ScriptTables` builds the tables of a chart script's own tables of files in the same way and registers none, and `Analysis::planned_statement` gives the plans of a query that read them in place of their placeholders. `sql` and `sql_with_modules` give an error at each of a chart's statements of files, since their URIs are relative to the root of a project, which runs such a chart.

The cargo features `parquet`, `avro`, and `compression`, which none of the defaults turns on, turn on DataFusion's features of the same names. A data script that reads a format or a compression whose feature a build lacks has an error that names the feature. `parquet` and `compression` build for wasm, and `avro` does not, since DataFusion's Avro reader reads local files through `object_store`'s `GetResultPayload::File`, which `object_store` has only outside wasm.

## Row pattern recognition

`MATCH_RECOGNIZE` finds the runs of rows that match a pattern, as a pipe operator or after a source in `FROM`, with the syntax of [GoogleSQL's `MATCH_RECOGNIZE`](https://github.com/google/googlesql/blob/2026.11.1/docs/pipe-syntax.md#match_recognize_pipe_operator). A pattern variable's condition reads the row, and `PREV` and `NEXT` read its neighbors in the partition. A measure reads aggregates of the match's rows, such as `COUNT(*)`, or of one variable's rows, such as `MIN(dn.price)`:

```sql
FROM prices
|> MATCH_RECOGNIZE(
    PARTITION BY symbol
    ORDER BY day
    MEASURES first(day) AS start_day, min(dn.price) AS low, last(up.price) AS high
    PATTERN (st dn+ up+)
    DEFINE st AS TRUE, dn AS price < prev(price), up AS price > prev(price)
   )
```

The output has one row for each match: the partition columns, then the measures. The clause supports GoogleSQL's subset of SQL:2016. `ALL ROWS PER MATCH`, `ONE ROW PER MATCH`, `RUNNING` and `FINAL`, `SUBSET`, `PERMUTE`, exclusion, and `AFTER MATCH SKIP TO` a variable are errors. avenger-sql behaves as follows where the syntax leaves a choice:

- `MATCH_ROW_NUMBER()` is the row's position in its partition, from 1, so the rows of a second match can be 4, 5 and 6.
- `FIRST` and `LAST` leave out `NULL` values: `FIRST(v)` is the first value of the match's rows that is not `NULL`.
- Rows with equal `ORDER BY` keys have no order of their own. avenger-sql orders them once, and `PREV`, `NEXT` and the matcher read that one order, so a query gives a consistent result. Another engine can order the ties another way.
- A quantifier bound and the option `use_longest_match` are literals, not query parameters, because avenger-sql compiles the pattern when it plans the query.
- A pattern compiles to at most 100,000 instructions, which bounded quantifiers such as `a{50000}` reach. The matcher's cost for each row is at most the size of the pattern's program, so no pattern takes exponential time.
- The clause holds the input's rows in memory, in one task for each group of partitions.
- A clause in a subquery doesn't read the columns of the query around it: a condition or a measure that does is an error, since DataFusion doesn't plan the correlation through the clause.
- Two aggregates that take `ORDER BY` in other orders are an error of DataFusion, and a measure without `ORDER BY`, such as `STRING_AGG(x)`, reads the rows in their order, so `STRING_AGG(x)` beside `STRING_AGG(y ORDER BY y)` is an error. `ARRAY_AGG` takes its own order beside the order of another aggregate.

## Errors

A script with errors returns `ScriptError` as `DataFusionError::External`: the syntax errors of the parse, or else every error of the analysis, each a `Diagnostic` with the range of its text. Its message gives each error with its line and column.

A host that runs the statements of a script that have no error takes an `AnalyzedScript`: the analysis of the whole script, which skips each statement with an error and plans the statements after it, with the errors of the parse. A part of a script is one query with what it reads. `Analysis::planned_statement` plans the part of a query by the range of its statement: its plan, and the values of the variables that it reads, each `DECLARE` and each `SET` before the query of those variables, evaluated in order, and no other variable. A whole script is the part of its last query, which `Analysis::planned_query` plans, so a variable that the last query does not read costs nothing and cannot fail the script. `AnalyzedScript::errors` gives the errors that belong to a part, and a part without one runs:

- The errors of its statement, with the `;` after it.
- The errors of the statements with plans that it reads, in turn, such as the error of a check over the whole script in a `SET` of a variable that it reads. The analysis tells what a statement with a plan reads: the variables whose placeholders its plan holds, and the definitions that the names of its text resolve to.
- The errors of the failed statements that its statements read. A failed statement has no plan, so the rule is by name: a statement reads the last statement before it that defines a temporary table, a temporary function, or a module's alias that its text names, and every `DECLARE` and `SET` before it of a variable that its text names. A failed `SET` leaves its variable at its earlier value, and a failed second definition of a table leaves the first, so the part would run and show a wrong result. A failed statement brings the failed statements that it reads, so a part reports the first cause. A script without errors never uses this rule.
- The errors of the text before it that the parser reads as no statement, which could define or set any name.
- For the part of the value of a cell of a document, the errors of every statement of its cell.

A part reads the script's own tables of files that its plans scan, which `Analysis::part_file_tables` names and `data::ScriptTables::build_more` builds, so a table that no part reads is not built.

`analysis::analyze` returns the same diagnostics with the semantic model of a script, for an editor: the scope of each operator and of each temporary function's body, what each name refers to, the forms of its calls, the type before each `.` of a field access, and its places. A place is a clause or an argument list where the pass plans expressions, such as the condition of a `WHERE` or the arguments of an aggregate, with what it takes: whether it reads columns, aggregates, and window functions, the clause of a `MATCH_RECOGNIZE` that holds it, and the type of its value where the analysis knows it. `Place::takes` tells whether a function can stand in a place, by the rules that the pass reports as errors. `Model::refine_highlights` refines the ranges of avenger-sql-syntax's `highlight` with that model: a name takes the role of its definition, so a script variable or a range variable is no longer a column, a function is a scalar, an aggregate, a window, or a table function, a mark, a constructor, or a transform, and a string that a parameter takes as one value of a set, as `offset => 'normalize'` of `stack`, is an enum value. An editor can show the syntax's classes at once, and the refined ones when the analysis of the same text finishes. [avenger-sql-language](../avenger-sql-language) gives an editor these classes and the rest of its features of a script from one analysis: diagnostics, completion, hover, go to definition, references, rename, signature help, and the outline.

## Mark functions

The library binds the functions of avenger-chart's `functions` feature: the README of avenger-chart describes their names, their parameters, and the kinds of their arguments. In a query:

- A channel argument is an expression of each row, such as `body_mass * 2`. Its column is named after the expression, without the qualifiers of its columns, and keeps the type and the field metadata of the expression. Channels with equal expressions share one column.
- `NULL` leaves the channel unset, so an omitted parameter and `NULL` mean the same thing. A `NULL` in a channel function leaves the channel unset too. In `datum` or `value`, a `NULL` is a value of GoogleSQL's type of `NULL`, `INT64`, or of a cast, such as `value(CAST(NULL AS STRING))`.
- The `ORDER BY` of a call is the draw order of its rows, a `WHERE` before the `AGGREGATE` selects them, and `GROUP BY` gives one chart for each group.
- A channel with a scale takes its channel function, as `x => x(body_mass_g, axis => axis(grid => FALSE))` and `color => color(datum('Adelie'), legend => FALSE)` do. A channel function keeps the kind of its value and takes only the options of its channel's encoding, so `x2 => x2(a, axis => FALSE)` is an error at `axis`. A channel function is valid only as the value of the channel of its name.
- A property, `coord`, and an option of a channel function are constants, such as the folded call of a constructor.

Each call binds at planning to an aggregate of its own, which takes only the columns of the call, so an invalid call, such as one without a required channel, fails at planning.

## Format patterns

Every chart of avenger-sql, a mark's, a widget's, or a composition's, names `googlesql` in `number_format_syntax` and `datetime_format_syntax`, with no option to change it. So a `format` pattern on labels, a text mark, or a tooltip field is GoogleSQL's: a `FORMAT` specifier for numbers, such as `%'.2f`, and the format elements of `FORMAT_DATE` for dates, such as `%Y-%m`. A host that draws the charts registers the two `googlesql` providers on its label engine, or evaluation fails with `MissingFormatter`, also for a chart without patterns:

```rust
use std::sync::Arc;

use avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider;
use avenger_format_number_googlesql::GoogleSqlNumberFormatProvider;

let engine = avenger_typst_label::bundled_label_engine()
    .with_number_formatting(Arc::new(GoogleSqlNumberFormatProvider::new()))
    .with_datetime_formatting(Arc::new(GoogleSqlDateTimeFormatProvider::new()));
```

The analysis checks a chart's literal pattern with these providers, by the type of the value that it formats where it knows it, so an invalid pattern is an error at its argument rather than when the chart renders. The formats of GoogleSQL's date and time functions, such as `FORMAT_DATE`, take no check, since they print an element that GoogleSQL doesn't document as written.

`FORMAT` parses and prints its elements with the number provider's engine, which also gives it `*` widths and precisions, `INT64` and `NUMERIC` values that print exactly, and the text of `%s`, `%t`, and `%T`. A literal pattern is checked against the types of its values when the call lowers, with GoogleSQL's messages at the argument that fails, and a pattern from a column is checked when it runs. `tests/format.rs` runs the cases that `tests/data/format_oracle.py` records with GoogleSQL's `execute_query`, with literal arguments and with columns.

## Strings in languages of their own

Some strings of a chart function are in a language of their own: Typst markup, such as a title, and format patterns. `string-arguments.json` lists these arguments in the terms of a call's syntax, for `tree-sitter-avenger-sql`, whose sync script generates its injection patterns from it: each call by the name that a script writes, a function's or a constructor's, each argument by its name or as the first by position, its language, `avenger-typst` or `avenger-format`, whether it holds an array of strings, `within`, the enclosing calls and arguments of a name whose constructors disagree on their arguments, such as the plot's `title` and the tooltip's, and `unless`, the argument whose values make markup plain, every value of a title's `syntax` but `'typst'`, such as `'plain'` and `'plain_lines'`, by the rule of `TEXT_SYNTAX`, which the analysis and the file share. The values are listed, since the predicates of Tree-sitter's queries have no lookahead to test for a value that isn't `'typst'`. The test `tests/string_arguments.rs` builds the file from the library and compares it with the committed one, which a change accepts by copying `tests/output/string-arguments.json`.

## Statistics in channels

A mark call in an item of a pipe `AGGREGATE` takes aggregates in its channels, and the analysis plans it as the staged query that a user could type for it:

```sql
FROM penguins
|> AGGREGATE mark_bar(x => species, y => avg(body_mass_g), color => sex) AS chart GROUP BY island
```

plans as

```sql
FROM penguins
|> AGGREGATE avg(body_mass_g) AS `avg(body_mass_g)` GROUP BY island, species, sex
|> AGGREGATE mark_bar(x => species, y => `avg(body_mass_g)`, color => sex) AS chart GROUP BY island
```

- In a call that holds an aggregate, each channel that holds none is a key, and the call aggregates once for each combination of the operator's groups and its keys. Here the keys are `species` and `sex`.
- A channel that holds an aggregate is a measure. Outside its aggregates, a measure reads only keys, groups, and constants, so `y => avg(body_mass_g) / 1000` is a measure, and `y => body_mass_g + count(*)` is an error, since `body_mass_g` is neither a key nor aggregated. A key of the call's `ORDER BY` is a channel, a group, or an aggregate.
- Each channel's column takes the text of its value as written, with its spaces collapsed, such as `avg(body_mass_g)`, which titles its axis or its legend. A column keeps its name.
- Each such call is a branch of the operator over its input, aggregated to one row for each group, and the branches and the other items join on the groups, with `NULL` equal to `NULL`. The input runs once for all of them.
- An aggregate of an aggregate in one call, such as `SUM(COUNT(*))` without `OVER`, is an error, and so is such a call in an `AGGREGATE` grouped by `GROUPING SETS`, `ROLLUP`, or `CUBE`.
- A channel also takes windows. A window that reads no aggregate runs on the rows, before the aggregate, so its value is a key: `x => bin(body_mass_g)` bins the penguins, `x => NTILE(4) OVER (ORDER BY body_mass_g)` puts each one in a quartile, and `AVG(m - AVG(m) OVER ())` averages the deviations from the mean. A window may read another, as `lump(timeunit(t, unit => 'month'), n => 3)` does. A call without an aggregate that holds a window draws one row for each row of its input.
- In a channel, `bin`, `timeunit`, and `lump` take no `OVER`, and then compute over the whole input of the `AGGREGATE`, so the charts of its groups share their bins, units, and kept categories. `OVER panel` partitions by the operator's groups, so `bin(body_mass_g) OVER panel` gives each chart its own bins. A window that names `panel` adds its own `ORDER BY` or frame, by GoogleSQL's rules of a named window, and the name stands only in a mark's channels.
- The column of `bin`, `timeunit`, or `lump` takes the text of its first argument, so `bin(body_mass_g)` is titled `body_mass_g`. When a column of the call takes the same name, as `color => body_mass_g` would, the lifted value takes its complete text, `bin(body_mass_g)`.
- A window that reads an aggregate, or names `position` or `series`, runs on the aggregated rows, and its channel is a measure: `y => stack(COUNT(*))`, `y => COUNT(*) / SUM(COUNT(*)) OVER panel`, and `color => bin(COUNT(*)).start`. An explicit `OVER` keeps GoogleSQL's meaning, so `SUM(COUNT(*)) OVER ()` reads the aggregated rows of every group.
- A mark call has three windows: `panel` partitions by the operator's groups, `position` by the groups and the keys of the position channels (`x`, `y`, `theta`, and `radius`), and `series` by the groups and the keys of the series channels (`color`, `fill`, `stroke`, `stroke_dash`, `pattern`, and `detail`). Their keys leave out each channel that names one of them.
- A window over one of them that reads the order of its rows, as `stack`, `ROW_NUMBER`, `LAG`, and a frame of `ROWS` do, takes its own `ORDER BY` and then the window's default order, which breaks its ties and orders a window without an `ORDER BY`. `panel` orders by the position keys, then the series, `position` by the series, and `series` by the position keys, each then by the other keys and the measures. `position` orders the series as a stack shows them: when the call's measure is in `y`, the series descend, so that the first entry of the legend is on top. A series ascends by its values, with `NULL` last, as a chart orders its categories by default. The order that a scale's own category fit gives is not read yet. A window that reads no order, or only the peers of its order, such as `SUM(COUNT(*)) OVER series` and `RANK`, keeps its order as written.
- `stack` without `OVER` takes `OVER position`, so `mark_bar(x => island, y => stack(COUNT(*)), color => species)` stacks the species of each island. `stack(COUNT(*)) OVER (position ORDER BY COUNT(*) DESC)` puts the largest count at the bottom, and `offset` applies as for `stack` anywhere.
- A stacked `mark_line`, `mark_area`, `mark_trail`, `mark_polar_line`, or `mark_polar_area`, whose measure is a span or a field of one built from windows over `position`, fills each key that a series of a group lacks with zero before the windows, so the series do not cross.

`avenger_sql::lift(ctx, text)`, or `Analysis::lift` of an analysis, writes a script as the script that its lifted calls plan, as pipe SQL that a user could type: each `AGGREGATE` with a lifted call becomes its stages, one operator to a line, and the rest of the text stays as written, with its layout and comments. It returns the text and the ranges that it wrote, and the printout has nothing more to lift. A call beside other items prints as a `LEFT JOIN` on the groups whose query repeats the operator's input, so the printout computes the input once for each branch, where the plan reads one run of it.

A constructor builds an option of a chart, and only an argument of a chart function takes it: a mark, a widget, a composition, a channel function, or another constructor in them. A constructor is named after the place that it fills, which the argument's parameter gives, so one name builds different messages in different places, as `type => point(...)` is a point scale in `scale(...)` and a point selection in `select(...)`, and `type => log(base => 2)` is a log scale where `LOG(x)` elsewhere is GoogleSQL's logarithm. An argument takes an ordinary value, the constructor named after the argument, as `scale => scale(zero => FALSE)`, or one level down, the constructor of one of that constructor's arguments, as `scale => pin(1000, position => 'low')` is short for `scale => scale(pin => pin(1000, position => 'low'))`. A constructor takes its shorthand by position, as `title('Mass', font_size => 14)` takes the text of `title => 'Mass'`, and every other argument by name. The function of a constructor returns a fragment of its message in a `BinaryView` value whose field has the extension name `avenger.chart.fragment` and the full name of the message as its extension metadata. A call of constants folds to a literal, and its errors, such as an unknown enum name, are errors at its argument. A map takes its projection by name, as `coord => geo(projection => 'mercator')` does, or with its parameters, as `coord => geo(projection => projection('conic_conformal', parallels => [33, 45]), graticule => TRUE)` does, where an array of numbers, such as `rotate => [96, 0]`, is an ordinary SQL array, and `TRUE` draws a graticule or a sphere with its defaults. The named options of a custom projection or a custom scale are a struct, as in `projection(type => custom('healpix', options => STRUCT(4 AS lobes)))`.

## Widgets

The widget functions of avenger-chart's `functions` feature are aggregates in `avenger.controls`: `slider`, `range_slider`, `radio`, `checkboxes`, and `checkbox` build the chart of a widget. A widget of a selection writes a clause of the selection over a column, as a select tool (`avenger.tools.select`) of a mark does, and a widget of a variable sets the variable.

```sql
DECLARE f SELECTION;
IMPORT MODULE avenger.controls.*;

FROM penguins
|> AGGREGATE vconcat(
    range_slider(&f, body_mass_g, id => 'mass'),
    checkboxes(&f, species, id => 'kinds'),
   ) AS controls;

FROM penguins
|> WHERE f
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
```

- The first argument is the widget's target, a selection or a variable of the script by the name of its `DECLARE`, and the second its column, an expression of the rows. The other arguments are named constants.
- Without `domain`, a widget fits its domain to the rows of its `AGGREGATE`: the aggregate summarizes the column, the least and the greatest value for a slider or a range slider and the distinct values for a radio group or a check box list, without nulls. `zero`, `nice`, `pin`, `domain_empty`, and `sort` take what they take in `scale(...)`. A list is an explicit domain, and `domain(summary => ...)` a summary of constants.
- The widget's clause tests the name of its column, or its `selection_field`, which a column that is another expression needs. The analysis records the widget as a writer of its selection, so the checks of selections cover it: the fields of the selection, the ids of `exclude`, and the warning of a widget that fits its domain to rows that its own selection filters.
- A widget's `id` is its id in its chart, and a call without one takes a generated id, as a mark with a select tool does. The id owns the clause of the widget, as the id of a mark or of a layer owns the clauses of its select tools, and a stylesheet selects each part by its id. So the analysis reports, over the whole script, a widget whose id a mark, a `layer`, or another composition has, at the later call. A widget draws in one place of its chart, which the chart's validation checks when a composition builds it. A chart update keeps the clause of a widget whose id the new chart still holds, so a widget keeps its value when its own query runs again.
- A widget of a variable takes a column, to whose values it fits its domain, or a `domain`, and a `checkbox` takes its target alone, as in `slider(&min_hp, horsepower)`, `slider(&bins, domain => [5, 50], step => 5)`, and `checkbox(&show_trend)`. The type of the variable is the type of the value of the kind: the type of the domain for a `slider` and a `radio`, `STRUCT<low T, high T>` for a `range_slider`, `ARRAY<T>` for `checkboxes`, and `BOOL` for a `checkbox`. The analysis passes the variable to the function with its placeholder, so the chart of each run declares the variable in `Chart.variables` with the value that the run binds. The aggregate summarizes the column in the Arrow type of the variable's values.
- The variable of a widget starts from its `DEFAULT`. The analysis reports, over the whole script, a `SET` of the variable, a second widget of another id on it, and a missing `DEFAULT` for a widget other than a `radio`, so a widget in one statement or one Quarto cell checks every other. `Analysis::widget_variables` names the variables that the widgets of a script set, with their types.
- A mark with a select tool or a widget that gives no `id` takes a generated id: its function's name and its number among such calls of the whole script. A host that runs one statement of a script, as one cell of a Quarto document runs, plans it from the analysis of the whole script, so a call has one id in every run.
- A host follows a widget of a variable by a run of the graph of its charts with the widget's value, as avenger-sql-project's `ChartQuery::chart_graph_of` builds the graph: a window keeps the live graph, and a page runs the baked one. The value takes the place of the variable's `DEFAULT`, so each later `SET` and `DEFAULT` that reads the variable is computed from it. A graph takes no value of a variable that no widget of the script sets, and no value of another type than its variable, which no run casts: `analysis::variable_value` is that rule, and `analysis::widget_value` reads the value of a widget from a chart's change. `PlannedQuery::variable_reads` names the variables that the rows of a query depend on, directly or through a `SET` or a `DEFAULT`, where the target of a widget is no read, so a host runs a query again only when a widget sets one of them. The overrides of `Analysis::planned_query` give a variable a value as a debugger does, in place of its `DECLARE` and of each of its `SET`s.
- The chart of a widget has a widget leaf at its root. `hconcat` and `vconcat` place it in a cell, and `layer` moves it into the guide area of the plot of its marks.

## The table of events

The built-in table `avenger.events` holds the events of the pointer and of the keyboard on the charts of a script, one row for each event, in the order of the events. A script reads it as it reads any table, and the path ignores case.

```sql
DECLARE clicks INT64;

SET clicks = (FROM avenger.events |> WHERE type = 'click' |> AGGREGATE COUNT(*));

FROM one_row
|> SELECT FORMAT('%d clicks', clicks) AS label
|> AGGREGATE mark_text(text => label) AS chart
```

| Column | Type | Value |
| --- | --- | --- |
| `seq` | `INT64` | The place of the event among the events, from 1 |
| `ts` | `TIMESTAMP` | The time of the event |
| `type` | `STRING` | `mouse_down`, `mouse_up`, `mouse_cancel`, `cursor_moved`, `cursor_left`, `mouse_wheel`, `key_press`, `key_release`, `click`, `double_click`, `focus`, or `blur`, or `set` in a row of a variable |
| `button` | `STRING` | The button of a press, a release, or a click |
| `key` | `STRING` | The key of a key event |
| `shift`, `alt`, `ctrl`, `meta` | `BOOL` | Whether the modifier key is down |
| `consumed` | `BOOL` | Whether a tool of the chart consumed the input |
| `px`, `py` | `FLOAT64` | The position of the pointer, in pixels from the top-left corner of the chart |
| `mark_id` | `STRING` | The `id` of the mark under the pointer |
| `mark_type` | `STRING` | The name of the mark function that drew the instance under the pointer, as `mark_symbol` |
| `mark_role` | `STRING` | The roles from the root of the chart down to the mark under the pointer, joined by dots, as `boxplot.outliers`, or `NULL` when no node on the path has a role |
| `instance` | `INT64` | The index of the instance under the pointer among the instances of its mark |
| `focused` | `STRING` | The `id` of the focusable component instance or of the widget that has the keyboard focus before the event, or after the move in a row of the type `focus` or `blur`, or `NULL` |
| `variable` | `STRING` | The name of the variable that a row of the type `set` gives a new value, as "The rows of a variable" describes |

A mark with an `id` has a field of its name in three struct columns of the table, `keys`, `inverted`, and `domain`, and a facet with an `id` has one in the struct column `facet`:

```sql
FROM penguins
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => bill_depth_mm, id => 'dots', keys => ['species', 'island']
   ) AS chart;

FROM avenger.events
|> WHERE type = 'click' AND mark_id = 'dots'
|> ORDER BY seq DESC
|> LIMIT 1
|> SELECT keys.dots.species, keys.dots.island, inverted.dots.x
```

- `keys.dots` is a struct of the keys of the mark `dots`, with the names and the types of their columns. It is set in the rows of an event on an instance of the mark, and `NULL` in the others, so one field of `keys` at most is set in a row, and `mark_id` tells which. A mark without keys has no field in `keys`.
- `inverted.dots` is a struct of the position of the pointer through the scales of the mark, with a field for each dimension of its coordinate system: `x` and `y`, `theta` and `radius`, or `longitude` and `latitude`. It is set in the rows of an event in a plot that draws the mark, on an instance or not. A field is a `FLOAT64` for a channel of a numeric column, also behind a bin or an aggregate, a `TIMESTAMP` for a channel of a date, and the type of the column for another. A channel that the mark call does not write is a `FLOAT64`.
- `domain.dots` is a struct of the domains of the scales of the positions of the mark, with a field for each dimension, an `ARRAY` of the type of its field in `inverted`, as `[32.1, 59.6]` for a numeric scale and the categories of a band scale. It is set in the rows of an event in a plot that draws the mark, and in a key row while the instance of the mark has the keyboard focus. A navigation changes the domain from the row after the input that moves it. A dimension without a scale, as a position of a map, is `NULL`.
- In a statement, a struct column has a field for each mark or facet that the statement names in it, in a path such as `keys.dots`, `e.keys.dots.species` behind a range variable or a variable of a pattern, or `keys.dots.*`. A statement that names no mark or facet in a column does not have the column. So the columns of a temporary table are those of its own statement: a statement that reads the table reads the fields that the query of the table names. An `id` that is no identifier takes backticks, as `` keys.`my-mark` ``.
- `facet.panels` is a struct of the key of the facet `panels`, a `facet_row`, a `facet_column`, or a `facet_wrap` call with an `id`: one field, with the name and the type of the column of the key. It is set in the rows of an event in a plot of a panel of the facet, so a plot under a row facet and a column facet sets a field of each. A facet without an `id` has no field. A name in `facet` that is the `id` of a mark is an error, since the fields of a mark are in `keys`, `inverted`, and `domain`.
- The marks and the facets of a read are those of the other statements of the script, above the read or below it. Two marks of one `id` have one field when their keys and their coordinate systems are the same, and are an error at a path that names the `id` otherwise. So are two facets of one `id` whose keys differ in name or in type. A statement with an error gives a read no mark and no facet, and a read that names one of them has an error that says so. Two ids that differ only in case are an error at such a path too, since the name of a field ignores case.
- The log holds the keys and the positions as text, as Arrow casts each value, since the keys and the positions of two marks differ in number and in type. The plan of a read casts the text of each field back to its type, and a text that the type does not read gives `NULL`. A key of a type that no text casts to keeps its text. `Analysis::event_marks` and `Analysis::event_facets` hold the marks and the facets of a script with an `id`, with the types of their fields, and `Analysis::event_reads` the ranges of its reads of the table.

A chart follows the events of its own mark through a name with a declared type. The statement of the read stands above the statement of the mark, and the statement of the mark reads the variable or the table of the read:

```sql
DECLARE picked STRING;
SET picked = (
  FROM avenger.events
  |> WHERE type = 'click' AND mark_id = 'bars'
  |> ORDER BY seq DESC
  |> LIMIT 1
  |> SELECT keys.bars.species
);
FROM penguins
|> WHERE picked IS NULL OR species = picked
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart
```

- The type of a field of a mark comes from the statement of the mark, so the analysis plans that statement before a read that names the mark. Where the statement of the mark reads the result of the read, it needs the type of that result first, which a declaration gives: the type of a `DECLARE`, by which every reader reads the variable, or the column list of a temporary table, as `CREATE TEMP TABLE picked (species STRING) AS ...`.
- Without the declaration, the two statements wait for each other, and the read has an error that names the declaration to add: the `DECLARE` of the variable that the statement of the mark reads, or the temporary table that it reads. A statement of a mark that does not read the result of the read needs no declaration.
- A statement holds no field of its own marks and facets, so a read of the events of a mark or of a facet stands in another statement than the mark or the facet. The declarations and the errors are the same for the statement of a facet as for the statement of a mark.
- The analysis runs over the script in rounds, each over every statement in the order of the text. In a round, a statement that names a mark or a facet whose types the round does not hold waits, as one of a statement below it, or of a statement above it that waits: a variable with a type and a table with columns have their declarations, and a variable without a type and a table without columns define no name, so their readers wait too. The result is the first round in which no statement waits, so a script that names no mark below a read has one round.

- The table has no row before the first event, so a query of it gives no row and a scalar subquery of it gives `NULL`. A `SET` gives the first state of its variable with `IFNULL` or with an aggregate that has a value over no row, such as `COUNT`.
- The catalog's table at the path `avenger.events` is the log of the events, which a host gives: `register_events` makes a log and registers its table in a session, as a project of avenger-sql-project does when it loads, and `LoadedProject::events` gives that log. The live graph of a chart that `ChartQuery::chart_graph_of` builds reads the log, so a host that appends the events of a frame with `ChartGraph::push` runs the graph for the rows of the charts after them. Without a log, the analysis plans a read over an empty log of `avenger_chart::events::schema`, as it plans `one_row`. The log holds columns of text that no script reads, so the plan of a read is a projection of the columns above.
- The schema `avenger` holds the built-in tables, so a `CREATE SCHEMA avenger` of a data script is an error.
- A query of the events can run incrementally, frame by frame of events. avenger-streaming's `split` finds the part of its plan that folds the new events into a kept state: an aggregate, an `ORDER BY ... LIMIT`, or a `MATCH_RECOGNIZE` over stages that read one event at a time. A plan without such a part, such as one with a window function or a join over the events, reads every event again for each frame. The analysis gives it a warning in `Analysis::warnings` for each reason that the split gives. The warning stands at the pipe operator of the reason, or at the read when the reason has no operator, and at the call when the operator is in the body of a component or of a function. Its message states the reason, its help tells what to write in its place, and its code is `DiagnosticCode::Events` with the name of the kind of the reason, such as `window`. A temporary table is part of the plans of the statements that read it, so the warning is of those statements.
- A query that runs incrementally can still have a cost that grows, which `avenger_streaming::hazards` finds: an `ORDER BY ... LIMIT` over the matches that reads them all, a `MATCH_RECOGNIZE` that a pointer move can start or that no row closes, a front that reads a variable which a statement over the events or with a schedule sets, at another place than a lower bound of `seq` or of a timestamp, a lower bound of a front by a variable that each frame sets, a group for each event, and a rest that plans again at each frame. Each has a warning of the same form, with the name of the hazard as its code.
- `Analysis::event_outcomes` gives an `EventRead` for each read of the events in the text: its place, its `EventOutcome` (`Fast`, `Grows`, or `Batch`), the `EventFront` over it when it has one, the variables that its front reads, those among them that it reads only as a lower bound, and the causes of an outcome other than `Fast`. A read in several plans has the worst outcome of them. `EventRead::line` writes the read on one line, as `fast: AGGREGATE front by type` or `batch: window at 2:4`.
- A count of rows from a variable bounds a front when the variable is a constant of the run: no widget sets it, and no statement sets it from the events, on a schedule, or from a variable that changes. A count from a variable that changes gives the reason `limit-not-literal`.

## Variables on a schedule

A `SET` with `OPTIONS (every = ...)` runs again on a schedule while a host keeps the script open, as a window of `avenger view` and a page do. Each query and each variable that reads its variable is computed again when the value changed.

```sql
DECLARE beat TIMESTAMP DEFAULT CURRENT_TIMESTAMP();
DECLARE n INT64 DEFAULT 0;

SET beat = CURRENT_TIMESTAMP() OPTIONS (every = 100);
SET n = n + 1 OPTIONS (every = 1000);

FROM one_row
|> SELECT FORMAT('%d seconds', n) AS label
|> AGGREGATE mark_text(text => label) AS chart
```

`beat` is a clock, which has the time of its latest run, ten times a second, and the time of its `DEFAULT` before the first one. `n` counts the seconds: its `DEFAULT` is where it starts, and each run sets it to one more.

- `every` is `'frame'`, once for each frame that the host draws, or a whole number of milliseconds: a literal more than 0, or an expression, as "Timers" below describes. A period shorter than a frame runs once in about each frame. `OPTIONS` after a `SET` is an extension of GoogleSQL, with the options `every`, `enabled`, `immediate`, and `events`.
- The statement first runs when its first period ends, and then at each period, and at no other time, whatever its value reads: the time, a chance of `RAND()`, a query of a table, or the events. So a `SET` with a schedule that reads `avenger.events` reads the events so far at each of its runs, and no event runs it. A statement of `'frame'` runs at each frame from the first, and `immediate = TRUE` also runs a statement of a period at the first tick.
- Before its first run, the variable has its `DEFAULT`. So a variable that a `SET` keeps fresh takes its first value there, as `beat` above, and a counter holds its `DEFAULT` for its first period.
- The variable keeps its value between the runs. A run reads the values of that time, the value of its own variable among them, so `SET n = n + 1` counts from the `DEFAULT` of `n`, and `SET (height, speed) = (height + speed, speed - 1) OPTIONS (every = 'frame')` steps two variables as one: each value reads the values before the run.
- A value that comes out the same runs nothing that reads it. A statement that is not enabled, as `SET beat = CURRENT_TIMESTAMP() OPTIONS (every = 'frame', enabled = playing)` while `playing` is false, does not run, and its variable keeps its value.
- A variable has one `SET` with a schedule and no other `SET`. The `SET` stands above every read of its variable, so a read above it is an error. A `SET` with a schedule of a selection, and of a variable that a widget sets, are errors.
- A variable without a schedule that reads the variable of a `SET` with one is computed again when that value changes, and when anything else that it reads does, as the events.
- A run that happens once, as `avenger render` and `avenger query` do, is the first tick of the script: it runs each enabled statement of `'frame'` and each enabled statement with `immediate = TRUE`, and no other. So an image shows what a page shows at its first frame, and a variable whose statement waits for its period has its `DEFAULT` there.
- A host runs the schedules through the graph of its charts, as `ChartQuery::chart_graph_of` builds it from `PlannedQuery::schedules`, which holds every statement with a schedule of the script, whether a query reads its variable or its table or not. `PlannedSchedule::every` is an `Every`, a number of milliseconds, each frame, or the plan of an expression, and `PlannedSchedule::enabled` is the plan of a condition. The graph holds the value of each statement, the plans of its options, whether it is enabled, and the start and the length of its period. A host gives it the time of each tick with `ChartGraph::tick`, in which the graph runs the statements that are due, and the file of a baked graph holds the statements, so a page runs them.
- `CURRENT_TIMESTAMP()`, `CURRENT_DATE()`, and `CURRENT_DATETIME()` in a query without a schedule are the time of each run of a live graph. In the file of a baked graph, a query that reads the time and nothing that the page changes keeps the rows of the bake, so a page reads the time through a `SET` with a schedule.

### Timers

The options `every`, `enabled`, and `immediate` make a schedule a timer: one that repeats while a condition holds, starts again when the condition turns true, and takes a new period at each run. A temporary table with a schedule takes the same three options.

```sql
DECLARE fast BOOL DEFAULT FALSE;
DECLARE slow_falls, fast_falls, moves INT64 DEFAULT 0;

SET fast = NOT fast OPTIONS (every = 2500);
SET slow_falls = slow_falls + 1 OPTIONS (every = 1000, enabled = NOT fast);
SET fast_falls = fast_falls + 1 OPTIONS (every = 10, enabled = fast);
SET moves = moves + 1 OPTIONS (every = 100, immediate = TRUE, enabled = fast);

FROM one_row
|> SELECT
     slow_falls + fast_falls AS falls,
     moves,
     slow_falls != avenger.previous.slow_falls
       OR fast_falls != avenger.previous.fast_falls AS fell
```

A piece falls each second, and each 10 milliseconds while `fast` holds. `moves` counts at the tick where `fast` turns true, and then each 100 milliseconds. `fell` is true in the ticks where a timer ran.

- `every` is an expression of an `INT64`, a number of milliseconds, or the literal `'frame'`. A period is computed when it starts, and keeps its length until it ends. A period starts in the tick that enables the statement, and after each run, with the values of that run. So a change of what the expression reads takes effect at the next run, `RAND()` in the expression gives one length for each period, as `every = CAST(1000 + RAND() * 4000 AS INT64)` does, and a statement sets the length of its next period with the value that it gives its variable.
- The statement is due when the time of a tick reaches the start of its period plus the period. The next period starts where the run was due, and not at the time of the frame that ran it, so a period of 1000 milliseconds gives a run each 1000 milliseconds on average. A statement runs once in a tick at most: a tick that comes later than a whole period runs it once, and the periods that passed are left out.
- A period of zero or less is an error of the tick that computes it, which ends there. After a run, the run stands and no period starts, and each tick computes `every` again until it gives a length. A constant that is not a literal, as `every = 2 - 2`, is an expression, so its error comes at the tick. A null period starts no period: the statement does not run, and each tick computes `every` again until it gives a number.
- A period that must change before it ends is two statements, each with its period, which a state enables in turn, as the two falls above. `every = IF(fast, 10, 1000)` on one statement makes the fast fall wait for the end of the slow period.
- `enabled` is an expression of a `BOOL`, `TRUE` by default, and a null counts as false. Each tick computes it, so `RAND()` in it has a new value at each tick. While the condition is not true, the statement does not run: the variable keeps its value, and its plain name and `avenger.previous` give the same.
- A period starts in the tick where the condition turns true. When the condition turns false and then true again, a period starts again, and the time that passed before is not kept.
- A statement first runs one period after the tick that enabled it. A statement without `enabled` is enabled at the first tick of its script. `immediate = TRUE` also runs the statement in the tick that enabled it, as a move at the press of a key and then at each period while the key is down. `immediate` takes `TRUE` or `FALSE`, and no other expression.
- An option is computed at the place of its statement in the tick, as the value of the statement is, and its reads follow the rules of that value. A read of a variable or a table whose statement stands above gives the value or the rows of this tick, so a statement that a state enables runs in the tick where the state changes when the `SET` of the state stands above it. A read of the variable of its own statement gives the value that the variable holds: `enabled = NOT done` on the `SET` of `done` is a statement that runs once. A read of a statement on a schedule that stands below is `avenger.previous.name`.
- An option is any expression of its type, a subquery over a table among them, as `enabled = (FROM pieces |> AGGREGATE COUNT(*)) > 0`. It does not read `avenger.new_events`. An option that fails is a statement that fails: the tick ends there with the error, the statement keeps its value, and the statements above it keep theirs.
- A statement that must know that a timer ran stands below the timer and compares its variable with the value of the tick before, as `fell` above.
- A statement that is not enabled keeps its value, and goes on from it when it is enabled again. A script that starts a state from new writes that in its values, as an `IF` on `state = 'play' AND avenger.previous.state != 'play'` below the `SET` of the state.
- The time is that of the ticks of the host: a condition that turns true between two frames starts its period at the next frame. A host ticks at each frame while the script has a statement with `enabled`, or a period that waits for a number, since the test of a condition is in a tick.

### The rows of a variable

A `SET` with a schedule that has `events = TRUE` in its `OPTIONS` adds a row to `avenger.events` for each new value of its variable. So a query reads the values that the variable had, and reads its changes among the clicks in a pattern.

```sql
DECLARE gap FLOAT64 DEFAULT 0.5;

SET gap = RAND() OPTIONS (every = 1500, events = TRUE);

FROM avenger.events
|> WHERE variable = 'gap'
|> ORDER BY seq DESC
|> LIMIT 3
|> SELECT ts, value.gap
```

- The row has the type `set`, the name of the variable in `variable`, as its `DECLARE` writes it, and the time of the run in `ts`. Its other columns are `NULL` or `FALSE`.
- `value` is a struct column, as `keys` is: in a statement, it has a field for each variable that the statement names in it, in a path such as `value.gap`. The field has the type of the variable's `DECLARE` and holds the new value in the rows of that variable. A variable can take `NULL`, so `variable` tells the rows of a variable, and its field does not.
- Only the variable of a `SET` with `events = TRUE` makes rows. A path in `value` that names another variable is an error: a variable of a schedule without the option, a variable that the script computes, and the variable of a widget make no row. The `SET` stands above the read of its rows or below it.
- A run that gives the variable the value that it has adds no row. The rows of one run of a `SET` of several variables follow the run together, in the order of the variables, so no statement of a tick reads a row of that tick.
- A `SET` with `events = TRUE` can read the events, its own rows among them: it runs at its periods only, and its rows run it at no other time.
- The log holds the value as text, as it holds a key of a mark, so the variable has a type whose text gives the value again: a number, a string, a boolean, a date, or a timestamp. `events = TRUE` for a variable of another type is an error.
- A host adds the rows while a query of its charts reads the events, and a run that happens once adds none. `Analysis::event_variables` holds the variables of a script that make rows, with their types, and `PlannedSchedule::events` tells a host that a schedule asks for them.

## Tables on a schedule

A temporary table with `OPTIONS (every = ...)` holds its rows between the runs of its statement, which a host runs at the ticks of its period, as it runs a `SET` with a schedule. The query of the statement reads the rows that the table held when the tick began, so the table is a state that each run steps.

```sql
DECLARE gravity FLOAT64 DEFAULT 0.5;

CREATE TEMP TABLE balls (id INT64, x FLOAT64, y FLOAT64, speed FLOAT64)
OPTIONS (every = 'frame') AS (
  FROM avenger.previous.balls
  |> SELECT id, x, y + speed AS y, speed + gravity AS speed
  |> WHERE y < 400
  |> UNION ALL (
       FROM avenger.new_events
       |> WHERE type = 'click'
       |> SELECT seq AS id, px AS x, py AS y, 0.0 AS speed
     )
);

FROM balls
|> AGGREGATE mark_symbol(x => x, y => y) AS chart
```

A click adds a ball at the pointer. Each frame moves every ball by its speed and adds `gravity` to the speed, and a ball that passes 400 pixels leaves the table.

- The statement is `CREATE TEMP TABLE name (columns) OPTIONS (every = ...) AS (query)`. `every`, `enabled`, and `immediate` are those of a `SET` with a schedule, as "Timers" above describes them. The rows of a table are no rows of the events, so `events` is an error. The column list is the type of the table for a read above the statement, so the statement takes it, with `AS` and a query, whose rows take the names and the types of the list as those of any `CREATE TEMP TABLE` with columns do.
- The table is the one table of its name: the statement takes no `OR REPLACE` and no `IF NOT EXISTS`, and no other statement creates a table of the name.
- The plain name of the table is its rows of now. A read of it stands below the statement, and a read above the statement, and in the statement's own query, is an error. An option of the statement reads the plain name: the rows that the table holds, which after a run are those of that run.
- `avenger.previous.name` in a `FROM` is the rows that the table `name` with a schedule held when the latest tick began. Any statement reads it, above the table or below it, and the table's own query. In an expression, `avenger.previous.name` is the value that the variable `name` of a `SET` with a schedule had when the latest tick began, which is the first value of the variable before the first tick. The path ignores case, and a name without a schedule there is an error.
- The table has no row before its first run, and `avenger.previous.name` has no row in that run. A table with a period of milliseconds and without `immediate` has no row for its first period, in a page and in an image. While its statement is not enabled, the table keeps its rows. A branch of the query gives the table its first rows, beside the step: a branch that an event guards, as the clicks above, or that a variable guards, as `FROM one_row |> WHERE NOT avenger.previous.started |> SELECT ...` with `SET started = TRUE OPTIONS (every = 'frame')`. The variable keeps the branch to the first run, where a test of the table for no row would give the first rows again when the table loses its last row.
- A tick runs the statements with a schedule that are due, tables and `SET`s, in the order of the script. Before the first one, the host keeps the rows of each table and the value of each variable as those of before the tick. A statement then reads the new rows and the new values of the statements above it by their plain names, and the kept ones through `avenger.previous`. So two tables that read each other through `avenger.previous` step from the same state, whichever stands first.
- `avenger.new_events` has the columns of `avenger.events`, the fields of the marks among them, and holds the events since the latest run of the statement that reads it. The first run of a statement without `enabled` reads every event so far, and each event reaches the statement in one run. A statement gets no event that arrived while it was not enabled: in the tick that enables it, it reads the events that the host pushed for that tick, and none from before. So a statement that a click enables, with `immediate = TRUE`, reads that click, and a statement that must read each event has no `enabled`. Only the query of a table with a schedule, or the value of a `SET` with one, reads it: a read in another statement is an error, as is a read in a temporary table that such a statement reads.
- What reads the table runs again when a run changed its rows, and a run that gives the rows that the table holds runs nothing. A query without a schedule that reads `avenger.previous` runs again when the kept rows or values changed.
- A run that fails ends its tick with its error. The table keeps the rows that it held, the statements below it do not run in that tick, and the statements above it keep their new rows and values.
- A run that happens once, as `avenger render` and `avenger query` do, is the first tick: it runs each enabled statement of `'frame'` or with `immediate = TRUE`, in the order of the script, and a table whose statement does not run there has no row. `PlannedQuery::run_plan` gives the plan of the query over the rows of that run of each table. The rows of before are none there, and the events are those of the log, which has none.
- The plans of an analysis scan stand-ins: `ScheduledRows` for the rows of a table, with its name and its `Tick`, now or before, and `NewEvents` for the events since the last tick. `scheduled_reads` and `reads_new_events` give those that a plan scans, and a host puts its own tables in their place with `replace_held`. `StatementPlan::Table` holds the plan of a table's statement, and `PlannedSchedule::table` holds it for a host, among the `SET`s of `PlannedQuery::schedules`, in the order of the script.
- `ChartQuery::chart_graph_of` builds the graph that holds the rows, and `ChartGraph::tick` steps them. The file of a baked graph holds the statements, and its tables start without a row, so a page steps them from its first run. A window of `avenger view` keeps the rows of a table through an edit of its script while the columns of the table stay the same, with whether its statement was enabled and the period in progress.

## Compositions

The composition aggregates of avenger-chart's `functions` feature compose the charts of the rows of a group, so the data gives the structure, one chart for each row:

```sql
FROM penguins
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, color => species) AS chart
   GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart
```

- `layer_agg(chart)` overlays the plots of the charts of a group, `hconcat_agg(chart)` places them in a row, and `vconcat_agg(chart)` in a column, in the order of the `ORDER BY` of the call, such as `layer_agg(chart ORDER BY k)`. Without an `ORDER BY`, their order is unspecified, as for `ARRAY_AGG`.
- `facet_row(chart, key)`, `facet_column(chart, key)`, and `facet_wrap(chart, key)` lay out the charts by the values of the key, ascending with `NULL` last, or in the order of their first rows in the `ORDER BY` of the call. A facet labels each chart with its value, and its column is the name of the key's column. Two rows of a group with one key value are an error, and a `NULL` chart is an empty cell. A `facet_row` of `facet_column` charts is a grid, whose rows each get a cell for every column.
- The options of a composition are those of its node, by name, such as `max_columns => 2` of a `facet_wrap`, and they are constants, as the properties of a mark are. A `NULL` chart is no child of a layer or a concat, and a composition without children is the empty chart.
- `resolve => resolve(y => 'independent')` gives each child of a concat or a wrap its own scale of `y`, and `resolve(projection => 'shared')` gives its maps one projection. `parts => parts(legend => 'keep')` draws a legend beside each plot in place of one for the concat. `tracks => [200, 400]` sets the length of each child's track along a concat, and a track takes a share of the free length in place of a length, as in `tracks => [track(200), track(share => 2, max => 600)]`, where an array that mixes the two writes `track(...)` for each element.

The scalar functions `layer`, `hconcat`, and `vconcat` compose the charts of a row, the charts that a query writes as columns, so the query authors the structure:

```sql
FROM penguins
|> AGGREGATE layer(
    mark_symbol(x => bill_length_mm, y => bill_depth_mm),
    mark_symbol(x => flipper_length_mm, y => body_mass_g, size => 20),
   ) AS chart
   GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart
```

- `layer(chart, ...)` overlays the plots of its charts, `hconcat(chart, ...)` places them in a row, and `vconcat(chart, ...)` in a column, in the order of the arguments, so the first layer draws first and the first child of a concat is the leftmost or the topmost. A call takes one chart or more, and calls nest, as in `vconcat(top, hconcat(main, side))`.
- The options of a scalar are those of its aggregate, by name, after the charts, such as `hconcat(a, b, gap => 24)`. A `NULL` chart is no child, and a scalar over mark aggregates, such as the `layer` above, composes the marks of each group.

The aggregates of a layer and the concats take the `_agg` names, as GoogleSQL names `STRING_AGG` and `ARRAY_CONCAT_AGG`, because an aggregate and a scalar function cannot share a name. The facets keep their names, since they compose only rows.

## Transforms

`bin`, `stack`, and `timeunit` are window functions, whose options are named arguments, as `bin(body_mass_g, maxbins => 30) OVER ()`. An option is a literal or a parameter, such as a script variable or a query parameter, which stays a placeholder of the plan until it is bound, as `sql` binds the variables, so a plan of a document compiles once and binds each run. The analysis checks a literal at its argument, and the transform checks the value of a parameter when the query runs. The `method`, `flag`, and `partition_by` of `impute` decide the schema of its result, so they take literals.

`lump` keeps the heaviest categories of each partition of its `OVER` clause, or the categories that a condition keeps, and lumps the rest into an Other group:

```sql
FROM catches
|> EXTEND lump(port, weight => sum(tons), keep => row_number() OVER ranked <= 3) OVER (
    PARTITION BY region
   ) AS l
```

Its arguments read three scopes. The category reads each row. `weight`, `COUNT(*)` by default, is an aggregate of the rows of each category. `keep` is evaluated once for each category: like a `HAVING` clause it compares aggregates of the category's rows, and like `QUALIFY` it can use windows over the categories of the partition, which take no `PARTITION BY`. The named window `ranked` orders the categories by weight, the heaviest first. `n => 3` keeps the first 3 categories of `ranked`, in place of `keep`. `other` labels the Other group, and `null_category` keeps the `NULL` category as its own, lumps it into the Other group, or drops its rows from every lump. The result is `STRUCT<value, other, weight, category_count>`.

`impute` is a table function that adds the rows that each group lacks. A pipe `CALL` imputes the rows before it, and `FROM` the rows of a table or a query:

```sql
FROM sales
|> AGGREGATE sum(units) AS units GROUP BY month, region
|> CALL impute(month, [region], units, value => 0, flag => 'imputed');

FROM impute(TABLE monthly, month, [region], units, method => 'avg', frame => [-1, 1])
```

Its arguments name the columns of its input: the key, an array of the group columns, and the column to impute, then named arguments such as `fill_gaps` and `partition_by`. The reference of the library documents each argument of each transform.

The example `sql-chart` shows the chart of a query in a chart app, and `chart-lump` the lumped genres of movies.

## Regular expressions

`REGEXP_CONTAINS`, `REGEXP_EXTRACT`, and `REGEXP_REPLACE` read their patterns as RE2 does, as GoogleSQL's do, and run them on the `regex` crate, whose patterns share RE2's model and most of its syntax. The Perl classes and the word boundaries are ASCII, as in RE2: `\d` is `[0-9]`, `\w` is `[0-9A-Za-z_]`, `\s` is `[\t\n\f\r ]`, without a vertical tab, and `\b` is a boundary between them. A replacement is RE2's rewrite string: `\1` to `\9` are the matches of the groups, `\0` the whole match, and `\\` a backslash, every other character, `$` included, is itself, and another escape, or a group that the pattern lacks, is an error. RE2's own syntax runs too: `\Q…\E` literal text, octal escapes such as `\101`, `\p{^Greek}`, a `{` that starts no repetition, and in a class, `[`, `&`, `-`, and `~` as characters rather than nested classes and set operations, as RE2 reads them. What RE2 rejects is an error with RE2's message: a backreference, an escape that RE2 lacks, a flag other than `i`, `m`, `s`, and `U`, a property name other than `Any`, a general category, or a script, by its exact name, a repetition right after another, a count over 1000, and nested counts whose product is over 1000. `\C`, any byte, is an error too, since a pattern over strings can't match it alone. A pattern from a column compiles once for each distinct pattern. `tests/re2.rs` compares the functions with RE2's own answers, which `tests/data/re2_oracle.py` records with RE2's Python binding: `uv run avenger-sql/tests/data/re2_oracle.py` rewrites `tests/data/re2.jsonl`.

## Plans that bake

The `bake` module is avenger-sql for a plan that bakes, which runs away from the session that planned it, such as in a page. `bake::bake_plan` prepares an unoptimized plan to travel: it puts what its caller gives in place of the placeholder of each script variable, a `bake::Bound`, which is the value of a variable that no run changes, or the placeholder of a variable that a widget sets, whose value each run binds. It then analyzes the plan and simplifies its expressions, which binds each call of a mark, of a widget, and of a composition to the aggregate that holds the call's options as its state. A call whose arguments hold the placeholder of a variable stays the declaration of its function, since a constant of the call can read the variable, as the title of a mark and the first value of a widget's variable do: the session that runs the plan binds the call once a run binds the variable, as the session of the script does. So the plan holds no declaration or constructor of a chart function apart from those calls, which travel through avenger-sql's host. The rest of the optimizer does not run, since a `selected` call names no column until a state binds it.

`bake::baked_session` is the session in which baked plans run: one partition, DataFusion's functions, the scalar compositions, and what `register` adds. `register` also gives a session avenger-sql's host, `bake::host`, through which avenger-chart-datafusion's codec writes the extension nodes of avenger-sql's plans, such as a shared input, the functions of the library and of the transforms, and the declarations of the chart functions, with the constructors, the channel functions, and the markers of their arguments.

The placeholder of a script variable has the name that `analysis::variable_placeholder` gives the name of the variable, so the plans of two scripts that declare one variable, such as two cells of a document, read it by one placeholder, as they read a selection by the placeholder of `analysis::selection_placeholder`.

## Conformance with GoogleSQL

Two kinds of tests compare avenger-sql with GoogleSQL's `execute_query` 2026.11.1. `tests/googlesql_queries.rs` runs pipe queries whose results `execute_query` recorded in `tests/data/googlesql_pipe_*.txt`, and runs in every test run. The ignored test `tests/conformance.rs` runs each query of `tests/conformance/queries.txt` through `sql` and through `execute_query --mode=execute` over the CSV tables of `tests/conformance`, which both read as `STRING` columns and `tables.sql` types, and compares the names of the columns and the rows, or the errors. A difference that `tests/conformance/known.txt` lists, such as a function that the library doesn't map yet, is explained, and any other fails the test. The report is in `tests/output/conformance.md`. The test needs the binary at `scratch/tools/googlesql/execute_query_macos`, and without it skips with a message:

```bash
CARGO_TARGET_DIR=target cargo test --release -p avenger-sql --test conformance -- --ignored
```
