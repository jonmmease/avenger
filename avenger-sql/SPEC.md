# avenger-sql in brief

The pipe subset of GoogleSQL, with trailing commas allowed in every comma-separated list, and functions that build avenger charts. This is a short guide for writing avenger-sql. The crate READMEs and `library::reference` hold the details.

## Project files

A file belongs to the nearest `avenger.toml` in its directory or an ancestor. An empty manifest selects the defaults. A nested project owns its own files. The low-level parser and analysis APIs also accept SQL text directly.

| File under the project root | Default interpretation |
| --- | --- |
| `modules/shop/sales.av.sql` | A module beginning with `MODULE shop.sales;`. The path comparison ignores case. |
| `report.av.sql` or `data/report.av.sql` | A script, like every visible `.av.sql` file outside the modules root. |
| `reports/sales.av.qmd` | A document whose Avenger SQL cells form one script. |

The [manifest](../avenger-sql-project/README.md#the-manifest) sets the modules, styles and data roots. A relative URI starts at the data root. The examples below use a host module named `fixture` for sample datasets.

## Scripts

A script is statements separated by `;`. The value of a script is the rows of its last query. A run of a query runs the query with what it reads: an error of a statement that the query reads stops it, and an error of a statement that it does not read does not. `avenger check` reports every error of a script.

```sql
IMPORT MODULE fixture.*;
DECLARE min_mass INT64 DEFAULT 3000;

CREATE FUNCTION kg(g FLOAT64) AS (g / 1000);

FROM penguins
|> WHERE body_mass_g >= min_mass
|> AGGREGATE avg(kg(body_mass_g)) AS kg GROUP BY species
```

- `DECLARE name [type] [DEFAULT value]` declares variables, before any other statement. `SET name = value` and `SET (a, b) = (...)` assign them, except a variable that a widget sets, which starts from its default or NULL and takes no `SET`. A `DEFAULT` is computed once, when the script opens, and a `SET` is computed again when a value that it reads changes, so a `DEFAULT` that reads the events, `avenger.previous`, a variable with a `SET` on a schedule, or a table on a schedule is an error, which `DECLARE picked STRING; SET picked = (...)` avoids. A variable stands in the options of the transforms, as in `bin(x, step => width)`, also when its value is the result of a query, since the plan binds it before the query runs. A run of a query evaluates the `DECLARE` and each `SET` before the query of the variables that the query reads, and no other variable, so a `SET` after the query does not apply to it.
- `SET name = value OPTIONS (every = 1000)` runs the `SET` on a schedule while a window of `avenger view` or a page keeps the script open: every 1000 milliseconds, first when the first period ends, or at each frame with `every = 'frame'`. What reads the variable is computed again when its value changed. The value reads what the value of any `SET` reads, and the variable itself, so `SET n = n + 1 OPTIONS (every = 1000)` counts the seconds from the `DEFAULT` of `n`, and `SET now = CURRENT_TIMESTAMP() OPTIONS (every = 'frame')` is a clock. The statement is the one `SET` of its variable and stands above every read of it. "Statements on a schedule" below describes the options `enabled` and `immediate`, a period from an expression, and a run that happens once.
- `DECLARE name SELECTION [OPTIONS (resolution = 'global' | 'union' | 'intersect')]` declares a selection, which tools and `SET` statements can write. `'intersect'`, the default, selects a row that the clause of every writer selects, so the brushes of several charts and the SQL filters of a panel narrow the rows together. `'union'` selects a row that the clause of some writer selects, and `'global'` holds one clause, which the latest write replaces. A selection's name is a `BOOL` of each row wherever the row's columns are in scope, as `WHERE brush` or `COUNTIF(brush)`, and an empty selection selects every row. `selected(brush, empty => 'none', exclude => 'scatter')` is the same test with options: `empty => 'none'` selects no row while the selection is empty, and `exclude` takes the id of a mark or `SET` statement, or an array of ids, whose clauses the test skips. A selection is not a value: it takes no `DEFAULT`, and it can't stand where a constant goes, be compared, or be computed with. A run binds the state of each selection that its query reads, natively and in a Quarto page, where a query that filters by a selection runs again in the browser, unless it calls a function that the page lacks.
- Every definition in a chart script is local to that script. Give it one name without a schema prefix. Omit `TEMP` and `TEMPORARY`. Only modules declare `PUBLIC` and `PRIVATE` objects.
- `CREATE TABLE t AS (query)` holds one result for all readers. A live chart refreshes the table when an input changes. Two readers of a random value see the same draw. `CREATE TABLE t (columns)` starts empty. A declared column list also lets the analyzer resolve a chart that its own data depends on through event fields.
- `CREATE VIEW v AS (query)` expands the query at each read. The optimizer can push a filter into a view. A materialized table holds all its rows outside the evictable query cache and stops that pushdown. Each table or view needs a distinct name. A view takes neither a column list nor a timer.
- `CREATE TABLE t (columns) OPTIONS (every = 1000) AS (query)` runs the statement on a schedule, as a `SET` with `every` does, with the same options, and the table holds the rows of its latest run between the runs. "Tables on a schedule" below describes it.
- `CREATE EXTERNAL TABLE` and `LOAD DATA {OVERWRITE | INTO}` name a table of files for the statements that follow. An import may precede a `DECLARE` so its default can read an imported table.
- `CREATE [AGGREGATE | TABLE] FUNCTION` defines a function. A parameter takes a type, `ANY TYPE`, `ANY TABLE` or a table function selector or output name. SQL input parameters (scalar, aggregate, window, table-function values and selectors, and component or tool `IN` parameters) also accept open struct bounds `STRUCT<field TYPE, ...>` or `STRUCT<...>` matching any `STRUCT` with at least those named fields; reads, `REPLACE_FIELDS`, and dotted pipe `SET` inside the body are restricted to the declared fields while preserving extra caller fields, and open-struct parameters accept only `DEFAULT NULL`. A table function's body is a query. Pass a relation with `TABLE name` or `(FROM ...)`, or use `|> CALL` to bind the first table parameter. Use `ANY TABLE` for every relation argument. Declare a selector for each field or group of fields the function reads. A parameter of an aggregate function with `NOT AGGREGATE` takes one value for the call: a literal, a variable, a query parameter, or a cast or a negation of one, and any other argument is an error that names the parameter and the function. A parameter with `DEFAULT` and a literal of its type, as `p FLOAT64 DEFAULT 0.5 NOT AGGREGATE`, can be left out of a call, by position at the end or past a named argument, as in `f(1, z => 10)`. A parameter without a default can't follow one with a default, and a table parameter takes no default.
- A parameter takes `OPTIONS (description = '...', values = [...])` last, after its `DEFAULT` and `NOT AGGREGATE`, beyond GoogleSQL. `description` describes it in the editor's hover and signature help. `values` lists the values that it takes, as `offset STRING DEFAULT 'zero' NOT AGGREGATE OPTIONS (values = ['zero', 'normalize', 'center'])`, which the editor completes at the argument of a script's function or of a prelude function: a literal outside them is an error at the argument, as `` `offset` takes one of 'zero', 'normalize', 'center' ``, and the query checks any other argument, such as a variable or a column, when it runs, where `NULL` fails. The values are of the parameter's type, without `NULL` or a repeat, and a default is one of them.
- An argument of a call of a SQL function gives a title to each mark channel of the function's body that shows it, beyond GoogleSQL: the title that the argument takes as a mark's channel, so a column gives its name and another value its text. An argument can be a channel function, as `y => y(body_mass_g, title => 'Body mass (g)', scale => scale(zero => FALSE))`: its parameter takes the function's value, and its `title`, `scale`, `axis`, and `legend` reach the channels that show the value. A channel shows the value of a parameter, of a column of the body whose value shows it, of a parenthesized value, and of the first argument of a call that keeps its scale (`MIN`, `MAX`, `ANY_VALUE`, `AVG`, `PERCENTILE_CONT`, `PERCENTILE_DISC`, `FIRST_VALUE`, `LAST_VALUE`, `LAG`, and `LEAD`, with or without a `WHERE` modifier). A call of another SQL function passes the value on with its title and options. An option that the body's mark sets on the channel wins, and a channel whose value is a call that a mark titles by its first argument, as `bin(v)`, takes the title alone. In an argument, `datum(...)`, `value(...)`, `band_position`, `band_level`, and `selection_field` are errors, and so are an option that a channel that shows the value does not take, as `axis` on `color`, and options that no channel takes. A `NULL` argument, and a parameter that a call leaves out with a `NULL` default, leave unset each mark channel that shows the value, as a `NULL` in a mark's own channel does, so the stylesheet styles it, and a `NULL` argument takes no options. A function of the script hides a channel function of its name in an argument.
- `CREATE FUNCTION f(params) OVER w AS (...)` defines a window function, beyond GoogleSQL, and "Window functions" below describes it.
- `CREATE COMPONENT` and `CREATE TOOL` define a component (a standalone view or a control in `controls => [...]`) or a tool (a plot overlay in `tools => [...]`), beyond GoogleSQL, with state that they keep, which "Components" below describes.
- `IMPORT MODULE path [AS alias]` imports the public functions, components, and constants of a module that the catalog holds, which the scope reads as `alias.name`, and the alias is the last name of the path when the import has none. `IMPORT MODULE path.name [AS alias]` imports one public function, component, or constant of the module, which the scope reads by its name or its alias alone. `IMPORT MODULE path.*`, beyond GoogleSQL, imports all of the public functions, components, and constants of the module by their names alone, and takes no alias. A module starts with `MODULE path;` and holds `CREATE PUBLIC` or `CREATE PRIVATE` functions, components, and constants, and its imports. The path of the statement is the path that an import finds the module by, without regard to case: in a project, the path of its file under the modules root, so that `modules/shop/sales.av.sql` starts with `MODULE shop.sales;`. An import of a module whose statement names another path is an error. `PRIVATE` keeps an item in its module, so a module takes no `TEMP`.
- A module's `IMPORT PUBLIC MODULE path.name` or `IMPORT PUBLIC MODULE path.*`, beyond GoogleSQL, also gives the names that it binds to the module's importers, as the module's public items. A public import of a whole module is an error.
- A script and a module's function read the functions and constants of their own scope by their names alone, the private ones of a module included, and those of the scope's imports by the names that the imports bind. A name of the scope's own hides an import of all items, and an import of one item hides one of all items. A name that two imports of all items bind is an error where the scope reads it, unless both reach the same item, and an import of one item with the name of a function or a constant of the scope is an error. They read nothing else of another module: not the imports of an imported module, apart from its public imports, not its private items, and not the functions, variables, tables, or columns of the script that calls a module's function. A module's statements hold in any order, so a function calls a function or reads a constant that comes later in its module, and an `IMPORT` can follow the functions that read it. A function or a constant that reaches itself again through its calls and reads is an error. The aliases of the imports of one scope differ, a module's constants have names that differ from each other and from those aliases, and a module defines each function once. A `MODULE` statement and a module's `CREATE FUNCTION` take `OPTIONS (allowed_references = 'builtin')`, which is this scope, and no other value.
- Query parameters are `@name`.
- `OPTIONS (description = '...')` describes a definition, and an editor shows the description on its names: after the name of `MODULE`, a function's `RETURNS` or body, a parameter, a `DECLARE`'s type, as `DECLARE k INT64 OPTIONS (description = 'The least mass') DEFAULT 1`, and the value of `CREATE CONSTANT`. A `DECLARE` other than a selection's and a `CREATE CONSTANT` take `OPTIONS` beyond GoogleSQL. `description` is their one option, and a selection's other option is `resolution`.
- A function's `OPTIONS (examples = [(query, result), ...])`, beyond GoogleSQL, gives examples of its calls, which `avenger docs` shows for a function of the prelude: each a query, and the rows that it returns as text, a line of the column names and a line of each row with its cells separated by ` | `.

## Selection writers

A script can assign a predicate to a selection. Each `SET` statement owns one clause.
A second `SET` adds its own clause and leaves the first writer in place.
The field in the predicate names a column of the rows that read the selection.
The other operands are scalar expressions in scope at the statement, including scalar subqueries.

```sql
DECLARE picked SELECTION;
SET picked = grams BETWEEN 3500 AND 4500 OPTIONS (id = 'mass');
SET picked = mm >= 190 AND mm < 206 OPTIONS (id = 'fin');
FROM one_row |> SELECT 4000 AS grams, 200 AS mm |> WHERE picked
```

| Predicate | Effect |
|---|---|
| `x = v` or `v = x` | Match one value. A NULL operand matches nothing. |
| `x IN (a, b)` or `x IN UNNEST(values_array)` | Ignore NULL elements. An empty list of candidates matches nothing. |
| `x < v`, `x <= v`, `x > v`, `x >= v` | Compare a field and a scalar in either order. Preserve strict endpoints. |
| `x BETWEEN lo AND hi` | Include both endpoints. A NULL or reversed bound matches nothing. |
| `p AND q` | Require both conditions. Parentheses can group terms. The tightest bound on each side wins. |
| `IF(test, predicate, NULL)` | Evaluate the predicate only when the scalar test is true. False and NULL clear this contribution. |

Each `SET` can clear only its own clause. The analyzer rejects `SET picked = NULL`.
To clear the mass filter when `enabled` is false or NULL, use
`SET picked = IF(enabled, grams BETWEEN 3500 AND 4500, NULL) OPTIONS (id = 'mass')`
in place of the original `mass` statement. With `intersect`, the `fin` filter still applies.
The comparison in `SET picked = grams = NULL` keeps the clause active and matches no rows.

A reader can skip the mass constraint with `selected(picked, exclude => 'mass')`.
If the selection has clauses and the reader skips them all, every row passes.
`empty => 'none'` applies when the selection itself has no clauses.

Use a unique, nonempty string literal without dots for `id`. IDs ignore case. An unnamed writer gets
`set_picked` for `picked`, then `set_picked_2` and so on, skipping reserved names.
Under `global`, a changed SQL clause can replace a native brush. An unchanged clause
does not reclaim the selection after a gesture. When several clauses change together,
the last writer in script order wins.

A writer reads scalar and table values at its position. All output queries and mark
restyles see the resulting selection, even in earlier cells. A variable, table or writer
cannot depend on a selection that SQL writes in the same pass. Scalar subqueries can
read independent native selections. To update a clause on a schedule, schedule its input.

```sql
DECLARE cutoff INT64 DEFAULT 1;
DECLARE picked SELECTION;
SET cutoff = MOD(cutoff, 5) + 1 OPTIONS (every = 1000);
SET picked = score >= cutoff;
FROM UNNEST([1, 2, 3, 4, 5]) AS score |> WHERE picked
```

Each reader needs the fields of the clauses it uses. A restyle needs those fields on
the mark items. Use the same column spelling across readers.
Operands must convert losslessly to the field type. Numeric literals
can use any exact representation, so `3500` works for a `FLOAT64` field.
Materialize a computed field as a named column before testing it. Use `IN` for
alternatives on one field. Writers do not support general `OR`, negation, tuples,
`IN` subqueries, multiple assignment or direct scheduling.

## Tables and views in modules

A module declares each schema, table and view as `PUBLIC` or `PRIVATE`. An importer sees only public definitions. Each parent schema must exist in the same module. A public item needs public parents. A definition can use a private helper or one declared later. A cycle is an error.

`modules/shop.av.sql` can contain the following definitions.

```sql
MODULE shop;
CREATE PUBLIC SCHEMA monthly;
CREATE PRIVATE EXTERNAL TABLE sales
OPTIONS (format = 'CSV', uris = ['sales/*.csv']);
CREATE PUBLIC TABLE monthly.totals AS (
  FROM sales |> AGGREGATE SUM(amount) AS total GROUP BY region
);
CREATE PUBLIC VIEW recent AS (FROM sales |> WHERE month > 6);
```

A script can write `IMPORT MODULE shop; FROM shop.monthly.totals`. It can also import `shop.monthly AS m` and read `m.totals`, import `shop.monthly.totals AS t` and read `t`, or import `shop.monthly.*` and read `totals`. Only one interpretation of a path can match. A local definition takes priority over an import. An explicit item takes priority over a wildcard.

A module can re-export a public table, view or schema. For example, `IMPORT PUBLIC MODULE shop.monthly AS sales;` gives callers access to `sales.totals` through the importing module. A public wildcard import forwards all public items in that scope. The original module still owns the table and its rows.

A view expands in its module's scope when a query reads it. The first successful scan of a query table stores all rows in memory for the loaded project. Concurrent readers share that scan. A reload starts a new generation. A module table cannot use a schedule, variable, selection or event stream. Use a private external table and a public query table to share a snapshot of a file. `LOAD DATA` belongs in a script.

## Stylesheets

`IMPORT STYLESHEET 'brand.css';` adds a sheet from the styles root. `IMPORT STYLESHEET 'std:base.css';` adds a standard sheet. The default comes first. Imports follow in statement order, including repeated imports. Command-line overrides follow the imports. Mark options take precedence. An `@import` inside CSS resolves relative to its containing file.

The statement takes a string literal in a script or a Quarto cell. All cells of one document share the cascade, so an import in the last cell can style the first chart. A module or component cannot import a stylesheet.

## File tables

- `LOAD DATA INTO t` creates `t`, or appends to a `t` that an earlier `LOAD DATA` or `CREATE TABLE ... AS` of the script creates. `LOAD DATA OVERWRITE t` creates `t`, which no earlier statement of the script defines.
- The options of files, in an external table's `OPTIONS (...)` and in `FROM FILES (...)`: `format` (`CSV`, `NEWLINE_DELIMITED_JSON` or `JSON`, `PARQUET`, `AVRO`, `ARROW`) and `uris` are required. CSV files take `skip_leading_rows` (0 or 1), `field_delimiter`, `quote`, `null_marker`, and `allow_quoted_newlines`, CSV and JSON files take `compression` (`GZIP`, `BZIP2`, `XZ`, `ZSTD`), and `hive_partition_uri_prefix`, the path of a directory, goes with `WITH PARTITION COLUMNS`. Without a list, `WITH PARTITION COLUMNS` reads the keys of the paths after the prefix, as `year=2025/month=01/`, each of the type that all its values have, as BigQuery detects them: `INT64`, else `DATE`, as `2025-01-31`, else `TIMESTAMP`, as `2025-01-31 16:00:00+00`, else `STRING`, so `month=01` is the `INT64` 1. `description` is an option of the table, in the `OPTIONS (...)` of `LOAD DATA`, a view, a table, or a schema. Other options of BigQuery's are errors.
- A column of a column list or of `WITH PARTITION COLUMNS (...)` takes `OPTIONS (description = '...')`, as `(region STRING OPTIONS (description = 'The sales region'))`, and `ALTER TABLE t ALTER COLUMN c SET OPTIONS (description = '...'), ...` describes the columns of a table without a column list. `ALTER VIEW v ALTER COLUMN c SET OPTIONS (...), ...` describes the columns of a view, such as a column that the view's query computes. Each goes after the statement that defines its table or view in the same script and before the first statement that reads it, and `description = NULL` removes a description. Neither takes another action, and `ALTER TABLE` of a view and `ALTER VIEW` of a table are errors. A query keeps the description of a column that it reads, through a rename, a join, a key of `GROUP BY`, a pipe `WITH`, a column list, and a view, and a set operation and a pipe `CASE` keep a description that every input gives. A computed column, an aggregate, `|> SET` of the column, and a recursive query have none.
- A column's `OPTIONS` also take the options of a chart, beyond BigQuery: `title`, a string, and `scale`, `axis`, and `legend`, each a value that the option of a channel function takes, as `(amount FLOAT64 OPTIONS (title = 'Amount', scale = 'log', axis = axis(grid => FALSE)))`. Each value is a constant, so a variable or a query parameter in one is an error. `ALTER COLUMN ... SET OPTIONS` sets them as it sets a description, and `NULL` removes one. A query keeps them as a SQL function's body keeps the record of an argument: through reads, renames, joins, keys of `GROUP BY`, views, a column list, whose own options win, the calls that keep their scale, and a set operation or a pipe `CASE` whose inputs agree on them. A mark channel that shows the column takes each option that its channel function takes, as its own, and skips the rest, as `axis` on `color`. The mark's own options win, and so do the options of an argument of a SQL function. Their style fields rank as a mark's own do: above a project's stylesheet, and below its `!important` rules. A column of a table with a schedule takes only a description.
- A URI is a path or a `file:` URL with one `*` at most, and a URL of another scheme is an error. A path separates its names with `/` or `\`, and `?` and `#` are characters of its names, while a `file:` URL follows the syntax of URLs, so a `?` or a `#` in it starts its query or its fragment. The loader reads a relative path from the project's data root, `data` by default, wherever the file that writes the URI is, and decides whether it reads an absolute path, a path above that root, or a `file:` URL. The `*` matches any text in the name of a file in the directory before it, so no `/` or `\` follows it, and `[` and `?` are characters of the name. A URI that ends with `/` or `\` reads the files of its directory with the format's extension, as `.csv` or `.csv.gz`. Neither reads the files of a subdirectory. A URI that names a directory without a `/` or `\` at its end is an error, as is a URI that matches no file. A table without a column list takes the schema of its files: the first rows of the first CSV or JSON file that is not empty name and type its columns, the first row of a CSV file names them, and a JSON file whose first character is `[` is an array of objects. `null_marker` other than `''` is an error, since DataFusion's CSV reader reads only an empty field as null.

A script can read files directly with `CREATE EXTERNAL TABLE` and `LOAD DATA INTO` or `LOAD DATA OVERWRITE`. These definitions belong to the script. File paths start at the project data root.

```sql
CREATE EXTERNAL TABLE orders
OPTIONS (format = 'CSV', uris = ['orders/*.csv']);

FROM orders
|> AGGREGATE mark_bar(x => region, y => SUM(amount)) AS chart
```

## Paths and `INFORMATION_SCHEMA`

- Only ad hoc `avenger query` SQL can read a full path such as `shop.monthly.totals` without an import. A project name labels the project. It adds no prefix to a table name.
- `avenger tables` lists public relations. `avenger schema shop.monthly.totals` lists their columns. `FROM INFORMATION_SCHEMA.TABLES` lists all public tables and views and `FROM shop.INFORMATION_SCHEMA.TABLES` selects one module. The catalog column holds the module path. The schema column holds the schema within that module, or an empty string for a top-level item.
- `INFORMATION_SCHEMA` is available to command-line query text. Scripts and `query -f` use imports.
- The tables leave out BigQuery's columns of times, storage, locations, clones, snapshots, replicas, change history, collation, rounding, embeddings, identities, defaults, clustering, governance, policies, and security, and the columns that BigQuery always gives `NULL`: `schema_owner`, `default_collation_name`, `check_option`, `parameter_mode`, `parameter_default`, and `is_aggregate`. `is_deterministic`, `security_type`, and `connection` of `ROUTINES` are left out too. Views of what avenger lacks, such as `MATERIALIZED_VIEWS`, `PARTITIONS`, constraints, privileges, and jobs, do not exist.

## Quarto documents

The `{avenger-sql}` cells of a Quarto document (`.av.qmd`), in order, are one chart script. A cell reads what the cells before it define: temporary tables and functions, imports, variables, and tables of files. Each cell can start with `DECLARE`s, as a block of GoogleSQL can, and no statement spans two cells.

````markdown
```{avenger-sql}
IMPORT MODULE fixture.*;
CREATE TABLE heavy AS (FROM penguins |> WHERE body_mass_g >= 4500)
```

```{avenger-sql}
#| label: fig-heavy
DECLARE limit_g INT64 DEFAULT 6000;
FROM heavy
|> WHERE body_mass_g < limit_g
|> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart
```
````

- A cell's value is its last query, and a cell without a query, such as the first above, has none. A cell's value runs as a part of the document's script: its query with what the query reads, in its own cell and in the cells before it. An error of a statement that it reads stops it, and so does an error of another statement of its cell, and text before it that is no statement. An error of a statement of another cell that it does not read does not stop it.
- A cell's leading `#|` lines are its options, a YAML block: avenger reads `label`, `eval`, `fig-width`, `fig-height`, `fig-format`, `fig-dpi`, and `out-width`. A cell with `eval: false` is not part of the script. A chart takes the width of its page, a cell or a document narrows it with `out-width`, and a document with `static: true` in its block `avenger` shows images at their natural sizes.
- A target names a cell's value as `report.av.qmd#NUMBER` or `report.av.qmd#LABEL`, and a statement as `report.av.qmd:LINE`.

## Queries

A query starts with `FROM` and continues with pipe operators. `SELECT ... FROM` and a standard `WITH` are errors that suggest the pipe form. The built-in table `one_row` has one row and no columns, for a query that needs a row and no data, as in `FROM one_row |> AGGREGATE slider(&bins, domain => [2, 40]) AS controls`. A table of the same name takes its place.

```sql
IMPORT MODULE fixture.*;
FROM orders AS o JOIN customers AS c USING (customer_id)
|> WHERE o.total > 0
|> EXTEND o.total * 0.2 AS tax
|> AGGREGATE sum(total) AS revenue, count(*) AS n GROUP BY region
|> ORDER BY revenue DESC
|> LIMIT 10
```

- Pipe operators: `WHERE`, `SELECT`, `EXTEND`, `SET`, `DROP`, `RENAME`, `AS`, `AGGREGATE ... [GROUP [AND ORDER] BY ...]` (with `GROUPING SETS`, `ROLLUP`, `CUBE`), `ORDER BY`, `LIMIT ... [OFFSET ...]`, `DISTINCT`, `JOIN` and its kinds, `UNION`/`INTERSECT`/`EXCEPT` (with `BY NAME` or `CORRESPONDING`), `RECURSIVE UNION`, `IF`, `PIVOT`, `UNPIVOT`, `TABLESAMPLE`, `MATCH_RECOGNIZE`, `WITH` and `WITH RECURSIVE`, and `CALL` of a table function.
- A SQL table function infers its output from the query for each call. An explicit `RETURNS TABLE<name type, ...>` requires the same columns in order, matching names case-insensitively. The declaration sets the output spelling and types. Assignment conversions apply even when the query returns no rows.
- In `FROM`: tables, `(query)`, joins in parentheses, `UNNEST(...)`, table function calls such as `f(TABLE t, 3)`, `LATERAL`, and `WITH OFFSET`.
- `WITH(dx AS x - cx, dy AS y - cy, dx * dx + dy * dy)` names values inside one expression. Each binding runs once per row in declaration order, including unused bindings. A skipped branch skips the scalar bindings of its `WITH`. Subqueries inside those bindings may still run. A local name shadows an outer name only after its initializer. Reading two bindings of the same name in one list is ambiguous. A local can occur in the final projection of an otherwise uncorrelated scalar subquery. It cannot be captured by an aggregate or window argument. An entire `WITH` can be an argument, as in `SUM(WITH(x AS n + 1, x * x))`.
- A scalar subquery returns `NULL` for no rows and fails at run time for more than one row. A correlated scalar subquery, an `ARRAY` subquery or a projected `EXISTS` can match an inner column to an outer value by equality. A subquery can read columns from the immediately enclosing query. To expand an array column, use `CROSS JOIN UNNEST` in the query that supplies the column. Use `LEFT JOIN UNNEST` to keep rows with empty arrays. For a correlated `ARRAY` subquery, rank and filter the rows per key before collecting them if you need a limit. A filter `EXISTS` without a limit can also compare a range. Compute a correlated value in an earlier pipe `EXTEND` before using it in an aggregate or window call. A subquery can run even in an unchosen branch of `IF` or `CASE`. A filter may evaluate a full batch of rows before a later `LIMIT` takes effect.
- Use `IN (FROM ...)` and `NOT IN (FROM ...)` in filters, `SELECT`, `EXTEND` and pipe `SET`. For example, `FROM players |> EXTEND id IN (FROM selected_players |> SELECT id) AS highlighted` keeps every player, even when several rows match. The subquery must return one column. In a projection, the subquery cannot read outer columns. Avenger collects the candidates and scans them for each outer value, so this works best for small sets. An empty result gives false for `IN`, even for a null probe. A match gives true. Otherwise a null comparison gives null. `NOT IN` preserves null.
- For `IN UNNEST(array)`, a null or empty array gives false even for a null probe. A match gives true. Otherwise a null probe or null candidate gives null, and all other misses give false. `NOT IN` reverses true and false and preserves null.
- A date, time, datetime or timestamp can match an inferred array of string literals in `IN UNNEST` and `NOT IN UNNEST`. For example, `day IN UNNEST(['2025-01-01', '2025-01-02'])` checks a date. A declared `ARRAY<STRING>` keeps its type.
- For a decimal probe and an inferred array of floating literals, Avenger first builds the array as `FLOAT64` and then converts its values to decimals. A scalar floating literal facing a decimal array retains its original digits. A declared `ARRAY<FLOAT64>` keeps its type.
- Struct equality and membership compare fields by position, including nested structs. Field names can differ. For example, `STRUCT(1 AS x, 2 AS y) IN UNNEST([(1, 2), (3, 4)])` is true. The field counts must match and the types at each position must be compatible. A pair of unequal fields makes equality false. Otherwise a null comparison makes equality null.
- `REPLACE_FIELDS(s, 1 AS a, 'y' AS b.d)` returns a struct with the named fields updated. Paths are case insensitive and cannot overlap. A null input gives null. Traversing a null parent is an error. Use `IF(s.b IS NULL, s, REPLACE_FIELDS(s, 'y' AS b.d))` to keep the original struct in that case. The `SAFE.` prefix does not apply.
- Expressions are GoogleSQL's: subqueries, `EXISTS`, `IN`, `CASE`, `CAST` and `SAFE_CAST`, `EXTRACT`, intervals, `ARRAY` and `STRUCT` literals, typed literals, window functions with named windows and a `WINDOW` clause, and `SAFE.` calls. `IS_NAN(x)` tests a `FLOAT64` for NaN, and `ERROR(message)` fails the query with its message when it runs for a row, so a branch of an `IF` or a `CASE` that no row takes does not fail.
- Names are case-insensitive. Quote a name that is a reserved word, or has dashes outside a table path, in backticks.
- An `INTERVAL` measured in years, quarters or months counts calendar months. Weeks through microseconds measure fixed durations. In comparisons, membership, grouping and ordering both sides must use the same family. For example, `INTERVAL 1 DAY = INTERVAL 24 HOUR` is true. Avenger rejects `INTERVAL 1 MONTH = INTERVAL 30 DAY`, where GoogleSQL treats a month as 30 days. The units count even for zero. To compare calendar effects, add each interval to the same reference date. January 31 plus a month ends on February 28 in 2025, while 30 days reaches March 2.
- Values can combine both families, including in `CASE`, arrays and arithmetic. Such values and intervals of unknown units support arithmetic and display but cannot serve as comparison keys. A variable declared with a concrete interval default keeps its family. A bare `INTERVAL` without an initializer and a typed routine parameter have unknown units. Dividing calendar months can turn fractional months into days at 30 days per month, so the result always has general interval type.
- Arrow output uses `Interval(YearMonth)`, `Duration(Microsecond)` and `Interval(MonthDayNano)` for calendar, fixed and general intervals. A fixed interval must be an exact number of microseconds. Its text uses whole days and a signed remainder, so `INTERVAL 24 HOUR` prints as `0-0 1 0:0:0`. `FORMAT('%T', value)` preserves the family in a typed literal.
- A call can name its arguments, as in `f(x, step => 2)`. A parameter keeps its name when it is a reserved word, as `range` of `scale` does, by two rules beyond GoogleSQL. A word that `=>` follows is an argument's name, reserved or not. `SELECT` and `INTERVAL` that `(` follows are calls, as `select(...)` and `interval(...)` are, except that `INTERVAL (x) DAY` is an interval literal, since a date part follows the parentheses.
- The `WHERE` modifier of an aggregate selects the rows that it reads, after its arguments, as `SUM(v WHERE v > 1)` or `COUNT(* WHERE region = 'east')`, with `OVER` too. The condition is a `BOOL` of each row, which calls no aggregate and no window. In the `MEASURES` of a `MATCH_RECOGNIZE`, the arguments of an aggregate choose its rows, those of a pattern variable or of the match, and its condition reads the columns of those rows without a pattern variable, as `ARRAY_AGG(b.x WHERE x < 5)`. A scalar function, `selected`, a window function such as `LAG`, a SQL function, a widget, `FIRST` and `LAST` of `MATCH_RECOGNIZE`, and a `PIVOT` expression take no modifier.
- GoogleSQL's syntax outside the subset, such as DDL and DML statements, is an error that names it as unsupported.

## Chained function calls

A dot passes a value to a function as the first positional argument. The following expressions both trim a name, convert it to uppercase and take its first three characters.

```sql
FROM UNNEST(['  Alice  ', ' Bob ']) AS name
|> SELECT (name).TRIM().UPPER().LEFT(3) AS badge,
          LEFT(UPPER(TRIM(name)), 3) AS same_badge
```

Parenthesize the input when it is a column, variable, field path or number. A bare path like `scores.normalize(x)` names a function in a module. A parenthesized function name also makes the call unambiguous, as in `x.(scores.normalize)()`. Use parentheses around a multi-part function name such as `(x).(SAFE.SQRT)()`. SAFE covers just that call.

Normal argument and scope rules apply, including lambda arguments, named options, aggregates and windows. Write `(score).COUNT(DISTINCT)`, `(score).ARRAY_AGG(ORDER BY score DESC LIMIT 5)` or `(score).SUM() OVER ().ABS()`. The input must fill an ordinary value parameter. Use the original syntax for special forms such as CAST, EXTRACT and REPLACE_FIELDS, selection names in selected, and writable targets.

### APPLY

`APPLY(value, x -> expression)` evaluates the value once and gives it a local name. This can make a formula easier to read when several terms use the same intermediate result.

```sql
FROM UNNEST([STRUCT([2, -1, 3] AS scores)])
|> SELECT (scores)
     .ARRAY_FILTER(x -> x > 0)
     .ARRAY_SUM()
     .APPLY(total -> total * total + total) AS score
```

The lambda takes one parameter. Both arguments are positional. The body can read surrounding names and return a different type, including a struct or an array. It cannot contain an aggregate, window function or subquery. The input can itself be an aggregate in an aggregate query.

A typed null reaches the body, so `APPLY(CAST(NULL AS INT64), x -> IFNULL(x, 7))` returns 7. Give a bare NULL or empty array an explicit input type. `SAFE.APPLY(0, x -> DIV(1, x))` returns NULL. `SAFE.APPLY(DIV(1, 0), x -> 7)` raises an input error even though the lambda ignores its argument.

## Sorting arrays

`ARRAY_SORT(xs)` sorts scalar elements in ascending order with nulls first. The optional positional literals `'ASC'` or `'DESC'` and `'NULLS_FIRST'` or `'NULLS_LAST'` select the order. Either flag can appear alone. Descending order defaults to nulls last. A single null flag is ambiguous. With two flags, either null makes the result null.

`ARRAY_SORT(players AS p ORDER BY p.score DESC, id)` orders the original elements by scalar expressions. The alias and struct fields are local to the keys. A path supplies its last name when you omit the alias, including in `(players).ARRAY_SORT(ORDER BY score DESC)`. Keys may capture outer values. They cannot use ordinals, untyped literals, subqueries, aggregates or windows. Equal keys retain input order. NaNs tie before other numbers in ascending order and both zeros tie. A key failure in `SAFE.ARRAY_SORT` makes that array null. GoogleSQL's sort is experimental.

## Temporal arrays

`GENERATE_DATE_ARRAY(start_date, end_date[, INTERVAL count unit])` includes the endpoint when a step lands on it. The default step is one day. Use `DAY`, `WEEK`, `MONTH`, `QUARTER` or `YEAR`. Each calendar step starts at the last date emitted. From January 31, 2024, monthly steps reach February 29 and then March 29.

`GENERATE_TIMESTAMP_ARRAY(start_timestamp, end_timestamp, INTERVAL count unit)` requires a step from `MICROSECOND` through `DAY`. One day advances exactly 24 hours. In both functions the count can vary by row. A negative step counts down. A null argument produces a null array. Zero steps and results longer than 16,000 elements raise errors. With `SAFE.` the corresponding rows receive null.

## Temporal buckets

`DATE_BUCKET`, `DATETIME_BUCKET` and `TIMESTAMP_BUCKET` take a value, a positive interval width and an optional origin. Each returns the start of the bucket that contains the value. A typed input can select any of the three temporal overloads. An omitted origin defaults to midnight on January 1, 1950 in the session zone for timestamps. A null argument gives null. Buckets continue backward before the origin.

Use a whole number of days or months for dates, a fixed duration for timestamps and either fixed time or months for civil datetimes. Unlike GoogleSQL, Avenger treats 24 hours as one day and combines day and clock fields into a single fixed duration. A nonzero month component cannot mix with fixed time. For monthly buckets, compare the input day and time to the original anchor before clamping the result day. Two month ends count as the same day. For example, February 29, 2024 starts a monthly bucket anchored on January 31 but still belongs to January's bucket for a January 30 anchor.

## Geometry

A column of well-known binary whose field has the GeoArrow extension `geoarrow.wkb` has the type `GEOMETRY`, which is separate from `BYTES`. A script writes the type where it writes any other: a parameter or the result of a function, a variable, a column of a typed table, a field of a struct, an element of an array and a type alias. A conditional, a field read, an array element and a subquery keep the type.

`ST_GeomFromWKB(bytes)` reads a geometry from ISO or extended well-known binary (ignoring any EWKB SRID), with an error for bytes that are not well-known binary, and `ST_AsBinary(geometry)` gives the bytes. A geometry casts to no other type and from none, and `CAST(NULL AS GEOMETRY)` is a `NULL` geometry. A geometry is planar: it has no coordinate reference system.

The geometry functions have the names and the results of PostGIS. A `NULL` argument gives `NULL`, except in `ST_Collect` where a `NULL` returns the other geometry.

| Function | Result |
| --- | --- |
| `ST_GeomFromText(wkt)` | The geometry of well-known text. Text with an `SRID=` prefix is an error |
| `ST_AsText(geometry)` | The well-known text of a geometry |
| `ST_Point(x, y)` | A point |
| `ST_MakeLine(start, end)` | The line through the points of two points or lines |
| `ST_Translate(geometry, delta_x, delta_y)` | The geometry moved |
| `ST_Rotate(geometry, angle)` | The geometry turned counterclockwise by radians about the origin, about `(origin_x, origin_y)` or about a point `origin` as later arguments |
| `ST_Scale(geometry, x_factor, y_factor)` | The geometry scaled from the origin. `ST_Scale(geometry, factor)` takes the factors of a point, and a third point is the origin of the scale |
| `ST_Centroid(geometry)` | The center of mass, a point |
| `ST_X(point)`, `ST_Y(point)` | A coordinate of a point, `NULL` for an empty point |
| `ST_Area(geometry)` | The area of the polygons |
| `ST_Intersects(a, b)` | Whether two geometries share a point |
| `ST_DWithin(a, b, distance)` | Whether two geometries are within a distance |
| `ST_Intersection(a, b)` | The shared part of two geometries: areas, lines and points, as one geometry, a multi-geometry or a collection |
| `ST_Boundary(geometry)` | The boundary: the rings of polygons as lines, and the ends of lines. A geometry collection is an error |
| `ST_ExteriorRing(polygon)` | The outer ring of a polygon as a line, `NULL` for another geometry |
| `ST_NumGeometries(geometry)` | The count of the parts of a multi-geometry or a collection |
| `ST_GeometryN(geometry, n)` | Part `n`, from 1, or `NULL` |
| `ST_NPoints(geometry)` | The count of the points |
| `ST_PointN(line, n)` | Point `n` of a line, from 1 or from the end for a negative `n`, or `NULL` |
| `ST_GeometryType(geometry)`, `ST_Dimension(geometry)`, `ST_CoordDim(geometry)` | The name of the type, such as `ST_Point`, the dimension of the type, and the count of the numbers of a point |
| `ST_IsEmpty`, `ST_IsClosed`, `ST_IsCollection`, `ST_HasZ`, `ST_HasM` | A test of a geometry |
| `ST_NumPoints(line)`, `ST_NumInteriorRings(polygon)`, `ST_NRings(geometry)` | Counts of the points of a line and of rings |
| `ST_StartPoint(geometry)`, `ST_EndPoint(line)`, `ST_InteriorRingN(polygon, n)` | The first point, the last point of a line, and hole `n` of a polygon from 1, or `NULL` |
| `ST_Z(point)`, `ST_M(point)` | The Z or the M of a point, `NULL` without one |
| `ST_XMin`, `ST_XMax`, `ST_YMin`, `ST_YMax`, `ST_Envelope(geometry)` | A side of the bounding box, and the box as a polygon |
| `ST_Points(geometry)` | The points as a multipoint |
| `ST_Length(geometry)`, `ST_Perimeter(geometry)` | The length of the lines, and of the rings |
| `ST_Azimuth(origin, target)`, `ST_Angle(a, b, c)` | An angle in radians, clockwise: of a direction from the direction of y, and between two directions. `ST_Angle` also takes two lines or four points |
| `ST_MakePoint(x, y, z, m)`, `ST_PointM(x, y, m)` | A point with a Z, an M or both |
| `ST_MakeEnvelope(x_min, y_min, x_max, y_max)`, `ST_MakePolygon(ring)` | A rectangle, and the polygon of a closed line |
| `ST_Collect(a, b)`, `ST_Multi(geometry)` | Two geometries as a multi-geometry or a collection, and a geometry as a multi-geometry |
| `ST_Affine(geometry, a, b, d, e, x_offset, y_offset)` | The geometry with each x and y changed by a matrix and an offset |
| `ST_Reverse`, `ST_FlipCoordinates`, `ST_Force2D`, `ST_Force3D` | The geometry with its points in the opposite order, with x and y exchanged, without Z and M, or with a Z |
| `ST_AddPoint(line, point, place)`, `ST_RemovePoint(line, place)`, `ST_SetPoint(line, place, point)` | A line with a point added, removed or replaced at a place from 0 |
| `ST_SnapToGrid(geometry, size)` | The geometry with its points on a grid, without the lines and rings that become too short |
| `ST_CollectionExtract(geometry, kind)` | The points (1), lines (2) or polygons (3) of a collection as a multi-geometry |
| `ST_ForcePolygonCW(geometry)`, `ST_ForcePolygonCCW(geometry)` | The geometry with the outer rings of its polygons clockwise or counterclockwise (non-polygon geometries stay as they are) |
| `ST_RemoveRepeatedPoints(geometry)`, `ST_Segmentize(geometry, max_length)` | The geometry without the points that repeat, and with no segment longer than a length |
| `ST_Relate(a, b)`, `ST_Relate(a, b, pattern)` | The matrix of nine characters of what the insides, the boundaries and the outsides of two geometries share, or whether the matrix matches a pattern |
| `ST_Contains`, `ST_Within`, `ST_Covers`, `ST_CoveredBy`, `ST_ContainsProperly`, `ST_Touches`, `ST_Crosses`, `ST_Overlaps`, `ST_Disjoint`, `ST_Equals` | A test of two geometries |
| `ST_Distance(a, b)` | The least distance between two geometries |
| `ST_ConvexHull(geometry)`, `ST_OrientedEnvelope(geometry)`, `ST_PointOnSurface(geometry)` | The smallest convex geometry and the rectangle of the least area around a geometry, and a point on it |
| `ST_Simplify(geometry, tolerance)` | The geometry with fewer points, by a distance |
| `ST_Buffer(geometry, distance)` | The area within a distance of a geometry. A third argument is the count of the segments of a quarter circle, or a style such as `'endcap=flat join=mitre'` |
| `ST_DelaunayTriangles(geometry)` | The Delaunay triangles of the points, as a collection |
| `ST_Union(a, b)`, `ST_Difference(a, b)`, `ST_SymDifference(a, b)` | The area of two polygons together, of the first only, and of one only |
| `ST_UnaryUnion(geometry)` | The area of the polygons of one geometry together, as `ST_Union_Agg` gives a group of the one geometry |
| `ST_IsValid(geometry)`, `ST_IsSimple(geometry)`, `ST_IsRing(line)` | Whether a geometry is well formed, does not meet itself, and is a closed simple line |
| `ST_LineInterpolatePoint(line, fraction)`, `ST_LineLocatePoint(line, point)` | The point at a fraction of the length of a line, and the fraction at the point nearest to a point |
| `ST_LineSubstring(line, start, end)`, `ST_LineInterpolatePoints(line, fraction)` | The part of a line between two fractions of its length, and the points at each multiple of a fraction. A third argument of `FALSE` gives the one point at the fraction |
| `ST_LineMerge(geometry)` | The lines of a geometry, joined at each place where exactly two of their ends meet |
| `ST_ShortestLine(a, b)`, `ST_ClosestPoint(a, b)` | The shortest line between two geometries, and the point of the first that is nearest to the second |
| `ST_Project(point, distance, azimuth)`, `ST_Project(point, towards, distance)` | The point at a distance from a point, in the direction of an azimuth or past a second point |
| `ST_Split(geometry, blade)` | The pieces of a line or of a polygon that another geometry cuts, as a collection |
| `ST_Dump(geometry)` | The points, the lines and the polygons of a geometry, as an array of a `path` and a `geom` for each |
| `ST_Union_Agg(geometry)`, `ST_Collect_Agg(geometry)`, `ST_MakeLine_Agg(geometry)` | Aggregates: the area of the polygons of a group together, its geometries as a multi-geometry or a collection, and the line through its points and lines |
| `ST_Extent(geometry)` | An aggregate: the bounding box of the geometries of a group, as `ST_Envelope` gives the box of one |

The results of `ST_Intersection`, the hulls, `ST_PointOnSurface`, `ST_Buffer`, the triangles and the functions of two polygons have an x and a y only. `ST_Union`, `ST_Difference` and `ST_SymDifference` take polygons (including polygon-only geometry collections), and another geometry with points is an error. The nearest functions and the pieces of a polygon that `ST_Split` cuts have an x and a y only. To read the parts of a geometry as rows, write `CROSS JOIN UNNEST(ST_Dump(g)) AS part`, and read `part.path` and `part.geom`. The functions that copy points keep Z and M. An origin of `ST_Rotate` or `ST_Scale` that is not a point is an error. `ST_CollectionExtract` takes only kinds 1, 2 or 3; `ST_Segmentize` requires `max_length > 0` for every geometry and preserves existing repeated points; `ST_ForcePolygonCCW` leaves lines unchanged.

```sql
FROM UNNEST([1.0, 3.0, 9.0]) AS x
|> EXTEND ST_GeomFromText('POLYGON((0 0,4 0,4 4,0 4,0 0))') AS rock,
     ST_Translate(ST_GeomFromText('POLYGON((0 0,2 0,2 2,0 2,0 0))'), x, 1) AS ship
|> WHERE ST_Intersects(rock, ship)
|> SELECT x, ST_AsText(ST_Centroid(ST_Intersection(rock, ship))) AS contact
```

## Window functions

A function whose parameters an `OVER` clause follows is a window function, beyond GoogleSQL. The clause names the window of each call, and the body's window calls read that window.

```sql
IMPORT MODULE fixture.*;
CREATE FUNCTION index_to_first(v FLOAT64) OVER w RETURNS FLOAT64
AS (100 * v / FIRST_VALUE(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));

FROM penguins
|> SELECT
  species,
  bill_length_mm,
  index_to_first(body_mass_g) OVER (PARTITION BY species ORDER BY bill_length_mm) AS indexed,
```

- A call takes `OVER`, with a `PARTITION BY` and an `ORDER BY` or the name of a window of its query, and no frame. The body takes them in place of `w`, so the call gives the rows of the body written out in the query. In a mark's channel, a call takes its own `PARTITION BY` and `ORDER BY`, or a window of the mark call, `panel`, `position`, or `series`, as in `index_to_first(COUNT(*)) OVER series`, which gives its partition and always its order, so every window call of the body reads the same rows in the same order. A scalar function takes no `OVER`, and an aggregate or a table function has no `OVER` clause.
- `OPTIONS (mark_window = 'position')` gives the window of a call without `OVER` in a mark's channel: `panel`, `position`, or `series`, as `stack(COUNT(*))` takes `position`. A function that stacks its rows, with `mark_window = 'position'`, is called as `my_stack(COUNT(*))` in `mark_bar(x => species, y => my_stack(COUNT(*)), color => island)`. Outside a mark's channel, a call takes `OVER`, and an explicit `OVER` takes the place of the option. The option is an error on a function that is not a window function.
- `OPTIONS (order_by = 'required')` makes the `OVER` of each call take an `ORDER BY`, and `order_by = 'forbidden'` rejects one. `'allowed'`, the default, takes either. A window of a mark call, `panel`, `position`, or `series`, gives its own order, so a call in a mark's channel takes it. The option is an error on a function that is not a window function.
- `OPTIONS (mark_title = 'v')` on a function names the parameter whose argument titles a call in a mark's channel, as the argument of `stack` titles `stack(COUNT(*))` `COUNT(*)`: with it, `my_stack(COUNT(*))` is titled `COUNT(*)`, whether the argument is positional or named. It applies to every function but a table function, and it names a parameter that is not `NOT AGGREGATE`. Titles of text apply in a mark call whose channels compute statistics. A mark call without statistics names its columns by their planned values.
- A window call of the body takes `OVER w`, or `OVER (w frame)`, which adds a frame. Its own `PARTITION BY` or `ORDER BY`, a call without `OVER`, and a window call in an argument of another window call are errors. An aggregate, `FIRST_VALUE`, and `LAST_VALUE` take a frame, since the default frame of a window with an `ORDER BY` ends at each row.
- A body can call other window functions with `OVER w`. A module's `PUBLIC` window function is called through its import, as other functions are.
- A parameter with `NOT AGGREGATE` takes one value for the call: a literal, an array of literals, a variable, or a query parameter. So an option of a body's chart can take it, as `scale(domain => d)` takes `[0.0, 100.0]`, and a `NULL` default leaves the option unset. The offset and the default of `LAG` and `LEAD`, the count of `NTILE`, and a frame bound take only such a parameter, so `pct_change(v FLOAT64, periods INT64 NOT AGGREGATE) OVER w AS ((v - LAG(v, periods) OVER w) / LAG(v, periods) OVER w)` takes `periods` from a literal or a variable. A frame bound takes an integer literal, so a variable for a parameter that is a frame bound is an error. A `CASE` or an `IF` on a variable computes the windows of every branch.
- An error of the body at a call, as `LAG` without `ORDER BY`, is reported at the call with the function's name, as `In pct_change: ...`.
- `INFORMATION_SCHEMA.ROUTINES` gives a window function the `routine_type` `WINDOW FUNCTION`.

## The standard library

Some functions of the library are written in avenger-sql, as modules of the standard library, at paths that start with `avenger`, such as `avenger.stack`, which defines `stack`. An import of a path that starts with `avenger` reads only the standard library, and a project's module can't take such a path. `IMPORT MODULE avenger.stack` gives `stack.stack(...)`, as an import of a project's module does.

`avenger.prelude` is the standard module whose names every script, Quarto document and module reads without an import, as an implicit `IMPORT MODULE avenger.prelude.*` below the scope's own names and imports and above the rest of the library. It binds them by public imports of other standard modules, such as `IMPORT PUBLIC MODULE avenger.stack.*`, so `stack` needs no import. An error of a standard function's body is reported at the call with the function's name, as `In stack: ...`. A function that the prelude binds has its entry in the reference, as other functions of the library do, and INFORMATION_SCHEMA lists the standard modules, with the routines of each in the module that defines it and no module file.

`avenger.distribution` holds the marks of distributions, which a script reaches with an import, since the prelude does not bind them. `mark_boxplot(x, y, color => NULL, extent => 1.5, ...)` is an aggregate that draws a box plot of `y` for each value of `x`: a box from the first quartile to the third, a rule across the box at the median, whiskers to the most extreme values inside the fences, and a symbol at each value outside them. The fences stand `extent` times the interquartile range beyond the quartiles. Its body reads `GROUP ROWS`, so the box plot composes as a chart in `layer`, and in a facet of the charts of groups. Its parts have the roles `whiskers`, `box`, `median`, and `outliers` in a `layer` of the role `boxplot`, so an event on an outlier has the `mark_role` `boxplot.outliers` and the `mark_type` `mark_symbol`. The base stylesheet draws the median white, as `mark[roles~=boxplot][role=median] { stroke: white; }`, so a project's stylesheet recolors it. Its axes take the titles of its arguments, and a channel function in `y` sets the title and the scale of the `y` of every part. `color` colors every part, with one legend, and the base stylesheet keeps the median white. It takes one value for each `x`, and another color is an error when the query runs, so a nested `x`, as `x => STRUCT(species AS species, sex AS sex), color => sex`, puts the boxes of one species side by side. The options `box_fill`, `box_stroke`, `box_stroke_width`, `median_stroke`, `median_stroke_width`, `whiskers_stroke`, `whiskers_stroke_width`, `outliers_shape`, `outliers_size`, and `outliers_fill` each set a channel of one part, named by its role and its channel as a stylesheet addresses it. Each takes one value for the call, which wins over the stylesheet and `color`, and an option that a call leaves out leaves the stylesheet in charge. `avenger docs avenger.distribution` lists the module's functions.

```sql
IMPORT MODULE fixture.*;
IMPORT MODULE avenger.distribution.*;
FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_boxplot(
    x => species,
    y => y(body_mass_g, title => 'Body mass (g)', scale => scale(zero => FALSE)),
    color => species,
    outliers_shape => 'cross',
   ) AS chart
```

`avenger.tools` and `avenger.controls` hold standard plot tools and interactive controls, which a script reaches with an import:

- `avenger.tools`: `tooltip`, `navigate`, `select`, and `crosshair`.
  - `crosshair(&x, &y, axes => 'xy', pin => TRUE, readout => TRUE, format => '%.2f', ...)` is a plot tool for `tools => [...]` that draws hover hairlines and edge readouts across a plot without fitting its scales. Left-clicking the plot toggles pinning the crosshair in place (solid hairlines). Its `OUT` targets `x` and `y` are optional, so both `crosshair()` and `crosshair(&cx, &cy)` work. `avenger docs avenger.tools` lists the module's tools.
- `avenger.controls`: `slider`, `range_slider`, `radio`, `dropdown`, `checkboxes`, `checkbox`, `text_input`, `fps` and `playback`.
  - `playback(&v, col, step => NULL, domain => NULL, every => 250, loop => TRUE, title => NULL, readout => TRUE, width => NULL, max_width => NULL)` is a component for `controls => [...]` (or standalone) that draws play/pause, previous/next step buttons, and a draggable timeline scrubber that animates a numeric variable on a schedule. Space toggles playback, Left/Right/Up/Down step by `step`, PageUp/PageDown jump by ten steps, Home/End jump to the bounds, and Escape cancels a drag. When `loop` is `FALSE`, playback pauses at the end and Play restarts from the start. `plot[role=playback] > plot-area` caps at `max-width: 480` centered by default, configurable via CSS (`max-width`, `align`) or `max_width` / `width`. `avenger docs avenger.controls` lists the module's controls.

```sql
IMPORT MODULE fixture.*;
DECLARE max_mass FLOAT64 DEFAULT 5000.0;
DECLARE cx FLOAT64;
DECLARE cy FLOAT64;
IMPORT MODULE avenger.tools.crosshair;
IMPORT MODULE avenger.controls.playback;

FROM penguins
|> WHERE body_mass_g <= max_mass
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => flipper_length_mm,
    tools => [crosshair(&cx, &cy)],
    controls => [playback(&max_mass, body_mass_g, step => 250, title => 'Max body mass (g)')],
   ) AS chart
```

## Trailing commas

Every comma-separated list takes a comma after its last item, whether GoogleSQL takes one or not: call arguments, `IN (...)`, arrays, struct fields and values, column lists, `GROUP BY`, `PARTITION BY`, `ORDER BY`, `OPTIONS`, parameters, and the lists of every pipe operator.

```sql
IMPORT MODULE fixture.*;
FROM penguins
|> WHERE species IN (
    'Adelie',
    'Gentoo',
   )
|> AGGREGATE
    count(*) AS n,
    avg(body_mass_g) AS mass,
   GROUP BY
    species,
    island,
```

There are two exceptions:

- `(x,)` is an error, since GoogleSQL has no tuple of one value. `(a, b,)` is a tuple of two.
- The names of a `DECLARE` take no trailing comma, since a type can follow them: `DECLARE a, b, INT64` reads `INT64` as a third name, and lacks a type.

## Charts

A mark is an aggregate function, so `|> AGGREGATE` builds a chart of the rows, or one chart for each group with `GROUP BY`. A mark, a widget, or a composition returns a `CHART`, the bytes of the chart in a column that holds charts. Each channel is a named argument that reads each row, or aggregates them.

```sql
IMPORT MODULE fixture.*;
FROM penguins
|> AGGREGATE count(*) AS n GROUP BY species
|> AGGREGATE mark_bar(x => species, y => n) AS chart
```

- A mark's name is `mark_` and its kind, as Altair's methods are: `mark_bar`, `mark_line`, `mark_area`, `mark_symbol`, `mark_rule`, `mark_rect`, `mark_text`, `mark_trail`, `mark_path`, and `mark_image`, their `mark_polar_` forms, such as `mark_polar_bar`, and the `mark_geo_` marks of maps, such as `mark_geo_shape`. The [canvas marks](#drawing-in-canvas-coordinates) start with `mark_canvas_`. So `mark_` completes every mark, and `mark_polar_` the marks of polar plots.
- In `mark_image`, `image => 'logos/a.png'` reads `images/logos/a.png` by default. The `[images] root` setting in `avenger.toml` selects a directory inside the project, independent of `[data] root`. Native charts and Quarto use the same relative paths. Local files must be PNG, JPG, JPEG or SVG images. Absolute paths, `file:` URLs, paths that escape the image root, hidden files, generated Quarto resources, symbolic links and files in child projects are excluded. HTTP(S) and `data:` URLs keep their own meaning. Interactive Quarto pages publish all eligible files in the image root, including images a query first selects after an interaction. A failed image leaves its mark without a picture. Native renderers warn once per source and native windows follow local changes and clear the warning on recovery.
- A bare value of the rows goes through the channel's scale, and a bare constant goes through the scale on a position, as `y => 0` does, and is drawn as it is on another channel, as `fill => 'red'` is. `datum(...)` makes a constant go through the scale, as in `color => datum('Adelie')`, and `value(...)` draws a constant or a column as it is, as in `fill => value(css_color)`. A mark draws one instance for each row of its group, also when its channels read no column, so `FROM one_row |> AGGREGATE mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(0.5))` draws one rectangle.
- A channel with a scale takes its channel function, named after the channel, which keeps the kind of its value and takes the options of the channel's encoding by name: `scale`, `axis`, `title`, `band_position`, `band_level`, and `selection_field` on `x`, `y`, `theta`, and `radius`, none on `x2`, `y2`, `theta2`, and `radius2`, which follow the first position, and `scale`, `legend`, `title`, and `selection_field` on the other channels, such as `color` and `size`. So `fill => fill('red')` draws red, as `fill => 'red'` does. The value of a channel function can be `datum(...)` or `value(...)`:

```sql
IMPORT MODULE fixture.*;
FROM penguins
|> AGGREGATE mark_symbol(
    x => x(body_mass_g, axis => axis(grid => FALSE)),
    y => y(avg(flipper_length_mm), title => 'Flipper length (mm)'),
    color => color(datum('Adelie'), legend => FALSE),
   ) AS chart
   GROUP BY species
```

- The `format` patterns of a chart, on labels, a text mark, or a tooltip field, are GoogleSQL's: a number pattern is a `FORMAT` specifier, such as `%'.2f`, and a date pattern holds the format elements of `FORMAT_DATE`, such as `%Y-%m`. A pattern with a `'` takes a double-quoted string:

```sql
IMPORT MODULE fixture.*;
FROM penguins
|> AGGREGATE mark_symbol(
    x => x(body_mass_g, axis => axis(labels => "%'.0f g")),
    y => y(bill_length_mm, axis => labels(format => '%.1f')),
   ) AS chart
```

- A mark call takes the options of its plot and its layer as named constants after its channels: `title`, `attribution`, `tools`, `width`, `height`, `id`, `classes`, `keys`, `role`, and `interactive`, as in `mark_symbol(x => a, y => b, title => 'Points', tools => [navigate(), tooltip()])`. A navigation goes on the plot, and a tooltip or a selection tool on the mark's layer. A selection tool, `select(&brush, type => interval())`, writes a selection that the script declares, by its name, and every chart of the script declares the script's selections, so a brush in one chart reaches the others. A box selects the rows in the pixels that it covers: its `cell` is the width of the cells that it selects whole, 1 pixel by default, and its ends are on the edges of its cells. A window and a page aggregate the rows of the charts that filter by the selection by those cells when the pointer rests or presses on the box's plot, and answer each move of the box from the cells. `interval(cell => 0)` selects the rows between the edges of the box and no cells, and each move then filters the rows again. A click selects through channels: `point(channels => ['fill'])` selects the instances that share the fill of the clicked instance, and with `toggle => TRUE` a click with Shift adds an instance or takes it out. A click through a channel of bins, as `point(channels => ['x'])` on a histogram, selects the range of the clicked bin, and with `toggle => TRUE` a click with Shift extends the range to another bin or takes the bin at an end out of it. A click without channels, `point()`, selects the clicked instance by the `keys` of its mark, the columns that identify one of its rows, as `keys => ['id']` names them. The table of the mark holds the columns of its keys beside those of its channels, and the keys of a mark that aggregates are among its groups. A key is not a column of bins or of lumps, which a click selects through the channel that draws them. `lasso()` selects the rows inside its path, `lasso(channels => [...])` the instances inside it through those channels, and `lasso(keyed => TRUE)` the instances inside it by the keys of their mark. While a gesture is in progress, a tool reports its changes at most once in its `throttle`, in milliseconds, 20 by default, so a query that filters by the selection follows a drag at that rate, and it always reports the end of the gesture. The tool's clauses belong to its mark's `id`, and a mark with a selection tool and no `id` takes one that names the mark and its number among such marks of the script, such as `mark_symbol_1`.
- `interactive => FALSE` lets the pointer pass through a mark to the marks under it, so a press, a click, or a hover on it hits what it covers, as the label of a button over the rectangle that takes the clicks. The mark still draws, and a mark is interactive by default.
- `role` names the part that a mark or a composition plays, as `role => 'outliers'`. Each mark function takes it, and so do `layer`, `hconcat`, `vconcat`, `layout`, their aggregates, `text_box`, and the facet functions. A role is not empty and holds no whitespace and no dot, and another value is an error at the call. Unlike an id, a role identifies nothing, so two marks can share one. A stylesheet selects a role as `mark[role=outliers]` or `hconcat[role=panels]`, and the attribute `roles` of a mark holds the roles above it and its own, so `mark[roles~=boxplot]` selects each part of a box plot. A `layer` moves the role of each chart that it overlays to the chart's marks, so the parts of a box plot keep `boxplot` among their roles inside a `layer`.
- A channel restyles by selections without a query through a searched `CASE` or an `IF` over them, as `fill => CASE WHEN brush THEN species ELSE value('lightgray') END` or `opacity => IF(brush, value(0.9), value(0.2))`. Each condition combines selections and `selected(..., empty => 'none')` calls with `AND`, `OR`, and `NOT`, the first that selects a row gives its value, and the `ELSE` value draws the rows that none selects. The renderer tests the conditions as a reader brushes, in every chart of the script, natively and in a page. A mark that draws bins tests each bin against a range of the selection, and a bin is selected when the range covers it, so `fill => IF(picks, value('red'), value('gray'))` on a histogram draws the bars of the selected range in red. A condition that tests anything else of a row, a `selected` with `exclude`, a `CASE` without an `ELSE`, a restyle of a position, `detail`, or `order`, and another read of a selection in a channel are errors, since a restyle can't hold them: filter by the selection with `WHERE` instead.
- The analysis checks each selection against the tools and `SET` statements that write it, in any statement or cell of the script. A selection's fields are the columns that its tools' clauses test: the columns of a box's or a lasso's positional channels, or of the channels that `interval(channels => [...])`, `point(channels => [...])`, or `lasso(channels => [...])` names, each renamed by its channel's `selection_field`. The fields of a click without channels and of a keyed lasso are the `keys` of their mark. The column of a channel that the mark computes takes the text of its value, and a `bin` or a `timeunit` takes the text of its first argument, so a box along `x => bin(body_mass_g)` tests `body_mass_g`, the column that the bins divide, and needs no `selection_field`. When another channel of the mark draws `body_mass_g` itself, the column of the bins takes its complete text, `bin(body_mass_g)`, and the channel names its column with `selection_field`. A read over rows that lack a field is an error, and so is a restyle of a mark whose items lack one. An `exclude` id that names no writer of the selection is an error, and a query that filters a mark's rows by the selection that the mark's own tool writes, without `exclude` of the mark, is a warning, since the mark's rows would change under the pointer.
- A rule with `x` on a band scale and without `x2`, at a value of `y` without `y2`, runs across the band, as a bar does, so `layer(mark_bar(x => species, y => MAX(v)), mark_rule(x => species, y => AVG(v)))` marks the mean inside each bar. The same holds with the axes swapped, and a rule with `x` and `y` both on band scales needs `x2` or `y2`.
- The `ORDER BY` of a mark call is the draw order of its rows, and a `WHERE` before the `AGGREGATE` selects them. The `WHERE` modifier of a mark call selects its rows alone, as `mark_symbol(x => a, y => b WHERE outlier)`, before the windows and the aggregates of its channels, so other items and other marks of the `AGGREGATE` read every row. A group whose rows the condition leaves out keeps a chart without rows. The `order` channel of a line or an area orders the rows of its path, as in `mark_line(x => x, y => y, order => step)`.
- A channel takes aggregates, as in `mark_bar(x => species, y => COUNT(*))`: each channel without an aggregate is a key, and the call aggregates once for each group and key. A channel's column takes the text of its value, such as `COUNT(*)`, as its name and its title. Outside the body of a SQL function, a call of `AVG`, `MIN`, `MAX`, `SUM`, `COUNT`, `STDDEV`, `STDDEV_SAMP`, `STDDEV_POP`, `VARIANCE`, `VAR_SAMP`, `VAR_POP`, `PERCENTILE_CONT`, or `PERCENTILE_DISC` of a column, or of such a call, titles its channel with its wording, as "Average of body_mass_g", "Median of x" for the percentile 0.5, and "90th percentile of x" for 0.9, and wraps the title of a titled column. A call with `DISTINCT`, another clause in its arguments, or `OVER`, `COUNT(*)`, and a call of another value keep their text. An alias names a plain column, so after `AVG(x) AS m`, `y => m` is titled `m`, while the alias of a call of a titled column keeps its wrapped title. The printout of the stages writes the wordings as titles.
- A channel takes windows on its rows too, as in `mark_bar(x => bin(body_mass_g), y => COUNT(*))`. There `bin`, `timeunit`, and `lump` take no `OVER`, and compute over the whole input, or over each group with `OVER panel`.
- A window that reads an aggregate runs on the aggregated rows, as `stack(COUNT(*))` does, and so does a window beside an aggregate in one channel, as `RANK() OVER (PARTITION BY island ORDER BY species)` in `RANK() OVER (PARTITION BY island ORDER BY species) * 1000 + COUNT(*)`, which reads only the keys and the groups. `stack` takes no `OVER` there and stacks within `position`, the groups and the position keys. The windows `panel`, `position`, and `series` partition by the groups, and by the position or the series keys, and give an order where GoogleSQL leaves one unspecified.

A composition aggregate composes the charts of the rows of a group, one chart for each row:

```sql
IMPORT MODULE fixture.*;
FROM penguins
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart
```

- `facet_row(chart, key)`, `facet_column(chart, key)`, and `facet_wrap(chart, key)` lay out the charts by the values of a key, and label them. A `facet_row` of `facet_column` charts is a grid.
- `layer_agg(chart ORDER BY k)` overlays the plots of the charts, and `hconcat_agg` and `vconcat_agg` place them in a row or a column, in the order of the `ORDER BY`. Without one, their order is unspecified.
- The options of a composition are named constants, as in `facet_wrap(chart, species, max_columns => 2)`. `resolve => resolve(y => 'independent')` gives each child its own scale of `y`, `parts => parts(legend => 'keep')` keeps a legend beside each plot, and `tracks => [200, 400]` sets the length of each child's track. An array that mixes lengths and fractions writes a constructor for each track, as in `tracks => [track(200), track(fr => 2, max => 600)]`.
- The scalars `layer(a, b, ...)`, `hconcat(...)`, and `vconcat(...)` compose the charts of one row, in the order of their arguments, such as the marks of one `AGGREGATE` item: `layer(mark_bar(...), mark_symbol(...))`. Their options follow the charts by name.

### Styling compositions

A CSS `plot` selects a coordinate plot, including marks combined with `layer()`. Use the [style tree](../avenger-style/README.md) to select the surrounding containers. The SQL name gives the element name with hyphens replacing underscores and the `_agg` suffix removed.

| SQL | CSS element |
|---|---|
| `layout()`, `layout_agg()` | `layout` |
| `text_box()` | `text-box` |
| `hconcat()`, `hconcat_agg()` | `hconcat` |
| `vconcat()`, `vconcat_agg()` | `vconcat` |
| `facet_row()`, `facet_column()`, `facet_wrap()` | `facet-row`, `facet-column`, `facet-wrap` |

A plain wrap from the chart API uses `wrap`. A layout's items are direct children. For example, `layout.toolbar > text-box` selects the immediate labels of a toolbar. Facets, concats and wraps keep a `chart` wrapper around each child chart. Use `facet-column > chart > layout` for a layout inside a panel and `facet-column > facet > label` for the column headers.

### Buttons and popups

Use `button(content, id => 'add')` to give a label, icon or layout one keyboard
stop. Click it or press Enter or Space to emit one `activate` event. A pointer
press must finish on the same button. Set `disabled => TRUE` to skip the stop
and ignore activation.

`popup(trigger, content, id => 'menu')` uses the same trigger behavior and
accepts the same `disabled` option. Only the trigger takes space in its parent.
The panel opens below or above it, stays inside the view and scrolls when
necessary. A trigger can contain decorative marks and text. Keep controls
in the panel instead. Nested popups, including dropdowns, are unsupported.

```sql
DECLARE count INT64 DEFAULT 0;
SET count = count + (
  FROM NEW_EVENTS(avenger.events)
  |> WHERE type = 'activate' AND mark_id = 'add'
  |> AGGREGATE COUNT(*)
);
FROM one_row
|> SELECT popup(
     text_box(FORMAT('Count %d', count)),
     button(text_box('Add one'), id => 'add'),
     id => 'menu'
   ) AS chart;
```

Opening moves focus to the first available control. Tab and Shift+Tab move
through the panel and close it on exit. Escape returns focus to the trigger.
An outside press dismisses the panel without activating the chart behind it.
Edits and button actions take effect immediately and leave the panel open.

`popup_open` and `popup_close` carry the trigger's `mark_id`. Each opening
gets a fresh opaque `popup_session` string, shared by its close, input and
button activations. A standalone button has a NULL session. The declaring
script or component receives its own semantic events, including only the
matching occurrence of a repeated component. Give controls explicit local
IDs when filtering by name.

Use `close_session => finished` to close a form after validation. Set
`finished` to the `popup_session` of the accepted action. A match closes
the panel and returns focus to the trigger, even when the saved value stays
the same. NULL and a receipt from a previous opening leave the panel open.
Select popups close on selection and reject this option.

The [title editor](../examples/popups/title.av.sql) processes edits and
actions in `seq` order. Apply accepts a nonblank title. Clear writes NULL.
Cancel and Escape discard the draft. A `popup_close` event reports dismissal
and never requests a commit.

Style `layout.button`, `layout.popup-trigger` and `layout.popup-panel` with
ordinary selectors. The [Settings example](../examples/popups/settings.av.sql)
combines a checkbox, text input and two buttons in a project component.

### Lists and select popups

`listbox(rows, selected => code, id => 'sizes')` draws a single-select list.
Supply an ordered array of `STRUCT<token STRING, label STRING, group_label STRING, disabled BOOL>`.
Use unique, nonempty tokens and nonblank labels. Start a section with a new group
label. Use NULL or an empty string for an ungrouped row. A disabled row stays
visible and navigation skips it. Set `disabled => TRUE` to disable the whole
list or `empty_label` to change the empty message.

A click, Enter or Space emits `activate`. Read the token from `keys.sizes.token`
and look it up in the current choices. Labels can repeat and positions can
change. `selected` is the committed token. Omit it or pass NULL for no selection.
The [Sizes example](../examples/popups/sizes.av.sql) shows how to update a variable.

```sql
FROM one_row
|> SELECT popup(
     text_box('Choose size'),
     listbox([
       STRUCT('s' AS token, 'Small' AS label, NULL AS group_label, FALSE AS disabled),
       STRUCT('m' AS token, 'Medium' AS label, NULL AS group_label, FALSE AS disabled)
     ], name => 'Size', id => 'sizes'),
     mode => 'select', id => 'menu'
   ) AS chart;
```

With `mode => 'select'`, supply a single `listbox` as the second argument.
The trigger keeps focus. An arrow or a typed prefix opens the list. Moving the
cursor previews a choice and activating it closes the list. The trigger emits
`popup_open` and `popup_close`. The list emits `activate` with the same
`popup_session`. Set `name` for the accessible field name and `value_label`
for the description when no option matches. Without `mode` the popup is a
form, even with just one list. The list then takes focus and stays open after
activation.

### Flex and Grid layout

Use `layout(a, b)` to place independent charts or controls side by side. Each child keeps its scales, guides and internal layout. A nested concat can share scales within its slot. Use `flex_direction => 'column'` for a column or `flex_wrap => 'wrap'` for a wrapping row. A standalone row fills the available width and fits the height of its contents. A column fills the available height and fits the width of its contents.

```sql
FROM UNNEST(['Apples', 'Blood oranges', 'Cherries']) AS fruit
|> AGGREGATE layout_agg(
     item(text_box(fruit), flex_basis => 100, flex_grow => 1),
     flex_wrap => 'wrap', gap => 10 ORDER BY fruit
   ) AS chart
```

- `layout_agg` keeps each item's options with its chart through sorting. Break ties in `ORDER BY` for a stable order. A wrapping row starts a new line before the next item would overflow, then distributes spare width on each line. Use a container rule to switch to a column at a chosen width.
- `gap` and `padding` default to zero. Override them with `row_gap`, `column_gap` or a side such as `padding_top`. `justify_content` positions items along the main axis. Use `'space_between'` to push the first and last items to the edges. `align_items` defaults to `'stretch'` across the line. Use `'start'`, `'center'` or `'end'` to fit children to their contents.
- Wrap a direct child in `item` to size its box, including guides. For example, `layout(icon, item(slider, flex_grow => 1), label)` gives the slider the spare width. `flex_basis` accepts pixels or `'auto'` for the measured size. Growth defaults to 0 and shrinkage to 1. Use `min_width` and `max_width` for a row, or `min_height` and `max_height` for a column. With the default zero growth, `item(icon, flex_basis => 100, flex_shrink => 0)` keeps a 100-pixel basis subject to the minimum and maximum sizes. The CSS equivalent is `flex: 0 0 100px`. `align_self` overrides the cross-axis alignment for one item.
- Use `background`, `border_color`, `border_width` and `border_radius` on `layout`, `layout_agg` or `text_box`. For example, `layout(text_box('Total', background => '#edf7f5'), padding => 16, background => 'white', border_color => '#d9e2e9', border_width => 1, border_radius => 12)` draws a rounded panel without a stylesheet. A border color sets a solid border. Its default width is 1 CSS pixel. Width and radius accept finite nonnegative pixels. Zero hides the border or makes the corners square. Omitted properties come from CSS.
- Use `layout()` for an empty box, or `layout(classes => ['swatch'])` for a box you can style with `.swatch { padding: 8px; background: teal; border: 1px solid navy }`. Place it in a grid cell or size it as a flex item. A bare box has no content to give it a minimum size.
- Both functions omit NULL children. If every supplied child disappears, or `layout_agg` receives no rows, the result is an empty chart. `item(NULL, reserve => TRUE, flex_basis => 64, flex_shrink => 0)` keeps a blank slot with no hit target. A child hidden by `display: none` follows the same rule.
- A stylesheet can set omitted options. For example, `layout { gap: 8px; align-items: center }` centers every row's children vertically. Use `item(child, classes => ['main'])` with `.main { flex: 1 1 120px }` to style one occurrence. A plot's `plot-area` controls the drawing surface within its outer box. Explicit SQL options override ordinary CSS declarations. An author rule with `!important` overrides SQL.
- `text_box(value)` draws a formatted scalar label. For example, `text_box(score, format => '%.1f', measure_over => [0, 100], min_width => 36, text_align => 'end')` reserves the widest of the actual value, the formatted candidates and 36 pixels. The candidates must convert to the value's type without loss. An empty string or NULL keeps a line of height. Use `syntax => 'plain_lines'` for explicit line breaks or typst for markup. `text_align` positions the text at the start, center or end of the reserved space.
- A layout with `interactive => TRUE` needs an `id`. Its entire box takes hits, including padding and internal gaps. Interactive children take priority. Use `interactive => FALSE` on decorative marks. In `layout` supply `keys => ['item_id']` to identify repeated occurrences of `id => 'choice'`. The key columns must be available at the call, grouped in an aggregate query, non-null and unique together within each partition. An event has a `mark_id`, `mark_type` of `layout`, and typed keys such as `keys.choice.item_id`. It has no plotted position, domain or mark instance. An aggregate row or column can be one unkeyed target. To target individual items, put a keyed row or column inside the aggregate.

#### Grid templates and placement

Select Grid with `display => 'grid'` in `layout` or `layout_agg`, or with `display: grid` in CSS. A template alone leaves the current display mode in effect. A grid fills the host in each dimension it supplies and takes its natural size otherwise. Each cell includes its child's own axes and legends. Use a concat to line up plot edges across charts.

```sql
FROM UNNEST([1]) AS n
|> SELECT layout(
     item(text_box('Report'), column_span => 2),
     text_box('Count'), text_box(n),
     display => 'grid',
     grid_template_columns => [track(240), track(fr => 1)],
     gap => 16, padding => 8
   ) AS chart
```

- Use `grid_template_columns => [track(), track(), track()]` for three automatic columns. Each `track()` takes its content size plus a portion of any space left to stretch. Use `track(240)` for 240 pixels or `track(fr => 1)` for a fraction of the space remaining after fixed tracks and gaps. A lone `0.5fr` takes half of that space, subject to its minimum. A grid defaults to one automatic column and adds rows as needed. An explicit `grid_template_rows` limits the row count. Templates must be nonempty. Only concats and wraps accept a track maximum.
- In Grid, the tracks size each cell. Flex item options such as `length`, `flex_basis` and the main-axis minimum and maximum apply only when the container uses Flexbox. Plot-area limits still apply inside a grid cell.
- Use `item(child, row => 1, column => 2, row_span => 2)` to start in the second column of the first row and cover two rows. Supply both starts or neither. Spans default to one. The grid reserves explicit rectangles first, then places automatic children row by row in source order without revisiting holes. A reserved blank occupies its full span. Overlaps and rectangles outside the active template produce a layout error. Each axis allows up to 4,096 tracks, with up to 1,048,576 cells in total.
- Set `justify_items` horizontally and `align_items` vertically, or override them on a child with `justify_self` and `align_self`. Both axes stretch by default. Use `start`, `center` or `end` to fit the child inside its cell. `justify_content` distributes spare horizontal space across the grid.
- The CSS equivalents include `grid-template-columns: 240px 1fr`, `grid-row: 1 / span 2` and `grid-column: 2`. Use `grid-column: span 2` for automatic placement. Starts set the corresponding `-start` property and spans set `-end`. SQL overrides only the longhands it supplies. A container rule can change templates and placement together.

[The dashboard](../examples/canvas/dashboard.av.sql) uses [a stylesheet](../examples/canvas/styles/main.css) to move a filter from beside the plot to above it below 600 pixels. The same chart retains its selection as the window resizes.

[The choices example](../examples/canvas/choices.av.sql) groups a canvas square and label into a checkbox and wraps the ordered checkboxes as the window resizes.

### Positioned layout items

Use a layout for independent drawings and controls. Use `layer()` when marks share a plot.
An absolute item takes no flex or grid space. Here the canvas fills the layout and the meter
sits eight CSS pixels from its top-right corner.

```sql
IMPORT MODULE avenger.controls.fps;

FROM one_row
|> AGGREGATE mark_canvas_rect(
     coord => canvas(view_box => [240, 120]), fill => '#acdace'
   ) AS game
|> SELECT layout(
     game,
     item(fps(id => 'meter'), position => 'absolute', top => 8, right => 8),
     display => 'grid'
   ) AS chart
```

- Set `position` on `item()`, `layout()` or `layout_agg()`. The default `'static'` keeps
  the flow slot. `'relative'` keeps the slot and shifts the drawing and its hit targets.
  `'absolute'` uses the padding box of the nearest positioned layout, or the root of
  the local layout if all ancestors are static. A chart boundary starts a new scope.
- `top`, `right`, `bottom` and `left` take signed pixels or CSS strings such as `'5%'`,
  `'1em'` or `'auto'`. Omit a property to let the stylesheet set it. Explicit options
  on an outer `item()` override those on its child property by property.
- A single edge pins the item. Paired edges stretch an automatic size by default. With neither edge,
  an item fits at the start. Use `position_area => 'center'` to center unpinned axes,
  or set `justify_self` and `align_self` independently. Centering fits the item between paired edges. Use `width`, `height` and their
  min/max bounds on `item()` for outer sizes including guides. In flex the main size
  supplies the automatic basis and still participates in growing and shrinking.
- Name an in-flow sibling with `anchor_name => '--target'`, then set
  `position_anchor => '--target'` on the absolute item. A CSS rule such as
  `plot.field > plot-area { anchor-name: --target; }` targets just the drawing area,
  including the fitted frame of a canvas. See [the meter report](../examples/canvas/reports/meter.av.qmd).
  A missing, hidden or ambiguous name warns and falls back to the containing layout.
- Absolute siblings paint in declaration order above the in-flow children. Decorations
  pass clicks through. Interactive items keep their identity during responsive reflow.
  Give a plot an explicit ID to retain its identity when moving it to another layout.

`avenger.controls.fps` displays scheduled script updates per second, sampled over at
least half a second. Calling it keeps the script ticking even when idle. A still
render shows the initial label. Importing the module alone starts no schedule.

## Widgets

The controls in `avenger.controls` edit variables. Pass a declared variable with `&`. The Boolean checkbox is a scalar [SQL component](src/library/standard/avenger/controls.av.sql). Use `SELECT` for a checkbox on its own or a layout made entirely of scalar controls.

```sql
IMPORT MODULE avenger.controls.checkbox;
DECLARE show_grid BOOL;
FROM one_row |> SELECT checkbox(&show_grid) AS control
```

Click the box or label, or Tab to the control and release Space to toggle it. Escape cancels a press. A NULL value looks unchecked and stays NULL until the first toggle sets it to TRUE.

The plain-text `label` defaults to `ARGUMENT_TITLE(target)`, so forwarding the variable through a wrapper preserves `show_grid`. Use `label => 'Show grid'` to change it or `label => ''` to hide it. When migrating a call, replace `title` with `label` and move sizing to the parent layout, for example `item(checkbox(&show_grid), align_self => 'stretch')` in a column. A hosted checkbox fits in `controls => [checkbox(&show_grid)]`. Use `component[module="avenger.controls"][type=checkbox]` in CSS. Its marks have the roles `checkbox-box`, `checkbox-checked` and `checkbox-checkmark`.

The [species picker](../examples/quarto-events/charts/species_radio.av.sql) uses the SQL component `radio`. It reads the rows of an `AGGREGATE`. Pass a column for distinct non-null choices in ascending order, or set `sort => 'descending'` to reverse them. For a fixed list, use `domain` on `one_row`. An explicit list overrides the column, skips nulls and keeps the first occurrence of each value.

```sql
IMPORT MODULE avenger.controls.radio;
DECLARE species STRING;
FROM one_row
|> AGGREGATE radio(&species, domain => ['Gentoo', 'Adelie', 'Chinstrap'],
                    clear_label => 'All', title => 'Species') AS control
```

Click a circle or label, or Tab to the group and use the arrow keys. Right and Down move forward. Left and Up move back. Both directions wrap. Escape before releasing the pointer cancels the click. The optional first choice `clear_label` sets the variable to NULL. If the selected value disappears, the variable keeps its value and no choice appears selected. The next arrow starts at the first or last choice. Use a separate query for rows filtered by the variable so the control has an independent input.

The plain-text `title` defaults to the variable name. Use `title => ''` to hide it. Choices wrap to fit the available width. Size the group in its parent layout and style it with `component[module="avenger.controls"][type=radio]`. Each `layout.radio-option` contains a text box and marks with the roles `radio-ring` and, when selected, `radio-dot`.

Use `dropdown` to show a single choice in a compact field. Open it with a click, Enter, Space or an arrow key. Type the start of a label to find it. Arrow keys, Home, End and Page Up or Page Down move the cursor. Click a row or press Enter or Space to commit. Tab, Escape and a click outside dismiss the preview without writing.

```sql
IMPORT MODULE avenger.controls.dropdown;
DECLARE origin STRING;
FROM one_row
|> AGGREGATE dropdown(&origin, domain => ['Europe', 'Japan', 'USA'],
                      title => 'Origin', clear_label => 'All origins') AS chart
```

The standard `dropdown` component builds its field with `popup` and `listbox`.
Its `domain` parameter declares `OPTIONS (excludes = ['label', 'group_label', 'option_disabled'])`.
Component and tool authors can use `excludes` to prevent callers from supplying
two arguments together. An explicit NULL counts as a supplied argument.

The first six arguments match `radio`. Supply a row expression to fit distinct non-null values or `domain` to keep an explicit order. Use a typed empty array for an empty list. Use `label` for per-row text, `group_label` for section headings and `option_disabled` to skip a row. These three inputs require rows. For a fixed list with labels, use `FROM UNNEST` as in [Destinations](../examples/dropdown/destinations.av.sql). Sections sort by name, then values follow `sort`. Each value needs consistent metadata. Several values can share a label.

`clear_label` adds a first row that writes `NULL`. Without that row a null value shows `placeholder` (default `Choose…`), or `empty_label` (default `No options`) if the list is empty. Set `disabled => TRUE` to skip the field during Tab traversal. A missing or unavailable choice stays in the variable until the user picks another. Set `title => ''` to hide the caption. The variable name still identifies the field.

For multiple choices, use `checkboxes` with an array variable. Supply a column or an explicit `domain`. As with `radio`, the domain takes precedence if you supply both. Use `sort` to order choices from a column and `title` for a plain-text heading.

```sql
IMPORT MODULE avenger.controls.checkboxes;
DECLARE origins ARRAY<STRING>;
FROM one_row
|> AGGREGATE checkboxes(&origins, domain => ['Europe', 'Japan', 'USA'],
                         title => 'Origin') AS control
```

Click a box or label to toggle it. Tab visits the group once. Arrow keys move the indicator between items and wrap at either end. Release Space to toggle the indicated item. Pressing Escape or moving to another item cancels the press, even if Space repeats before you release it.

A `NULL` array stays `NULL` until the first toggle. Each toggle writes the checked values in display order. Unchecking the last item writes `[]`. A change to the input rows leaves the variable alone. The next toggle writes only the checked values that are still visible.

Use `component[module="avenger.controls"][type=checkboxes]` and `layout.checkbox-option` to style the list. The marks share the single checkbox roles and add `checkbox-cursor` for the keyboard indicator. Size the list in the parent layout and style its labels with `text-box`. To specify a custom order, pass the ordered values as `domain`.

Use the SQL component `slider` for an `INT64` or `FLOAT64` variable. Supply a column, as in `slider(&minimum, score)`, or set `domain` to two finite bounds in ascending order. Equal bounds give a single stop.

```sql
IMPORT MODULE avenger.controls.slider;
DECLARE minimum INT64 DEFAULT 3;
FROM one_row
|> AGGREGATE slider(&minimum, domain => [0, 6], title => 'Minimum score') AS control
```

Fitting the bounds leaves the variable unchanged. The thumb stays on the rail even if the value falls outside the bounds. The readout shows the stored value. For `NULL`, the thumb starts at the lower bound and the readout shows `—`.

Drag or click the rail. Escape cancels a drag and restores the previous value, including `NULL`. Tab to the slider and use the arrow keys for one step, Page Up or Page Down for ten, or Home and End for the limits. A positive `step` starts at the lower bound. From a value between steps, each arrow moves to the next stop in its direction. The upper bound is reachable even when the last step is shorter. By default, integers step by one. Floating-point sliders drag continuously and the arrow keys move by one hundredth of the range.

Use `range_slider(&mass, body_mass_g)` to edit a `STRUCT<low T, high T>` with `INT64` or `FLOAT64` endpoints. Supply a column or an explicit `domain`. For `NULL`, the thumbs span the rail and the readout shows `—`. An explicit full range shows both numbers. The readout follows the stored values even when the rail refits. Editing one end preserves the other wherever the pair stays ordered.

A click or drag moves the nearer thumb. When the thumbs coincide, drag left to move the low end or right to move the high end. Neither thumb can pass the other. Tab focuses the whole control. The ring marks the end that the keys will move, initially the low end. Each press of Space switches ends once without writing the variable.

Both components use the variable name as the title. Use `title => ''` to hide it and `readout => FALSE` to hide the values. Size the component in its parent layout. Style the `rail`, `fill` and `thumb` marks under `component[module="avenger.controls"][type=slider]` or `component[module="avenger.controls"][type=range_slider]`. The range slider also has an `active-end` mark for keyboard focus.

Both sliders use `AGGREGATE`. To filter rows, put the selection `SET` **after** the query that calls the SQL control. A component writes its target at the call, so earlier statements still see the preceding value. The example below lets you switch the filter off, edit the range and turn it back on.

```sql
IMPORT MODULE fixture.*;
IMPORT MODULE avenger.controls.*;
DECLARE enabled BOOL DEFAULT TRUE;
DECLARE mass STRUCT<low FLOAT64, high FLOAT64>;
DECLARE picked SELECTION;

FROM penguins
|> AGGREGATE layout(
     checkbox(&enabled, label => 'Filter by mass'),
     range_slider(&mass, body_mass_g, title => 'Body mass (g)'),
     flex_direction => 'column', gap => 10
   ) AS controls;

SET picked = IF(enabled AND mass IS NOT NULL,
                body_mass_g BETWEEN mass.low AND mass.high, NULL)
  OPTIONS (id = 'mass_filter');

FROM penguins |> WHERE picked |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart
```

The range initially spans the fitted domain, but `mass` stays `NULL` until an edit. Disabling the filter removes this writer's clause and preserves the range. Dragging back to the full domain writes both endpoints. That predicate still excludes missing and out-of-range values.

[Two independent filters in a Quarto report](../examples/selection-set/reports/filters.av.qmd) shows how to combine a range with a category list.

| Control | Variable | Display when the value is NULL |
|---|---|---|
| `slider` | Numeric domain type | Thumb at the low end |
| `range_slider` | `STRUCT<low T, high T>` for numeric type `T` | Thumbs at both ends |
| `radio` | Item type | No item or the clear item if supplied |
| `dropdown` | One value of type `T` | Clear label, placeholder or empty message |
| `checkboxes` | `ARRAY<T>` of checked items in domain order | No checks |
| `checkbox` | `BOOL` | Unchecked |

An explicit `DEFAULT` can seed the variable. Omitting it on a typed declaration and specifying `DEFAULT NULL` have the same effect. A refit can move a thumb without assigning a value. Escape during a drag restores the original value, including `NULL`. Text input has separate initialization rules below.

- Give sliders, radio groups and checkbox lists either a column expression to summarize or a `domain`. Checkboxes for a single Boolean and text inputs take neither.
- Without `domain`, each SQL slider fits the minimum and maximum finite values of its column. An explicit domain overrides the column. An empty input without bounds leaves the control inactive. A `checkbox` has no domain.
- Fit controls over stable input rows. The SQL sliders and choice components reject input that depends on their own target. Specify a fixed domain or skip the writer with `selected(picked, exclude => 'mass_filter')`. Use the `SET` ID here. The control ID identifies the visual control.
- `text_input` accepts `title`, `width`, `orient` and `classes`. A title takes the same forms as in a mark, as `title => title('Search', font_size => 12)`.
- Use `id` to style a control, for example `#mass_control`. An omitted ID is generated in script order, as for a mark.
- Declare each control ID once across the script, including its Quarto cells. To control two charts, put one slider in a sidebar or beside the plots in a `vconcat`. Both queries can read the variable it sets.
- Use `IF(enabled AND origins IS NOT NULL, origin IN UNNEST(origins), NULL)` for a checkbox list. After a user unchecks the last item, the empty array matches no rows. Selecting every known item still excludes unknown items. A radio clear item sets its variable to `NULL`.
- Choose the predicate in SQL. For a threshold use `score >= minimum`, for equality use `score = wanted`, and for a half-open bin use `score >= start AND score < start + 5` with a slider step of 5. A slider's step controls its motion.
- For a global selection the last writer wins. A brush can replace the SQL clause while the checkbox stays checked and the slider retains its value. Moving the slider again writes a new clause. Use the default intersect resolution to keep both filters active.
- One control sets a variable. `SET` can't assign the variable, before the control or after it, and two controls cannot set the same variable. A `SET` of another variable can read the variable, and is computed again when the control moves, as is each query that reads either. A `DEFAULT` that reads it keeps the value from the control's first value. A window of `avenger view` runs the graph of its chart again with the control's value, and so does a Quarto page, for the charts of every cell of its document.
- A control alone, or a control of `hconcat` or `vconcat`, draws in a cell of its own, so a `vconcat` of controls is a panel. Passing controls in `controls => [...]` on a mark or a `layer` places them in the guide area of that plot, with the plot's legends, on the side of each control's `orient`. Controls are not positional arguments of `layer(...)`, and a `layer` with only `controls` and no marks is an error, since no plot holds them. A facet or a concat of the charts of a mark or `layer` with `text_input` in `controls => [...]` draws one widget for its plots. A widget in a cell of its own stands once: a concat of the charts of groups that each hold such a cell is an error, so write the widget once, beside the concat.

```sql
IMPORT MODULE fixture.*;
DECLARE query STRING DEFAULT '';
IMPORT MODULE avenger.controls.text_input;

FROM penguins
|> WHERE query = '' OR species = query
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => bill_depth_mm,
    controls => [text_input(&query, placeholder => 'Species')],
   ) AS chart
```

```sql
IMPORT MODULE fixture.*;
DECLARE bins INT64 DEFAULT 20;
DECLARE least FLOAT64 DEFAULT 3000;
IMPORT MODULE avenger.controls.slider;

FROM penguins
|> AGGREGATE vconcat(
    slider(&bins, domain => [5, 50], step => 5),
    slider(&least, body_mass_g),
   ) AS controls;

FROM penguins
|> WHERE body_mass_g >= least
|> AGGREGATE mark_bar(x => bin(flipper_length_mm, maxbins => bins), y => COUNT(*)) AS chart
```

### Color picker

Import `avenger.controls.color_picker` and call `color_picker(&ink)` with a
`STRING` variable. The picker reads CSS colors with `COLOR_HEX`. A changed
color writes lowercase `#rrggbb` or `#rrggbbaa` with alpha last. Selecting
the same color keeps the original spelling, so choosing `#f00` when `ink`
contains `'red'` leaves it as `'red'`.

| Option | Effect |
| --- | --- |
| `palette` | An ordered array of CSS colors. NULL uses 16 swatches. An empty array hides the palette. The first of several equivalent colors wins. NULL and invalid entries report their zero-based offset. |
| `title` | Caption above the field. Defaults to the variable name. An empty string hides it. |
| `allow_custom` | Defaults to TRUE. FALSE requires a nonempty palette and commits immediately on selection. A current value outside the palette stays visible. |
| `alpha` | TRUE shows the opacity rail. A translucent current color or swatch also enables opacity editing. |
| `clear_label` | A nonblank label offers a choice that writes NULL. Omit it to hide this action. |
| `disabled` | TRUE keeps the current value visible and skips the picker in keyboard navigation. |

Click the field or press Enter or Space to open it. Tab and Shift+Tab move
between controls. Arrows browse swatches. When a hex or field edit matches
a swatch, keyboard navigation resumes from that swatch. In palette-only mode, click or
press Enter or Space to select one. In custom mode, preview a swatch or
drag horizontally for saturation and vertically for brightness. Use the
hue rail to change the hue. On a short canvas, separate S and V rails
replace the two-dimensional field. Arrows step by one degree or percentage
point. Page Up and Page Down step by ten. Home and End reach the limits.

The hex field accepts three or six digits with an optional `#`. When
opacity is available it also accepts four or eight digits. Invalid edits
keep the last valid preview and disable Apply. Choose Apply or press Enter
in the hex field to commit. Cancel, Escape, leaving the popup or clicking
outside discards the draft. Clearing in custom mode also needs confirmation.

A slashed sample means NULL. A transparent color such as `#ff000000`
retains its RGB channels and remains distinct from NULL. An invalid
incoming string shows a warning and remains editable. Opening the picker
leaves both unset and invalid inputs unchanged.

See [Orders](../examples/color-picker/orders.av.sql) for a hosted picker and
[Brand](../examples/color-picker/brand.av.sql) for a restricted palette.

### Text input

`text_input(&search)` edits one line of text. Declare the `INOUT` variable with a non-null `STRING` default. The field preserves case and whitespace. The `placeholder` is plain text that appears when the field is empty. This scalar component takes a literal `id`, `classes` and a guide `orient` in `controls`. Its plain `title` defaults to the variable name. Use `title => ''` to omit the caption. Set width in CSS or with `item()`. Tab focuses the field and selects its contents. Clicking its caption also focuses the field. The component ID identifies the field in focus events. Style the whole control with `component[type=text_input]` and use `layout#editor` inside it for the field background, border and padding. See the [CSS example](../avenger-style/README.md#text-input).

Use `FROM one_row |> SELECT` for a single field independent of the rows being filtered. A scalar call follows the query's row count. A field in the `controls` of a mark stays available when a filter removes every row from the aggregate.

`update => 'input'` is the default. Each edit updates the variable. Use `update => 'submit'` to keep edits in the field until Enter. Tab and loss of focus preserve the draft. By default Escape restores the last published string. In submit mode, `clear_on_submit => TRUE` clears the field after Enter and leaves the variable at the submitted value. Clearing defaults to `FALSE`.

In submit mode, `initial_text => edit_title` loads a private draft when the field appears. Supply a non-null, single-line `STRING`, including `''` for an empty draft. The expression may read a variable and must be independent of the input rows. Opening a field leaves its variable and counter alone. Recomputing the initial text, moving the field or switching focus preserves the draft. Escape restores the initial text until an accepted submission or an external change to the bound variable replaces it. Removing and reopening the field starts a fresh draft.

`autofocus => TRUE` asks to focus a newly mounted field and select its contents. When a chart update adds the field, the chart must have keyboard focus in its host and no component, tool or widget may still hold focus. The first eligible field in Tab order wins. Any chart update can add a field, including a scheduled query or a variable change. The initial load, a redraw of an existing field, and returning focus to the chart do not trigger autofocus. Wait for the field to appear before typing. Input received while a query is still preparing goes to the current view.

`submissions` is an optional named `OUT INT64` parameter. Declare its variable without a default. The editor supplies zero before the first query runs. Enter increments the count in either mode, including for empty or repeated text. A component that forwards this output declares it as `OUT`. Omit the argument when the count is unnecessary.

```sql
IMPORT MODULE avenger.controls.*;
DECLARE search STRING DEFAULT '';
DECLARE guess STRING DEFAULT '';
DECLARE attempts INT64;

FROM one_row
|> SELECT vconcat(
    text_input(&search, placeholder => 'Search movies…'),
    text_input(&guess, submissions => &attempts, update => 'submit',
               clear_on_submit => TRUE, title => 'Guess')
) AS controls;

FROM one_row |> SELECT search, guess, attempts
```

The submitted text and count change together. Two submissions of `apple` leave `guess` at `apple` and advance `attempts` twice. A query that runs after several submissions sees the latest string and the total count. It cannot recover intermediate strings. The editor keeps a private draft. In a browser, copy and cut use the selection from the last completed update. If an earlier input is still pending, cut copies the selection and skips deletion. A canvas does not provide a full input method editor.

The [todo example](../examples/todo/README.md) uses a single editor for different tasks. A change to the submission count commits the latest text to the previously active task. If several submissions arrive before the next evaluation, the count includes each one and only the last text is available.

Run [the movie filter and guessing example](../examples/text-input/fields.av.sql) with `avenger view examples/text-input/fields.av.sql`. Type `z` in the filter to clear the results, then delete it to bring them back. In the second field, submit the same title twice to see the count advance.

#### SQL-owned drafts

Use `text_input(value => draft, id => 'field')` when several actions can
change one string. Supply a non-null single-line `STRING` expression that
does not read the input rows. This form has no default caption. Omit
`&target`, `submissions`, `initial_text` and `clear_on_submit`. The field
always delivers edits immediately.

Each edit emits `input` with the full string in `keys.field.text`.
Enter emits `submit` with the current text once outside composition.
Both events carry `mark_id = 'field'` and reach the declaring scope.
Keep partial input in the draft, even if it fails validation. Returning
the same text preserves the caret and selection. A different value replaces
the text.

The [Reset example](../examples/popups/reset.av.sql) uses one `SET`
statement to apply typing and restore the original title. The field and
button each supply events to that statement.

## Components

A component is a view with the state that it keeps, behind one call. `CREATE COMPONENT` defines it with parameters and a body between `BEGIN` and `END`. The body holds `DECLARE` statements, then `SET` and `CREATE TABLE` statements, then one query, its view, whose one column is the chart that a call returns. Each call is an instance: the statements of the body run for it alone, with variables and tables of its own, and the call draws its view.

```sql
DECLARE apples INT64;
DECLARE pears INT64;

CREATE COMPONENT counter(
    OUT n_clicks INT64,
    label STRING NOT AGGREGATE,
    color STRING DEFAULT 'steelblue' NOT AGGREGATE,
) OPTIONS (description = 'A button that counts its clicks')
BEGIN
    SET n_clicks = IFNULL(n_clicks, 0) + (
        FROM NEW_EVENTS(avenger.events)
        |> WHERE type = 'click' AND mark_id = 'button'
        |> AGGREGATE COUNT(*)
    );
    FROM one_row
    |> AGGREGATE layer(
        mark_rect(
            x => value(0),
            x2 => value(1),
            y => value(0),
            y2 => value(1),
            fill => value(color),
            id => 'button',
        ),
        mark_text(
            x => value(0.5),
            y => value(0.5),
            text => format('%s: %d', label, n_clicks),
            fill => 'white',
            interactive => FALSE,
        ),
        width => 160,
        height => 50,
       ) AS chart;
END;

FROM UNNEST([STRUCT('Apples' AS fruit, IFNULL(apples, 0) AS n), ('Pears', IFNULL(pears, 0))])
|> AGGREGATE vconcat(
    hconcat(
        counter(&apples, 'Apples', id => 'apples'),
        counter(&pears, 'Pears', color => 'seagreen', id => 'pears'),
    ),
    mark_bar(x => fruit, y => n, height => 200),
   ) AS chart
```

- A component or tool can require alternatives with `OPTIONS (at_least_one_of = ['col', 'domain'])`. List at least two distinct optional input parameters. A call must supply one or more of them. Analysis checks which arguments are present, so a supplied expression can evaluate to NULL or have no input rows. For example, `radio(&chosen)` is an error, while `radio(&chosen, species)` remains valid when a filter removes every row.
- A parameter without a mode, or with `IN`, is a value. With `NOT AGGREGATE` it is a constant of the call, which every statement of the body reads, and its `DEFAULT` lets a call leave it out. Without `NOT AGGREGATE` it is a row parameter. The body and view read one column per row parameter through `FROM GROUP ROWS`, using the parameter names. An ordinary row parameter may specify `DEFAULT NULL`. Omitting that argument supplies a null on every input row and preserves the row count. A `COLUMN` parameter always requires a column reference. A component with row parameters is called in the items of a pipe `AGGREGATE`, and its view can read all of the rows. With `GROUP BY`, each panel has its own instance and the view reads the rows of that group. A component without row parameters is a scalar, so its call goes in `|> SELECT` or in the argument of a composition. A table parameter is an error.
- `OUT` and `INOUT` parameters are targets: variables of the script that the instance writes. The call passes a declared variable of the target's type with `&`. The body reads and sets the target by the parameter's name, and a query of the script that reads the variable follows the instance. An `OUT` target starts as `NULL`, so the `DECLARE` of its variable takes no `DEFAULT`, and a call can leave it out, which gives the instance a variable of its own. An `INOUT` target starts from the `DEFAULT` of the caller's variable, so the script gives the starting state, and a call gives it always. A variable has one writer: an instance, a widget, or a `SET`.
- A parameter of `ANY TYPE` takes the type of each instance: a `NOT AGGREGATE` parameter takes the type of its argument, or of its `DEFAULT` when the call leaves it out, and a row parameter the type of its argument's column. A target of `ANY TYPE` takes the type of the caller's variable, so a call gives it always, and a `SET` of the body coerces its value to that type, as a `SET` of the script does: `SET v = 2` writes an `INT64` or a `FLOAT64` variable, and `SET v = 2.5` is an error for an `INT64` variable, which takes `CAST`. The body and the view are checked with the types of each instance, so an error that a type causes appears at the call that gives the type.
- `INOUT name SELECTION` is a selection target. The call passes a declared selection with `&`, and the body reads it by the parameter's name in a select tool, a `WHERE`, a restyle, and `selected`. The body can also assign a predicate to the target with `SET`. Several instances can write one selection. A select tool over a row parameter tests the caller's column, so `brush_histogram(&picked, body_mass_g)` writes clauses on `body_mass_g`, and `FROM penguins |> WHERE picked` holds. A selection target without `INOUT`, and a body that declares a selection, are errors.
- `id` names the instance, as a nonempty string literal without whitespace or dots. Ids ignore case, so two ids that differ only in case are an error. A call without an `id` takes one that names the component and its number, such as `counter_1`, and skips the ids that the script writes. The marks and the widgets of the view have ids qualified by the instance, as `apples.button`, and so do its plots, axes, legends, and compositions. Each component or tool ID has one defining call per scope, even across Quarto cells. Several charts can read its outputs. Separate parent instances can each name a child `button`. A call above its definition is an error. So is a facet of charts that show one instance in two panels, as the charts of the rows of an `EXTEND` that calls a component, when the query runs.
- A component takes no name of a function, and a function no name of a component. The body reads its parameters, its own variables and tables by their names, and the script's temporary tables and functions, so it declares no name of a parameter. It reads none of the script's variables, and none of the pipe `WITH` names of the query that calls it. The variables and the tables that it creates are private to the instance. An error of the body appears at the instance's call, after the name of the component.
- In `avenger.events`, a body reads `mark_id` as the id of its own mark, as `'button'`, and as `NULL` on a mark outside the instance, so `counter` counts only the clicks on its own button. `keys.button` and `inverted.button` take the local id too. A component reads pointer moves anywhere on the charts. A visible SQL tool reads pointer input across the plots of its own chart, including empty space. Both read keyboard input while their instance has focus, as `OPTIONS (focusable = TRUE)` below describes. The script reads the instance's id in `mark_id`, as `'apples'`, for an event on any mark of the instance. A body takes a `SET` on a schedule and `avenger.previous`.
- In a stylesheet, the element `component` is the instance of a `CREATE COMPONENT` and `tool` is the instance of a `CREATE TOOL`, whose id is the instance's id: `component#apples mark#button` selects the mark `button` of the component instance `apples`, `tool#mean mark#rule` selects the mark `rule` of the tool instance `mean`, and `#button` selects the mark `button` of every instance.
- In the script, `exclude => 'mass'` skips every selection writer of the instance `mass`, and `exclude => 'mass.bars'` skips one of them. In the body, `exclude => 'bars'` names the instance's own mark.

#### Reading an argument title

`ARGUMENT_TITLE(parameter)` returns a nullable `STRING` in the body or view of a SQL component or tool. Write a single formal parameter name without `&`, even for a target. Lookup is case-insensitive and uses the enclosing declaration, so a column of the same name cannot hide the parameter.

```sql
CREATE COMPONENT caption(v ANY TYPE, label STRING DEFAULT NULL NOT AGGREGATE)
BEGIN
    FROM one_row
    |> SELECT text_box(COALESCE(label, ARGUMENT_TITLE(v), 'Untitled')) AS chart;
END;

FROM UNNEST([1, 2, 3]) AS mass
|> AGGREGATE caption(x(mass, title => 'Mass (g)')) AS chart
```

The caption displays **Mass (g)**. Row arguments use the same title as a mark channel. An explicit channel title wins over a column title, then the usual column name or expression wording applies. A title can depend on a scalar variable, as in `title => UPPER(heading)`. It cannot depend on individual input rows. The result is an ordinary string. Use plain text rendering for names.

- A variable or selection passed as `&show_grid` gives `'show_grid'`, even while its value is NULL. If a wrapper passes `&enabled` to another wrapper which passes `&target` to a child, the child still sees `'show_grid'`. A private variable keeps its local name.
- A variable passed to a `NOT AGGREGATE` parameter also supplies its name. Forwarding that parameter as `n`, `(n)` or `x((n))` preserves the name. Literals, NULL, omitted defaults and omitted `OUT` targets give SQL NULL. An explicit empty title stays empty. For a label override, `COALESCE(label, ARGUMENT_TITLE(target))` preserves `label => ''`.
- Reading the title alone does not read or set a target, consume scale or axis options, or require `FROM GROUP ROWS`. A component with a row parameter still belongs in `AGGREGATE`. Ordinary functions cannot inspect the arguments of a surrounding component.

#### Reading the rows of a component or tool

`FROM GROUP ROWS` sees the rows that reach the calling `AGGREGATE` after filtering. Each row contains only the row arguments under their parameter names, with the declared conversions applied. A grouped call has a separate input and private state for each panel. A caller can leave an existing panel empty. Use ordinary SQL empty-input rules, for example `COUNT(*)` gives zero. Keep scalar outputs private when a grouped call would give the same variable multiple writers.

The [species picker](../examples/quarto-events/charts/species_radio.av.sql) calls [radio](src/library/standard/avenger/controls.av.sql), which computes the visible choices when its mass filter changes. Its input stream carries clicks and keystrokes. Each action uses the current choices, so a click on a species that has disappeared can be ignored. Key presses can reuse the list without scanning the source again.

```sql
IMPORT MODULE fixture.*;
CREATE COMPONENT species_list(category STRING)
BEGIN
    DECLARE choices ARRAY<STRING>;
    SET choices = ARRAY(
        FROM GROUP ROWS AS input
        |> WHERE input.category IS NOT NULL
        |> SELECT DISTINCT input.category
        |> ORDER BY category
    );
    FROM UNNEST(choices) AS label
    |> AGGREGATE mark_text(y => label, text => label) AS chart;
END;
FROM penguins |> AGGREGATE species_list(species) AS chart
```

Use the input as the leftmost source of a query in a reactive variable `SET` (including a tuple), a private `CREATE TABLE` or `CREATE VIEW`, or the final view. A nested pipe aggregate owns the `GROUP ROWS` of its own items. Each read of the caller's rows works like a view, so the optimizer can prune unused columns and push filters down. Independent reads can evaluate a volatile argument separately. Use a private `CREATE TABLE` when several consumers need the same values for a refresh.

A `DECLARE DEFAULT`, an explicit schedule, a selection predicate and an event stream cannot read this input, directly or through a view. A timer can read a materialized table. A variable `SET` or a typed table can combine the projection with `NEW_EVENTS`. Reading the rows directly in that statement can scan them on each delivery.

A state input cannot depend on a current scalar output of the instance or a sibling in the same aggregate, even through a view. Use an independent upstream filter. Previously scheduled values follow the usual `avenger.previous` rules. A selection with a SQL `SET` writer is published after the state statements run, so it cannot filter their input, even with `exclude`. Apply it to a downstream query instead.

#### Column parameters

A component or tool declares which arguments must identify columns. The call uses the same syntax for all three kinds of input.

| Parameter | Argument | What the body reads |
|---|---|---|
| `v FLOAT64` | A row expression such as `grams / 1000.0` | A column named `v` in `FROM GROUP ROWS` |
| `v FLOAT64 COLUMN` | A named column such as `grams` | The local column `v` and the caller's field name and type for selection predicates |
| `v FLOAT64 NOT AGGREGATE` | One value for the call | A value available to each statement |

In `SET sel = v BETWEEN lo AND hi OPTIONS (id = 'range')`, declare `v` with `COLUMN`. The analyzer checks this requirement when it analyzes the body at a call. The modifier also works with `ANY TYPE`. If another component forwards a row parameter to `v`, declare that parameter with `COLUMN` too. The selection tests the original field even when each component uses a different local name. Guards and bounds can use private variables and `NOT AGGREGATE` parameters. They cannot use row values.

To filter on a computed value, name it in a shared view, for example with `|> EXTEND grams / 1000.0 AS kg`. Pass `kg` to the writer and keep it in the queries that read the selection. Use a separate instance ID to write a filter on another column.

The call with `id => 'mass'` owns `mass.range`. Inside that instance, `exclude => 'range'` skips this writer. Outside it, `exclude => 'mass.range'` skips the writer and `exclude => 'mass'` skips the entire instance, including its private parts. If the statement omits its ID, the local name starts with `set_sel` for the target `sel`.

#### Repeat a brush by panel

In [the island example](../examples/selection-set/reports/panels.av.qmd), each island has a mass brush. Both brushes contribute to `picked`. A row on Dream should ignore the Dream brush and still satisfy the Biscoe brush. Use `selected(picked, exclude_partition => 'mass')` in the `WHERE` before `GROUP BY island`.

| Filter | Clauses the row must satisfy for an intersect selection |
|---|---|
| `WHERE picked` | Every active brush, even in a detail query without `island` |
| `WHERE selected(picked, exclude => 'mass')` | Every writer outside `mass` |
| `WHERE selected(picked, exclude_partition => 'mass')` | Writers outside `mass` and the mass brushes on other islands |

Both options accept an id or an array of ids. A component id includes its private parts. An ungrouped writer contributes at most one clause, so both options skip it. The query infers panel columns from the writer. Keep those columns in scope with their original names and types. The key identifies the clause to skip. It adds no condition on the rows. Use exclusions in a query filter. A mark restyle tests the complete selection.

Group by named columns and use the same columns in `facet_wrap`, `facet_row` or `facet_column`. A repeated tool needs the facet keys to route input to the right instance. Returning each plot in a separate row loses that information. Compute totals with `ROLLUP`, `CUBE` or `GROUPING SETS` in a separate aggregate from the repeated call.

Project expressions under names before the filter. Place a selection filter in its own `WHERE` immediately before the aggregate. The input before this filter supplies the panel keys when the document opens. A panel keeps its control when a selection hides all its rows. A new source needs a new binding. Use a stable relation for the keys. Scheduled tables and variables cannot supply the key set. Materialize volatile expressions such as `RAND()` in a table first so each panel reads the same values.

Each panel has its own variables, materialized tables and selection clauses. A scheduled private table needs a column list. Inside its component, `avenger.previous.counts` reads the previous rows of that panel's `counts` table. A repeated call can take a shared read-only argument or write a shared selection. A shared scalar `OUT` or `INOUT` target would have several writers. Keep that scalar inside the component or draw a single control outside the facet. Native widget leaves cannot serve as panels.

The plot that receives the press keeps the drag through release or cancellation. A focused panel receives keyboard events. The component still refers to its marks by their local names.

A component with a row parameter and a selection target, called twice, puts a brush on two histograms, which narrows the rows of a scatter plot:

```sql
IMPORT MODULE fixture.*;
DECLARE picked SELECTION;
IMPORT MODULE avenger.tools.select;

CREATE COMPONENT brush_histogram(
    INOUT sel SELECTION,
    v FLOAT64,
    maxbins INT64 DEFAULT 20 NOT AGGREGATE,
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_bar(
        x => bin(v, maxbins => maxbins),
        y => COUNT(*),
        tools => [select(&sel, type => interval(channels => ['x']))],
        width => 260,
        height => 140,
        id => 'bars',
       ) AS chart;
END;

FROM penguins
|> AGGREGATE hconcat(
    brush_histogram(&picked, body_mass_g, id => 'mass'),
    brush_histogram(&picked, flipper_length_mm, maxbins => 12, id => 'flipper'),
   ) AS controls;

FROM penguins
|> WHERE picked
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, color => species) AS chart
```

`CREATE TOOL` defines a tool, whose view draws over the plot of its host. A tool is called only in `tools => [...]` on a mark or a `layer` (alongside built-in plot tools such as `navigate()`, `tooltip()`, and `select(...)`), and the marks of its view stand on the host plot's scales and fit none of them: they add nothing to a domain, a default title, a default zero, or the edges of bins. So a tool adds a decoration or an editor to a chart, and the chart keeps its scales:

An ordinary row parameter requires `FROM GROUP ROWS` somewhere in the state statements or the view. If every row parameter has `COLUMN`, the view can omit `FROM GROUP ROWS` and draw from `one_row`. It still takes its arguments in an `AGGREGATE`. The tool can keep writing a filter when no rows reach the plot. For example, [range_brush](../examples/selection-set/modules/filters.av.sql) takes a `FLOAT64` column because numeric pointer positions in `inverted` have that type. The [host plots](../examples/selection-set/reports/ranges.av.qmd) supply fixed domains so users can drag across an empty plot.

```sql
IMPORT MODULE fixture.*;
DECLARE clicks INT64;
DECLARE mean_mass FLOAT64 DEFAULT (FROM penguins |> AGGREGATE AVG(body_mass_g));

CREATE TOOL mean_rule(OUT n_clicks INT64, spot FLOAT64 NOT AGGREGATE)
BEGIN
    SET n_clicks = IFNULL(n_clicks, 0) + (
        FROM NEW_EVENTS(avenger.events)
        |> WHERE type = 'click' AND mark_id = 'rule'
        |> AGGREGATE COUNT(*)
    );
    FROM one_row
    |> AGGREGATE layer(
        mark_rule(x => spot, stroke => 'firebrick', stroke_width => 2, id => 'rule'),
        mark_text(
            x => spot,
            y => value(0.95),
            text => format('%d clicks', n_clicks),
            align => 'left',
        ),
       ) AS chart;
END;

FROM penguins
|> AGGREGATE mark_bar(
    x => bin(body_mass_g),
    y => COUNT(*),
    tools => [mean_rule(&clicks, mean_mass, id => 'mean')],
   ) AS chart
```

- A channel of the view that the host does not encode, such as a `color`, takes a scale and a legend of its own. `inverted.<id>` in the body gives the pointer through the host's scales, also in a drag that starts off every mark.

A tool can snap a guide to the nearest visible value. This tool takes a position in host coordinates and draws on the host scale. Its query sees the same filtered input as the plot.

```sql
IMPORT MODULE fixture.*;
CREATE TOOL snap(v FLOAT64, point_x FLOAT64 NOT AGGREGATE)
BEGIN
    DECLARE nearest FLOAT64;
    SET nearest = (
        FROM GROUP ROWS
        |> WHERE v IS NOT NULL
        |> ORDER BY ABS(v - point_x), v
        |> LIMIT 1
        |> SELECT v
    );
    FROM one_row |> AGGREGATE mark_rule(x => nearest) AS chart;
END;
FROM penguins |> WHERE body_mass_g > 4000
|> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm,
                         tools => [snap(body_mass_g, 4200)]) AS chart
```

A SQL tool draws inside its host plot. Declare plot-level interactions such as `navigate()` on the host plot itself. A stylesheet can hide the whole tool, for example on a narrow screen.

```css
@container (width < 400px) {
  tool#mass { display: none; }
}
```

While hidden, the tool continues running SQL and retains its state. It receives no pointer or keyboard input, even from empty space on the plot. Hiding a tool during a drag sends it `mouse_cancel` so it can discard the preview. A focused tool receives `blur`. Showing the tool again restores neither the drag nor the focus. Hiding just a mark inside a tool leaves the tool listening, which lets a brush use an invisible mark to read coordinates.

Each `CREATE COMPONENT` call makes one box around the view it returns. Select the box with `component#orders` and its plot with `component#orders > plot`. The box owns its padding, border and background. Its child keeps its own ID, title, attribution and guides. The [orders and revenue example](../examples/canvas/orders.av.sql) uses `vconcat(..., resolve => resolve(x => 'shared'))` to synchronize the dates in two cards. Each card fits the shared domain to its own drawing width.

Pass a component call in `controls => [...]` on a mark or a `layer` to place its entire view in one slot. It can return a plot, label, widget, layout, concat, wrap or facet. A component cannot be a positional argument of `layer(...)`. Use a tool to draw marks over the host plot.

For a one-off group, pass a scalar `layout(...)` directly in `controls`. You can also pass a `text_box(...)` as a separate label. Each call occupies one slot below the plot. The [toolbar](../examples/canvas/toolbar.av.sql) puts a swatch, a slider and its readout in one slot.

```sql
IMPORT MODULE avenger.controls.slider;
DECLARE frame INT64 DEFAULT 35;

FROM one_row
|> AGGREGATE mark_canvas_rect(
     x => 0, y => 0, width => frame, height => 24,
     coord => canvas(view_box => [100, 24]),
     controls => [
       layout(
         item(
           slider(&frame, domain => [0, 100], step => 1, title => '', readout => FALSE),
           flex_grow => 1
         ),
         text_box(frame, measure_over => [100]),
         gap => 8, align_items => 'center'
       )
     ]
   ) AS chart
```

The literal array takes direct calls to widgets, components, `layout` and `text_box`. Put marks or a `layer` inside a layout to give them independent coordinates and scales. To share coordinates with the host, put the marks in its `layer`. Each mark inside a layout aggregates the same group of input rows as the host. A scalar label can read a group key or an aggregate such as `COUNT(*)`.

A hosted layout can contain nested layouts, labels, components, widgets and plots. A widget inside it occupies its own cell. Put a shared widget beside the group of panels instead of repeating the widget cell in every panel. A plot in a hosted view can have its own title and attribution. It cannot host another set of controls. An inline layout adds no component ID or keyboard focus stop. Its children keep their own IDs and bindings.

The [player component](../examples/canvas/modules/transport.av.sql) puts a reset button, slider and frame number in one row. The [standalone player](../examples/canvas/player.av.sql) selects `player(&frame, id => 'player')` as its chart. The [hosted player](../examples/canvas/hosted-player.av.sql) uses `controls => [player(&frame, id => 'player')]` on a bar chart.

This slider takes the full width of the plot and sets its height to 40 pixels.

```sql
IMPORT MODULE fixture.*;
DECLARE least FLOAT64 DEFAULT 4000;

CREATE COMPONENT mass_slider(INOUT v FLOAT64, col FLOAT64)
OPTIONS (orient = 'bottom')
BEGIN
    SET v = IFNULL((
        FROM NEW_EVENTS(avenger.events)
        |> WHERE type IN ('mouse_down', 'cursor_moved') AND inverted.track.x IS NOT NULL
        |> ORDER BY seq DESC
        |> LIMIT 1
        |> SELECT ROUND(inverted.track.x / 50) * 50
    ), v);
    FROM GROUP ROWS
    |> AGGREGATE MIN(col) AS lo, MAX(col) AS hi
    |> AGGREGATE layer(
        mark_rule(
            x => x(lo, scale => scale(zero => FALSE)),
            x2 => hi,
            y => value(0.5),
            stroke_width => 6,
            id => 'track',
        ),
        mark_symbol(x => v, y => value(0.5), size => 300, id => 'thumb'),
        height => 40,
       ) AS chart;
END;

FROM penguins
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => bill_depth_mm,
    fill => value(IF(body_mass_g >= least, 'steelblue', 'lightgray')),
    controls => [mass_slider(&least, body_mass_g, id => 'mass')],
   ) AS chart
```

- Each side keeps controls in call order. Use `[guide]` to select a hosted root, for example `component[guide] { orient: left; }`. The default side is bottom. The call's `orient` overrides `OPTIONS (orient = ...)` on the definition. Both override a normal stylesheet declaration. An `!important` rule can override either. A single plot without a length along its side takes a line of its own. Set `width` at the top or bottom, or `height` at the left or right, to give it a fixed length. Use `min_width` and `preferred_width` (or their height counterparts) for a flexible plot.
- A layout occupies one slot. The host packs controls by minimum length, then shrinks them from their natural sizes or shares extra room among controls that can grow. Wrapping inside a slot uses the flex items' bases. Set `flex_wrap => 'wrap'` on the layout to enable it.
- An empty result, such as `layout(NULL)` or a component returning `layout_agg` over no rows, takes no slot. A childless `layout()` still creates a box.
- Wrap a widget, component, layout or label in one `item` to place the whole control. For example, `controls => [item(fps(id => 'meter'), position => 'absolute', position_area => 'center', top => 8, right => 8)]` puts the meter inside the drawing area. An absolute child within a layout leaves the group itself in its slot.
- With `position => 'absolute'`, the control reserves no side space. By default offsets use the outer chart or facet panel, including guides and gutters. With `position_area => 'center'`, they use the drawing area, including the fitted view box of a canvas. The drawing area clips paint and new hits. A captured drag can continue outside it. Each panel keeps its own anchor and its original scale sharing.
- Use `position_anchor` to select a named host or plot area. A missing or ambiguous anchor produces a warning and restores the ordinary side. A widget shared by several plots needs a unique explicit anchor to float. Relative positioning shifts the control but preserves its slot. The [hosted player](../examples/canvas/hosted-player.av.sql) switches between absolute and normal placement in CSS.
- Set the wrapper’s position, edges, anchors, width and height, minimum and maximum sizes, self-alignment and classes. Its options override the inner view per property. Keep IDs and orientation on the control. Flex sizing, grid placement and `reserve` apply only to children inside a layout. A stylesheet may reuse those declarations on a hosted root, where they have no effect.
- A standalone row fills the available width. A hosted row stays compact unless a child can grow. For example, with 400 pixels after gaps, a 120-pixel button group and a 160-pixel player with `item(rail, flex_grow => 1)` get 120 and 280 pixels. With no growth, the player keeps 160 pixels. A stretched child can request space across a row or column. Grid layouts can grow along fractional tracks or stretched auto tracks.
- The stylesheet sets `offset` to 12 pixels for widgets, components and inline views. Use `layout.toolbar[guide] { offset: 4px; }` to change the gap for an inline group with class `toolbar`. Each control sits that far from the near edge of its line. The largest offset in the line sets the gap between controls. Use `component#mass { offset: 20; }` to change the offset of one instance.
- Hosted views omit axes, grid lines, plot borders and legends by default. A local scale can request an axis or legend explicitly, for example `x(v, axis => title('Frame'))`. The view reserves space for it. Standalone views retain their usual guides.
- A component fits its own scales by default. Add `OPTIONS (inherit_scales = ['color', 'size'])` to its definition to read those scales from a host without changing the host's domain, palette or legend. Each requested channel matches independently and exactly. If the host supplies `color` alone, the component still fits `size` locally. A host's `fill` cannot supply `color`. Standalone calls use local scales.
- Several host layers can share a matching scale. If they use independent scales for a requested channel, share the scale or remove that channel from `inherit_scales`. Positions always stay local. Direct encodings such as `value('red')` bypass scales.
- A drag that starts on a control stays with the control: `inverted.<id>` gives the pointer through the control's scales, and a pointer past its edge gives the value at the edge.
- A `layer` with only `tools` or `controls` and no marks is an error, since no plot holds them.
- A pipe `WHERE` above the call, in its query, that reads a target of the call warns when the view reads the call's rows and the call gives no `domain`, since the filter changes the rows that the view fits as the target moves.
- `classes` assigns CSS classes to this component or tool instance. Use an array of string literals, such as `['Primary', 'compact']`. Each name must be nonempty and contain no whitespace. Both `NULL` and `[]` leave the instance without classes. For example, `badge(id => 'Build', classes => ['Primary'])` matches `component#Build.Primary[type=badge]`. The spelling of the ID and class names matters in CSS.
- `id`, `classes` and `orient` are reserved call options. Give each at most once, by name. Option names ignore case. A tool draws over its host plot, so `orient` on a `CREATE TOOL` definition or call is an error.

A stylesheet can select a component or tool by its declaration name (`type`) and the module that defines it (`module`). Both attributes use ASCII lowercase. A script-local declaration has no `module` attribute. Importing `team.ui.Badge` as `tag` still matches `component[module="team.ui"][type=badge]`. These attributes and classes belong to the instance. Use a descendant selector such as `tool.accent mark#rule` to style its marks.

Use `OPTIONS (focusable = TRUE, activation_keys = ['Space', 'Enter'])` to style a component or tool with `:active` while a listed key is held. Use event key names or individual printable characters. Tab moves focus and Escape cancels, so neither is an activation key. Releasing the key or losing focus ends keyboard feedback. The option adds no click or SQL update. Handle the actual command in the body. See [CSS interaction states](../avenger-style/README.md#pointer-and-keyboard-feedback).

`OPTIONS (focusable = TRUE)` gives each instance a keyboard stop. Tab visits components, tools and native widgets in composition order. A focusable parent precedes its children. Shift+Tab visits the same stops in reverse. A shared widget appears once at its first declaration. CSS placement and reflow leave that order unchanged. Hidden, disabled, fully clipped and zero-size controls have no stop.

- A press focuses the deepest eligible owner of the target, including marks and labels in private parts. On empty plot space or a host mark, a single eligible tool takes focus. With zero or several eligible tools the nearest focusable containing component takes focus, or focus clears. A press outside a control clears focus. Escape cancels the current gesture and retains focus.
- Only the focused body receives keyboard rows. It receives its own `focus` and `blur` transitions with `mark_id = '.'`. A focus row from Tab retains `key = 'Tab'`. On a handoff the outgoing body receives blur before the incoming body receives focus. A held key cannot transfer its repeat or release to the next control.
- A body sees `focused = '.'` for itself. On ordinary rows it sees an immediate part or widget by its local ID and a deeper descendant by the immediate part ID. Other owners, including another panel of the same call, appear as `NULL`. The script sees the public instance ID even when focus moves between private parts. Both transitions remain observable.
- A key row carries the domains of the visible plots inside its owner, including private parts. For example, the parent can read the x domain of its low knob’s points with ``domain.`lo.points`.x``. Pointer position and inversion still refer to the pointer target.
- The body of an instance without the option reads no key row and no `focus` or `blur` row, and a test of `type` against one of their types is an error, with a help that adds the option.
- An instance is one stop of the Tab key, also when its view holds several plots.
- While an instance has the focus from the Tab key, or from a key pressed after a press gave it the focus, the chart draws one focus ring around the component box or a ring around each plot of a tool. The selectors `component:focus-visible` and `tool:focus-visible` style the ring with the outline properties. `OPTIONS (focus_ring = FALSE)` draws none, for a view that draws its own ring. `focus_ring` without `focusable = TRUE` is an error.

A module holds `CREATE PUBLIC COMPONENT`, `CREATE PRIVATE COMPONENT`, `CREATE PUBLIC TOOL`, and `CREATE PRIVATE TOOL`. A script calls a public component or tool through an import, as `controls.toggle(...)` after `IMPORT MODULE controls`, or `toggle(...)` after `IMPORT MODULE controls.*`. The body of a module's component or tool reads the items of its module, its private functions among them, and the names that the module's imports bind, and none of the script's.

The view of a component can call other components. Each private part has its own state and can receive focus independently. Here Tab visits the two knobs inside a passive wrapper.

```sql
DECLARE low FLOAT64;
DECLARE high FLOAT64;

CREATE COMPONENT knob(OUT v FLOAT64)
OPTIONS (focusable = TRUE)
BEGIN
    SET v = IFNULL(v, 0) + (
        FROM NEW_EVENTS(avenger.events)
        |> WHERE (type = 'click' AND mark_id = 'thumb') OR (type = 'key_release' AND key = 'Space')
        |> AGGREGATE COUNT(*)
    );
    FROM one_row
    |> AGGREGATE mark_symbol(x => value(0.5), y => value(0.5), size => 300, id => 'thumb') AS chart;
END;

CREATE COMPONENT span(OUT lo FLOAT64, OUT hi FLOAT64)
BEGIN
    FROM one_row
    |> SELECT hconcat(knob(&lo, id => 'lo'), knob(&hi, id => 'hi')) AS chart;
END;

FROM one_row
|> SELECT span(&low, &high, id => 'r') AS chart
```

- Only the view calls components. A call in another statement of a body is an error.
- A part's head, which checks its call and binds its targets and its `NOT AGGREGATE` arguments, and its body run after the body of its instance and before its view, as an instance of the script runs before the statement that calls it. Its targets name the variables of its instance, as `&lo` names the target `lo` of `span`, and its arguments read the parameters of its instance. A part's own variables are those of its instance's id, its own id, and their names, as `r.hi.v`.
- A variable keeps one writer through the parts: two parts that write one target of their instance, and a part that writes a variable that a `SET` or a widget of a component above it also writes, are errors at the call of the instance.
- A part's id is its own `id`, or `{component}_{n}` counted among the calls of the view. In the chart, its marks have its id after its instance's, as `r.lo.thumb` for an instance `r` of `span`.
- Each body reads the `mark_id` of its own marks by their ids and of each part as the part's id, so a click on `r.lo.thumb` is on `thumb` in the body of `knob`, on `lo` in the body of `span`, and on `r` in the script. A part's id that the id of a mark of the view also takes is an error.
- `exclude => 'r'` in the script skips the clauses of every selection writer of `r` and of its parts, and the body of `span` skips those of one part by the part's id, as `exclude => 'lo'`.
- When focus moves from `lo` to `hi`, the script sees `blur` and `focus` with `mark_id = 'r'` and `focused = 'r'`. In `lo`, the blur has `mark_id = '.'` and `focused IS NULL`. In `hi`, both fields of the focus row are `'.'`.
- A part's `component` or `tool` stands under its instance's, so `component#r component#lo mark#thumb` selects the `thumb` of one part and `component#r mark#thumb` selects the `thumb` of each. Each focusable part styles its own outline.
- A component that calls itself, directly or through other components, is an error at the call that closes the cycle. A control part in `controls => [...]` of a view that draws as a control itself is an error, since a control holds no controls.
- The view of a module's component calls the components of its module, its private ones too, and those that the module's imports bind, so the public components of a module can share private parts.

## Targets of a call

`&` marks the target of a call, the variable or the selection that the call writes: the target of a widget, the selection of `select`, and a target of a component. A read of a variable or a selection takes no `&`, as `WHERE picked`.

- `&` stands at the start of an argument, before a name.
- A target without `&` is an error, with a help that adds it. `&` on an argument that is no target is an error, with a help that removes it.
- `&` says that the call writes the target, and nothing of whether it reads it: `OUT` and `INOUT` targets both take it.
- A selection that a body passes on to a tool takes `&` again, as `select(&sel, ...)` in the body of `brush_histogram(&picked, ...)`.

## Cartesian insets and flexible plot sizes

Use `coord => cartesian(inset_x => 7)` on a mark to reserve 7 CSS pixels at
each end of its horizontal scale. A 14 px thumb can reach both ends of a
100 px plot with its center at 7 or 93. A resize to 300 px moves the right
endpoint to 293. The plot still accepts input over its entire width.

```sql
FROM one_row
|> EXTEND 50 AS position_x
|> AGGREGATE mark_symbol(
     x => x(position_x, scale => scale(domain => [0, 100]), axis => FALSE),
     size => 196, stroke_width => 0,
     coord => cartesian(inset_x => 7),
     min_width => 60, preferred_width => 160, max_width => 320, height => 20
   ) AS chart
```

- `inset_x` and `inset_y` are finite, nonnegative distances. Both default to
  zero. Reversing a scale also reverses its inset endpoints. The axes and
  grids use the same positions as the marks. Grid lines and marks that span
  an unspecified dimension still cross the whole plot. Band and point padding
  apply inside the inset interval. Set `coord` on a mark in a layer. Plots sharing
  a position scale must agree on its inset. They use a common width for a
  shared `x` or a common height for a shared `y`. The largest minimum and
  smallest maximum must leave at least one size that fits every plot.
- In an inset margin, pointer inversion uses the nearest endpoint. The event's
  raw `px` and `py` stay unchanged. If the two margins meet or overlap, the
  chart warns and suspends drawing marks and pointer input there until the
  scale has room again. A zoomed domain survives the resize.
- `min_width`, `preferred_width` and `max_width` size the drawing area. Axes,
  legends and titles need extra room. Use the corresponding `_height` options
  vertically. A minimum can be zero. A preference must be positive and lie
  within the bounds. It takes priority over a discrete scale's step size or
  a canvas's natural size. Without a preference, those sizes still take
  priority over the stylesheet's intrinsic size. Use a fixed `width` or
  `height` without a minimum or preference on that axis. On a `layer`, a fixed
  length replaces the marks' minimum, preference and maximum on that axis.
  A minimum or preference on the layer replaces the marks' fixed length.
  Otherwise the bounds from different marks must agree.
- In CSS, target `plot-area` for the drawing surface. The preferred sizes map
  to `contain-intrinsic-width` and `contain-intrinsic-height`. In a `layout`,
  `item` sizes the entire child including its guides. For example,
  `layout(item(rail, flex_grow => 1), label)` lets the rail use spare width.

## Color conversions

`COLOR_HEX(color)` parses a supported CSS color and returns lowercase
`#rrggbb` or `#rrggbbaa`. Alpha comes last. Opaque colors use six digits.

`COLOR_TO_HSV(color)` returns a struct with fields `h`, `s`, `v` and `a`.
Hue is in degrees and is zero for gray. Saturation, brightness and alpha
range from 0 to 1. `COLOR_FROM_HSV(h, s, v[, a])` returns a hex string
and defaults to full opacity. Hue wraps every 360 degrees. Invalid colors
and out-of-range unit channels return NULL.

The [color field](../examples/popups/color-field.av.sql) draws a saturation
ramp under a black overlay of increasing opacity. Tab moves between the
palette and the field. Arrow keys change the focused part.

## Drawing in canvas coordinates

Use `mark_canvas_rect`, `mark_canvas_rule`, `mark_canvas_symbol`, `mark_canvas_line`,
`mark_canvas_path`, `mark_canvas_text`, `mark_canvas_image` and `mark_canvas_shape` in an
`AGGREGATE`.
Positions are numeric expressions in drawing units. The origin is at the top left.
The x coordinate increases to the right and y increases downwards. By default,
one drawing unit is one CSS pixel. An unsized canvas has a natural size of 200 by 200.
A missing position in a column skips the row or breaks a line. As on other marks,
a bare `NULL` argument leaves the channel unset. Use `value(CAST(NULL AS FLOAT64))`
for an explicit null coordinate.

```sql
FROM one_row
|> AGGREGATE layer(
     mark_canvas_rect(x => 1, y => 1, width => 12, height => 12, corner_radius => 2),
     width => 14, height => 14
   ) AS chart
```

A rectangle takes either an endpoint (`x2`) or an extent (`width`) with `x`.
The same rule applies to `y`. An omitted axis spans the drawing. The mark's
`width` and `height` size the rectangle. Use `layer` to size its plot.
In a stylesheet, `plot[type=canvas] > plot-area` selects the plot's drawing
rectangle, including any gutters. For example, `plot[type=canvas] > plot-area { width: 320px; }`
sets the width of the plot while leaving the rectangle mark's width alone.

For a resizable drawing, give a mark `coord => canvas(view_box => [240, 120])`.
The optional four-number form is `[x, y, width, height]`. Layers of one canvas
share the same view box. Avenger scales the drawing uniformly, centers it and
clips it at the fitted edges. A host that supplies only the width or height
gets the other dimension from the view box's aspect ratio. When both are fixed,
any remaining space forms gutters. Text, strokes, images and shapes resize with
the drawing. Symbol `size` is an area in square drawing units.

`mark_canvas_shape` draws the `geometry` of each row, a [`GEOMETRY`](#geometry). The
coordinates of the geometry are drawing units. Polygons are filled and stroked, lines
are stroked and points draw as symbols. The mark ignores the column's CRS.

Canvas positions have no scales, axes or navigation. Non-position encodings such
as `color` retain their usual scale behavior. Use a keyed point selection or read
`inverted.ball.x` and `inverted.ball.y` for a mark with `id => 'ball'`. Both
coordinates are `FLOAT64` in drawing units. A press in a gutter misses the drawing.
A drag that starts inside stays at the nearest edge when it leaves.

Try `avenger view examples/canvas/playfield.av.sql` and click to move the ball.
Resize the window and check that clicks still place the ball under the pointer.

## Options of charts

A constructor builds an option of a chart, such as `scale(zero => FALSE)` for a scale or `polar(inner_radius => 0.5)` for a mark's `coord`. Its arguments are constants. Only an argument of a chart function takes a constructor: a mark, a widget, a composition, a channel function, or a constructor in them. Elsewhere its name is an error that names where it belongs. The name resolves by the option that the argument expects, so one name builds different options in different places: `type => log(base => 2)` is a log scale in `scale(...)`, where `LOG(x)` elsewhere is GoogleSQL's, and `type => point(...)` is a point scale in `scale(...)` and a point selection in `select(...)`.

A named argument takes one of three forms:

1. An ordinary value: a literal, an array, a struct, a script variable, or a string that names a member of a choice, as `type => 'log'` and `range => 'tableau10'` do.
2. The constructor named after the argument, as `scale => scale(zero => FALSE)`.
3. One level down, a constructor named after an argument of that constructor: `scale => pin(1000, position => 'low')` is short for `scale => scale(pin => pin(1000, position => 'low'))`. No form skips more than one level.

An element of an array takes the constructor that its argument names, as `levels => [level(...)]` and `fields => [field(...)]` do, or a member of a choice, as `tools => [navigate(), tooltip()]` does. `NULL` leaves an argument unset.

A shorthand is an ordinary value that fills a plain field of the argument's own option: `title => 'Mass'` fills the text of a title, `axis => FALSE` hides an axis, `scale => 'log'` picks the type of a scale, and `tracks => [200, 400]` fills the length of each track. A shorthand never fills a field of a child, so `axis => 'Bill length'` is an error, and `axis => title('Bill length')` sets the axis title by form 3.

The options of a chart follow the parts of its stylesheets. A part with text of its own nests: `axis(labels => labels(angle => -45))` sets what `axis > label { angle: -45 }` sets. A part that only draws is a prefix: `axis(tick_stroke => 'gray', grid_stroke_width => 0.5)`. A style option takes the name of its stylesheet property with underscores, and its keywords, as `text_align => 'end'` and `white_space => 'nowrap'`. `value_placement` places the values that a guide marks, its ticks, grid lines, labels, and swatches, as `axis(value_placement => 5)`, and `tick` names only the tick marks.

A value always wraps in its constructor: where `foo => v` is valid, `foo => foo(v)` is valid too and means the same, so named arguments can follow the value, as in `title => title('Mass', font_size => 14)`. A constructor takes its shorthand at position 0, and every other argument by name. A shorthand can be valid at position 0 when it is not valid alone: `pin(1000, position => 'low')` is a pin, and `pin => 1000` is an error, since a pin needs its position.

```sql
IMPORT MODULE fixture.*;
FROM penguins
|> AGGREGATE mark_symbol(
    x => x(bill_length_mm, axis => title('Bill length (mm)')),
    y => y(body_mass_g, scale => 'log', axis => axis(grid => FALSE)),
    title => title('Penguins', subtitle => 'Palmer Archipelago'),
   ) AS chart
```

## Layout

Every example follows the style of [STYLE.md](STYLE.md), which avenger-sql-syntax's formatter writes. A call that fits in 100 columns stays on one line. A call that doesn't fit breaks after its `(`, with one argument on each line, 4 spaces deeper than the line on which the call starts, followed by a comma, and its `)` on its own line at that line's depth. A pipe operator's line has the depth of its keyword, column 3 after `|> `, and the arguments of a call that it opens are 4 spaces deeper than its `|>`, so the arguments of a mark in `|> AGGREGATE` start at column 4, and its `)` lines up with `AGGREGATE`. A comma after the last argument keeps a call broken.

```sql
IMPORT MODULE fixture.*;
IMPORT MODULE avenger.tools.*;

FROM penguins
|> AGGREGATE mark_symbol(
    x => x(
        bill_length_mm,
        title => 'Bill length (mm)',
        axis => axis(labels => labels(angle => -45), grid => FALSE),
    ),
    y => y(
        body_mass_g,
        scale => scale(type => log(base => 2), pin => pin(1000, position => 'low')),
    ),
    color => color(
        species,
        scale => scale(range => 'tableau10'),
        legend => legend(orient => 'bottom', columns => 2),
    ),
    stroke => 'black',
    tools => [navigate(), tooltip(nearest => TRUE, max_radius => 20)],
   ) AS chart
   GROUP BY island
```

## Transforms

- `bin` and `timeunit` are window functions with named options, as in `bin(body_mass_g, maxbins => 30) OVER ()`. Each returns a struct, such as the `start` and `end` of a bin. Without `extent`, `bin` takes the range of its rows without what the conditions of a `WHERE` test of a selection, so the bins of a histogram below `WHERE brush` hold still while a reader moves the brush, and another filter still narrows them. `timeunit` chooses its unit from the same rows when the call gives no `unit`. `extent_ignores => 'none'` and `unit_ignores => 'none'` take the range and the unit from the rows that every condition keeps, as a chart that bins only the rows that a brush selects does.
- `stack(value, offset) OVER (PARTITION BY region ORDER BY product)` stacks numbers and returns the bounds of each row's layer, `STRUCT<start FLOAT64, end FLOAT64>`, as for the segments of a stacked bar. `PARTITION BY` gives the stacks, and `ORDER BY`, which a call outside a mark's channel requires, the order of the layers from the bottom. `offset` is `'zero'`, the default, where positive values stack up from zero and negative values down from zero, `'normalize'`, where the absolute values stack from 0 to 1 as fractions of their stack's total, or `'center'`, where the absolute values stack centered on zero. A `NULL` or NaN value has no layer: its bounds are `NULL`, and it adds nothing to its stack. With `'normalize'`, each layer of a stack whose total is 0 has the bounds 0 and 0.
- `lump(category, n => 3) OVER (PARTITION BY g)` keeps the heaviest categories of each partition and lumps the rest into an Other group. `weight` and `keep` set the weight and the rule.
- `impute(key, [groups], value_column, value => 0)` adds the rows that each group lacks, as `|> CALL impute(...)` or in `FROM`.

## Row patterns

`MATCH_RECOGNIZE` finds runs of rows that match a pattern, with GoogleSQL's syntax and one row for each match:

```sql
IMPORT MODULE fixture.*;
FROM prices
|> MATCH_RECOGNIZE(
    PARTITION BY symbol
    ORDER BY day
    MEASURES first(day) AS start_day, last(up.price) AS high
    PATTERN (dn+ up+)
    DEFINE dn AS price < prev(price), up AS price > prev(price)
   )
```

## Recursive queries

`|> RECURSIVE UNION {ALL | DISTINCT}` runs a term on the rows of its input, and again on the rows of its last run, until a run gives no row. The term is a subpipeline, whose operators run on the rows of the last run, or a query in parentheses that reads them by the alias, as `(FROM reached |> ...) AS reached`. The rows after the operator have the names and the types of the input. With `DISTINCT`, a row that the result holds already is left out, and doesn't run again. The open cells that steps from the cell (0, 0) reach:

```sql
IMPORT MODULE fixture.*;
FROM cells
|> WHERE x = 0 AND y = 0 AND open
|> SELECT x, y
|> RECURSIVE UNION DISTINCT WITH DEPTH AS steps (
     |> JOIN cells AS n ON ABS(n.x - reached.x) + ABS(n.y - reached.y) = 1 AND n.open
     |> SELECT n.x, n.y
   ) AS reached
```

- `WITH DEPTH [AS name] [MAX n | BETWEEN lo AND hi]` adds a column, `depth` without a name, of the number of the run of each row, 0 for the rows of the input. The term doesn't see it, and `DISTINCT` doesn't compare it. `MAX n` stops after the run `n`, and `BETWEEN lo AND hi` also leaves out the rows of the runs before `lo`, which still run. A bound is an integer, a query parameter, or a declared variable, so a slider can set it.
- The term reads the rows of the last run once, and not in an expression subquery. An operator over them doesn't aggregate, sort, limit, or sample them, or call a window function or a table function on them. They aren't on the side of an outer join that the join fills with `NULL`s, in a set operation with `DISTINCT`, or on the right of `EXCEPT`. `BY NAME` and `STRICT CORRESPONDING` match the columns of the term to those of the input by name.
- `|> WITH RECURSIVE name AS (query)` lets each query of the clause read each name of the clause. A query that reads its own name is recursive: its last operator is `|> UNION {ALL | DISTINCT} (term)` with one argument, the term, which reads the name, and the operators before it don't. `WITH DEPTH` follows the query, as in `name AS (query) WITH DEPTH MAX 10`.
- A recursion runs at most 500 runs after its input, and a row of one more run is an error. A recursion doesn't read a column of the query around it.

## Table function parameters

A table function can select fields by role. Here the same definition can summarize a different measure or group by a different set of columns on each call.

```sql
IMPORT MODULE fixture.*;
CREATE TABLE FUNCTION summarize(
    src ANY TABLE,
    measure COLUMN<FLOAT64> OF src,
    keys COLUMNS OF src DEFAULT []
) AS (
    FROM src
    |> AGGREGATE SUM(measure) AS total GROUP BY keys
);

FROM sales |> CALL summarize(units, [region, month]);
FROM summarize(keys => [region], measure => units, src => TABLE sales);
```

A pipe binds the first table parameter. In either call, positional arguments precede named arguments. A selector takes an unqualified identifier from the named relation. `COLUMNS` also accepts a list of identifiers, in order, with no repetitions. A `COLUMN` selector accepts `DEFAULT <column>` to bind an omitted argument to a column of that name on the source table, and `COLUMNS` accepts `DEFAULT []` or `DEFAULT [col1, col2, ...]`. The optional type applies to each read. It leaves the source columns unchanged. A selector type may also use an open struct bound `STRUCT<field TYPE, ...>` (or `STRUCT<...>` for any struct) matching any `STRUCT` column (including a `CREATE TYPE` structural alias) that contains at least those named fields; reads and dotted `SET` assignments in the body are restricted to the declared bound fields while extra fields on the caller's struct are preserved.

Use `measure` or `COLUMN(measure)` to read the selected field, and `measure.x` or `COLUMN(measure).x` to read fields of a struct selector. Caller column names are unavailable in the body, even when qualified as `src.measure`. Use `src.*` to forward the whole row. A name the body introduces, as in `SELECT measure AS amount`, is available by name in later operators. Selector parameters take precedence over local names. Use a distinct alias for a local column. `keys` or `COLUMNS(keys)` expands in `SELECT`, `GROUP BY`, `PARTITION BY` and `ORDER BY`. An empty list contributes no keys. Use the explicit spelling in `USING`, `SELECT * EXCEPT`, `SELECT * REPLACE`, pipe `SET`, pipe `DROP`, pipe `RENAME` and the `IN` list of an `UNPIVOT`: bare names in those positions refer only to columns the body introduced. `DROP` and `UNPIVOT` take both `COLUMN(k)` and `COLUMNS(ks)`; `SET`, `RENAME` and `REPLACE` take `COLUMN(k)` only. Pipe `SET` also supports dotted field assignments on struct columns and struct selectors, as in `|> SET pos.x = pos.x + 1, pos.y = pos.y + 1` or `|> SET COLUMN(pos).x = pos.x + vel.x * step` (including nested paths such as `COLUMN(ship).pos.x`), grouping updates to the same column into a single `REPLACE_FIELDS` call. The right side of `RENAME` takes a name or `COLUMN(out)`. In `UNPIVOT`, an unlabeled selector column takes the caller's column name as its label, and a label after `COLUMNS(ks)` is an error. Assigning or replacing through a typed selector coerces the value to that type. Join two different table arguments with `ON` and a selector for each side. A selector follows a direct read through a rename, and a column changed through its selector in `SET`, `REPLACE` or `RENAME` stays the column of that selector for later operators. Dropping it and creating a new field with the same name makes the selector invalid.

```sql
IMPORT MODULE fixture.*;
CREATE TABLE FUNCTION scale(src ANY TABLE, measure COLUMN<FLOAT64> OF src, factor FLOAT64) AS (
    FROM src
    |> SET COLUMN(measure) = measure * factor
    |> WHERE measure > 0
);

FROM sales |> CALL scale(units, 2.0);
```

```sql
CREATE TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>;
CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64>;

CREATE TABLE FUNCTION step_pos(
    src ANY TABLE,
    dt FLOAT64,
    pos COLUMN<STRUCT<x FLOAT64, y FLOAT64, ...>> OF src DEFAULT pos,
    vel COLUMN<Vec2> OF src DEFAULT vel
) AS (
    FROM src
    |> SET
        COLUMN(pos).x = pos.x + vel.x * dt,
        COLUMN(pos).y = pos.y + vel.y * dt
);

FROM UNNEST([
    STRUCT(
        NEW Body { x: 1.0, y: 2.0, r: 5.0 } AS body,
        NEW Vec2 { x: 10.0, y: -4.0 } AS vel
    )
]) AS row
|> SELECT row.*
|> CALL step_pos(0.5, pos => body);
```

```sql
CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64>;

CREATE FUNCTION nudge_x(p STRUCT<x FLOAT64, ...>, dx FLOAT64) AS (
    REPLACE_FIELDS(p, p.x + dx AS x)
);

FROM UNNEST([NEW Body { x: 1.0, y: 2.0, r: 5.0 }]) AS b
|> SELECT nudge_x(b, 3.0) AS moved;
```

```sql
IMPORT MODULE fixture.*;
CREATE TABLE FUNCTION annotate(src ANY TABLE, flag COLUMN NAME DEFAULT NULL)
RETURNS TABLE<src.*, COLUMN(flag) BOOL> AS (
    FROM src
    |> IF flag IS NOT NULL THEN (
        |> EXTEND FALSE AS COLUMN(flag)
    )
);

FROM sales |> CALL annotate(flag => imputed);
```

`COLUMN NAME` takes an output identifier or a nonempty string literal. A null default permits omission or an explicit `NULL`. Either choice omits the field from the result. A required name or a named default rejects `NULL`. Test presence in a pipe `IF`. A name cannot supply a runtime value.

A leading `src.*` includes all visible input fields, even selected ones. `src.* EXCEPT (keys, measure)` omits the fields bound to those selectors. Each remaining field keeps its original type. Declare any additional columns after the star. `AS COLUMN(measure)` uses the name of a single input selector and `AS COLUMN(flag)` uses an output name. Result names must be unique.

## Choices of a pipeline

Use `IF` to choose which operators the analyzer plans. Use `CASE` to choose a result when a query runs. In both forms the first true condition wins. False and null continue to the next condition. An omitted `ELSE` passes through the input, just like `ELSE ()`.

### Analysis-time IF

`|> IF condition THEN (subpipeline) [ELSEIF condition THEN (subpipeline) ...] [ELSE (subpipeline)]`

All conditions must be constant Boolean expressions. The analyzer checks every condition and evaluates them in order until one is true. It parses every branch and resolves names and types only in the selected branch. The selected operators can change the columns, keep an alias or sort the result as they would directly in the pipeline.

```sql
CREATE TABLE FUNCTION choose_shape(src ANY TABLE, detail BOOL DEFAULT FALSE) AS (
    FROM src
    |> IF detail THEN () ELSE (|> AGGREGATE COUNT(*) AS total)
);

FROM UNNEST([1, 2]) AS n |> CALL choose_shape(detail => TRUE)
```

A condition can use literals, type tests, module constants and SQL scalar or table function parameters bound to constant arguments, including defaults. Use `BOOL`, `INT64`, `FLOAT64`, `STRING` and `NULL` with parentheses, arithmetic, comparisons, `NOT`, `AND`, `OR`, `IS [NOT] NULL`, `CAST` and `SAFE_CAST`. A column, a declared variable, a query parameter, a subquery or a function call requires a runtime choice.

### Runtime CASE

`|> CASE WHEN condition THEN (subpipeline) [WHEN condition THEN (subpipeline) ...] [ELSE (subpipeline)] END`

The branches give the same names of columns in the same order, and each column takes the common type of its branches, as in a set operation. A branch reads the range variables of the input, and the rows after the operator have none, so `|> AS name` names them. A variable, which a checkbox can set, switches a chart between the rows and their means:

```sql
IMPORT MODULE fixture.*;
DECLARE detail BOOL DEFAULT FALSE;
FROM penguins
|> CASE WHEN detail THEN (|> SELECT species, body_mass_g)
   ELSE (|> AGGREGATE AVG(body_mass_g) AS body_mass_g GROUP BY species) END
|> AGGREGATE mark_symbol(x => species, y => body_mass_g) AS chart
```

- A condition that reads no column of the input and calls no volatile function outside a subquery is scalar: a declared variable, a query parameter, or a subquery, such as `(FROM penguins |> AGGREGATE COUNT(*)) > 10000`. The scalar conditions choose one branch for every row before the rows run, and only that branch runs, on an input of no rows too. The rows keep the order of the branch.
- A condition that reads a column of the input is per-row, and so is each condition after it. Each row goes to the branch of the first condition that holds, and `FALSE` and `NULL` pass it on. The rows of every branch come out with no order, and an `ORDER BY` that ends a per-row branch has a warning. A branch that no row reaches gives no rows, even an aggregate without groups. When scalar conditions come first, they choose first, and the per-row conditions run when none of them holds.
- A subquery of a condition doesn't read a column of the input. A per-row condition holds no `IN` or `EXISTS` of a subquery: join the rows of the subquery before the pipe `CASE`, and test a column of the join. An aggregate or a window function in a condition is an error outside a subquery.
- A per-row pipe `CASE` doesn't take the rows of the last run of a recursion, so a recursive term writes such a choice with a `CASE` expression or `WHERE`. A pipe `CASE` doesn't read a column of the query around it.

## Rows of a group

`FROM GROUP ROWS [[AS] alias]` reads the rows of the group of a pipe `AGGREGATE`, as GoogleSQL's short form does. It is the `FROM` of a scalar, `EXISTS`, or `ARRAY` subquery in an item of the `AGGREGATE`, and the subquery runs once for each group, with any operators. The penguins of each species, with the islands of its heavy ones:

```sql
IMPORT MODULE fixture.*;
FROM penguins
|> AGGREGATE
  COUNT(*) AS n,
  ARRAY(
    FROM GROUP ROWS
    |> WHERE body_mass_g > 4500
    |> SELECT DISTINCT island
    |> ORDER BY island
  ) AS heavy_islands,
  EXISTS(FROM GROUP ROWS AS p |> WHERE p.sex IS NULL) AS has_unknown_sex
  GROUP BY species
```

- The rows have the columns of the input of the `AGGREGATE`. Without an alias, the range variables of the input name them. With an alias, the alias names them, and a range variable of the input names a key of the group, as `penguins.species` in `(FROM GROUP ROWS AS p |> SELECT penguins.species || '-' || p.island |> LIMIT 1)`. A column of the input that is not a key of the group is an error.
- For a group without rows, as the one group of an `AGGREGATE` without `GROUP BY` over no rows, a scalar subquery gives `NULL`, `EXISTS` gives `FALSE`, `ARRAY` gives `NULL`, and `COUNT(*)` in a subquery gives `0`. A scalar subquery of more than one row is an error.
- In the body of a SQL aggregate function, `GROUP ROWS` is the rows of the call, with a column for each aggregate parameter. A `NOT AGGREGATE` parameter is a constant of the call. A call takes no `OVER`, and the call is not in a mark's channel. After an operator of the subquery drops the column of a parameter, its name is an error.
  ```sql
IMPORT MODULE fixture.*;
  CREATE AGGREGATE FUNCTION heavy_count(mass FLOAT64, least FLOAT64 NOT AGGREGATE)
  AS ((FROM GROUP ROWS |> WHERE mass > least |> AGGREGATE COUNT(*)));

  FROM penguins |> AGGREGATE heavy_count(body_mass_g, 4500) AS heavy GROUP BY species
  ```
- In a [component or tool](#reading-the-rows-of-a-component-or-tool), the source reads the projected row arguments of its call.
- `GROUP ROWS` in another place is an error: in `WHERE`, `SELECT`, `EXTEND`, `ORDER BY`, or `GROUP BY`, in an aggregate's argument or a mark's channel, in a subquery of the subquery, or in a `JOIN`'s query. `IN` over `GROUP ROWS` is an error, which `EXISTS(FROM GROUP ROWS |> WHERE column = value)` replaces. So is `GROUP ROWS` in an `AGGREGATE` with `GROUPING SETS`, `ROLLUP`, `CUBE`, or `()`, or whose input reads a column of a query around it, and a subquery over `GROUP ROWS` that reads a column of a query around the `AGGREGATE`.

## Events

Use [`avenger interact`](../avenger-cli/README.md#scripted-interaction) to replay input offscreen, inspect event rows and selections, and record a chart. The command advances the clock of scheduled statements with the script.

The built-in stream `avenger.events` supplies pointer, keyboard, focus, reload and scheduled variable events.

Inside a component or tool, keep the event stream independent of the caller's data. Capture mark keys in the stream. Resolve them against the current domain in the consuming `SET`. A filter change can refresh that domain without replaying consumed events.
A stream consumes new rows in order. An ordinary query reads a finite input. Use
`NEW_EVENTS(source)` in a variable `SET` or a typed table to connect the two.

```sql
IMPORT MODULE fixture.*;
DECLARE picked STRING;

CREATE EVENT STREAM taps AS (
  FROM avenger.events
  |> WHERE type = 'click' AND mark_id = 'bars'
  |> SELECT keys.bars.species AS choice
);
SET picked = IFNULL((
  FROM NEW_EVENTS(taps) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT choice
), picked);

FROM penguins
|> WHERE picked IS NULL OR species = picked
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart
```

- A row has `seq`, the place of its event from 1, `ts`, its time, and `type`: `mouse_down`, `mouse_up`, `mouse_cancel`, `cursor_moved`, `cursor_left`, `mouse_wheel`, `key_press`, `key_release`, `click`, `double_click`, `focus`, `blur`, `reload`, or `set`, the row of a variable below. It has the `button` of a press, a release, or a click, the `key` of a key event, the modifier keys `shift`, `alt`, `ctrl`, and `meta`, and whether a tool of the chart `consumed` the input. `px` and `py` are the position of the pointer in the pixels of its chart, `mark_id` is the `id` of the mark under the pointer, `mark_type` the mark function that drew it, as `mark_symbol`, and `mark_role` the roles from the root of the chart down to the mark, joined by dots, as `boxplot.outliers`, or `NULL` when no node on the path has a role. `instance` is the index of the instance there. The name in `focused` identifies the owner before the event, or after the move on a `focus` or `blur` row, subject to the reader's scope. On these transition rows `mark_id` names the owner gaining or losing focus.
- After `py`, `wheel_x` and `wheel_y` are the horizontal and vertical amounts of a `mouse_wheel` row in notches, as `FLOAT64`. One line or 100 logical pixels is one notch. Positive amounts move content right and down respectively. Both values are present, including zero for a stationary axis. Other rows have `NULL` in both columns. A pinch on a page gives vertical travel of one notch for each factor of 1.2 by which the fingers spread. The amounts have no navigation limit.
- Consecutive wheel rows of one chart with the same `shift`, `alt`, `ctrl` and `meta` combine until the host takes the rows. The row holds the sum on each axis, even when it is zero, and `consumed` is true if any input was consumed. All other input fields come from the latest row. An intervening move or any other row starts a new run. The log gives each combined row one `seq`. A native window takes rows once per frame. A browser can take rows after each input, so row counts can differ for the same travel.
- A mark with an `id` has a field of its name in three struct columns. `keys.bars` holds the `keys` of the mark `bars`, with the names and the types of their columns, in the rows of an event on an instance of the mark. `inverted.bars` holds the position of the pointer through the scales of the mark, as `inverted.bars.x`, in the rows of an event in a plot that draws the mark, on an instance or not. `domain.bars` holds the domains of the scales of its positions, as arrays, in the same rows and in key rows while its instance has the keyboard focus, and a navigation changes them from the row after its input. A facet with an `id` has a field in the struct column `facet`, as `facet.panels.island`, which holds the key of the panel of the event.
- A statement has the fields of the marks and of the facets that it names, which are those of the other statements of the script, above the read or below it. So a read of the events of a mark stands in another statement than the mark.
- A chart follows the events of its own mark through a name with a declared type, as `picked` above: the read stands above the statement of the mark, which reads the variable. The declaration is the type of a `DECLARE`, or the column list of a temporary table, as `CREATE TABLE picked (species STRING) AS ...`. Without it, the read has an error that names the declaration to add. A statement of a mark that does not read the result of the read needs no declaration.
### From input to chart state

Start a stream with `FROM avenger.events`, an earlier stream or `MERGE_EVENTS`. Use
`WHERE`, `EXTEND` and `SELECT` for deterministic work on each row. Use
`MATCH_RECOGNIZE` to recognize a gesture. Stream patterns already run in sequence order
and do not take `ORDER BY`, `AFTER MATCH SKIP`, or `OPTIONS`. An optional
`PARTITION BY expr [, ...]` clause tracks independent concurrent patterns per key tuple
(for example simultaneous keyboard holds, per-mark state machines, or multi-pointer
input) using deterministic row-local expressions over any groupable key type except
mixed `INTERVAL` or `CHART` (`NULL` keys form their own partition). Each partition
maintains isolated matcher state, `PREV(column, n)` history, running measure
accumulators, `MATCH_NUMBER()` from 1, and `MATCH_ROW_NUMBER()` from 1. Output rows
preserve chronological sequence order across interleaved partitions. Partition state is
bounded to 1,024 partitions with deterministic LRU eviction: idle partitions are evicted
first, live streams fall back to evicting the stalest active partition, and completed
streams fault if all 1,024 partitions hold unsettled matches simultaneously. Reloading
the script resets all partitions cleanly. In `DEFINE`, `PREV(column)` and
`PREV(column, n)` read an earlier input column within the same partition up to a literal
offset of 16 rows (`NULL` when fewer than `n` prior rows exist); `NEXT` is not allowed.

`MATCH_RECOGNIZE` has two stream forms:

- **Completed matches** (without `ALL ROWS PER MATCH`): accept any non-empty, unanchored
  stream pattern and emit one row per match in settlement order once the match settles,
  projecting any `PARTITION BY` expressions before the measures (name computed
  `PARTITION BY` expressions in an earlier `|> EXTEND` or drop them in a following
  `|> SELECT`). `MEASURES` accepts immutable expressions over `FIRST`, `LAST`, `COUNT`,
  `COUNTIF`, `MIN`, `MAX`, `SUM`, `AVG` (without `DISTINCT`, `WHERE`, `ORDER BY`,
  `HAVING`, `LIMIT`, or null-treatment modifiers), `MATCH_NUMBER()`, bare `PARTITION BY`
  columns, and aggregated `CLASSIFIER()` or `MATCH_ROW_NUMBER()`. Use this form for
  patterns that must wait to settle, such as `PATTERN (press move+ release)`.
- **Live matches** (`ALL ROWS PER MATCH`): emit each matched row immediately on arrival
  with no later retraction, keeping all input columns followed by any `MEASURES` (even
  when `PARTITION BY` is present). The pattern must be **prefix-closed** — after every
  matched label, the match can end without another row — so
  `PATTERN (press (move | wheel)* (release | cancel)?)` passes while
  `PATTERN (press move+ release)` fails because a match cannot end after `press`.
  `MEASURES` accepts running values of the same constant-state aggregates (`FIRST`,
  `LAST`, `COUNT`, `COUNTIF`, `MIN`, `MAX`, `SUM`, `AVG`, global or variable-qualified,
  over the rows of the match so far), plus `CLASSIFIER()`, `MATCH_NUMBER()`, and
  `MATCH_ROW_NUMBER()` either bare (for the current row) or inside those aggregates.
  Unaggregated input columns (including `PARTITION BY` columns, such as `x AS x2` or
  `x - FIRST(x)`) are errors in live `MEASURES` because the input columns are already
  emitted; compute row-local expressions in a following `|> EXTEND` or use
  `LAST(x) - FIRST(x)`.

```sql
DECLARE span FLOAT64 DEFAULT 0.0;
CREATE EVENT STREAM drags AS (
    FROM avenger.events
    |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel')
    |> SELECT type, px AS x, py AS y
    |> MATCH_RECOGNIZE(
        MEASURES
            CLASSIFIER() AS action,
            MATCH_NUMBER() AS drag_id,
            FIRST(x) AS from_x,
            LAST(x) AS to_x,
            COUNTIF(CLASSIFIER() = 'move') AS moves
        ALL ROWS PER MATCH
        PATTERN (press move* (release | cancel)?)
        DEFINE
            press AS type = 'mouse_down',
            move AS type = 'cursor_moved',
            release AS type = 'mouse_up',
            cancel AS type = 'mouse_cancel'
    )
);
SET span = IFNULL((
    FROM NEW_EVENTS(drags) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT to_x - from_x
), span);
FROM one_row |> SELECT span
```

See [playback](src/library/standard/avenger/controls.av.sql)
for a drag with a cancel action. Put variable reads, joins, sorting and general aggregation
in the consuming statement. Those operations may depend on changing state or future rows.

Each stream numbers its output from 1 in `seq`. A merge follows the input position that
made each output available. For ties, the arguments' order breaks the tie. A silent input
never holds up the others. Columns match by name, missing fields get `NULL`, and shared
fields need a common type as for `FULL OUTER UNION ALL BY NAME`. Each reader advances
independently. Combine sources before reading them in one statement.

```sql
DECLARE total INT64 DEFAULT 0;
CREATE EVENT STREAM steps AS (
    FROM avenger.events |> WHERE type = 'click' |> SELECT 1 AS delta
);
CREATE EVENT STREAM resets AS (
    FROM avenger.events |> WHERE type = 'key_press' AND key = 'Escape'
    |> SELECT TRUE AS reset_total
);
CREATE EVENT STREAM actions AS (FROM MERGE_EVENTS(steps, resets));
SET total = ARRAY(
    FROM NEW_EVENTS(actions) |> ORDER BY seq |> SELECT STRUCT(delta, reset_total)
).ARRAY_REDUCE(total, (n, action) -> IF(action.reset_total, 0, n + action.delta));
FROM one_row |> SELECT total
```

To migrate a counter, add the count of the current batch to the previous total. For a
latest value, keep the old value on an empty batch. Use `NEW_EVENTS(avenger.events)`
for raw input and `NEW_EVENTS(name)` for a derived stream. A chart or view reads the
resulting variable or table.
To keep a history, append the fields you need to `avenger.previous.table_name` in a
typed table and choose when to discard them. That storage grows with the rows you keep.
See the [events report](../examples/quarto-events/reports/events.av.qmd) for drawing history
and a game that discards old pipes.

A grouped component sees pointer movement across panels. Start a gesture on a local mark
using `mark_id`, or test a local inverted position for a plot background. The instance
can then observe the release outside its panel. Keyboard rows follow focus. Scheduled
writes inside a component stay private to their instance.

### Live edits

When `avenger view` rebuilds a document after an edit, it keeps compatible variable
values, table rows, selections and timer deadlines. Each named stream continues its
`seq` numbering so new rows can append to a table that stores earlier events. The
new streams start with empty queues and fresh pattern matchers. Unread events,
partial matches, `PREV` history and producer failures end with the old graph.

The first input to the rebuilt graph is one `type = 'reload'` row in `avenger.events`.
Every component instance can see it. It has no pointer target or key. An unfiltered
`COUNT(*)` over `NEW_EVENTS(avenger.events)` includes this row. Input-driven statements can
respond before the first redraw. Frame and timer statements wait for their next tick.

Use this event to clear transient state that a variable would otherwise keep.
For example, [playback](src/library/standard/avenger/controls.av.sql) ends an active
drag at its current value. A reload while playing leaves the timer running.
Opening a document for the first time, changing only its styles or rejecting a
failed edit sends no `reload` to the live graph.

### Scheduled events

A `SET` on a schedule with `events = TRUE` adds a row to the events for each new value of its variable. So a query reads the values that the variable had, and a pattern reads its changes among the clicks:

```sql
DECLARE gap FLOAT64;

SET gap = RAND() OPTIONS (every = 1500, events = TRUE);

CREATE TABLE samples (seq INT64, chance FLOAT64) AS (
    FROM avenger.previous.samples
    |> UNION ALL (FROM NEW_EVENTS(avenger.events)
                  |> WHERE variable = 'gap' |> SELECT seq, value.gap)
    |> ORDER BY seq DESC |> LIMIT 3
);
FROM samples |> AGGREGATE COUNT(*) AS chances, AVG(chance) AS mean
```

- The row has the `type` `set`, the name of the variable in `variable`, and the time of the run in `ts`. `value.gap` is the new value, with the type of the `DECLARE` of `gap`: the struct column `value` has a field of each variable that the statement names in it, and the field is `NULL` in the rows of the other variables and of the pointer.
- The variable has a number, a string, a boolean, a date, or a timestamp. A run that leaves the value as it is adds no row, and a variable without `events = TRUE` makes none, so a path in `value` that names it is an error.
- The rows of a tick are one frame of events after its statements. A `SET` with `events = TRUE` that reads the events, its own rows among them, runs at its periods only. So a `SET` of each frame keeps a condition among the events: the frame in which it comes true writes one row, which a pattern reads between the clicks.

## State that changes on input

A variable `SET` or a typed temporary `CREATE TABLE` can remember a value or rows between interactions. Omit `every` to run it once when the script opens, then only when a current input changes. Use `avenger.previous.name` for the value or rows at the start of the update. Use `NEW_EVENTS(avenger.events)` for the events this statement has yet to consume.

```sql
DECLARE clicks INT64 DEFAULT 0;
DECLARE delta INT64 DEFAULT 0;
SET clicks = avenger.previous.clicks + (
    FROM NEW_EVENTS(avenger.events)
    |> WHERE type = 'click'
    |> AGGREGATE COUNT(*)
);
SET delta = clicks - avenger.previous.clicks;
FROM one_row |> SELECT clicks, delta
```

Two clicks in one batch increase `clicks` by two. The current value of `clicks` changes, so `delta` becomes two. A pointer move gives the counter another event. Its value stays the same, so `delta` stays two. An idle chart needs no timer.

- A previous read supplies state to a statement that is already running. It never requests an update. `SET old = avenger.previous.clicks` alone samples once when the script opens. To sample on changes to `clicks`, assign `SET (now_count, old_count) = (clicks, avenger.previous.clicks)` to two declared variables.
- Statements run in script order. Current names give the results of earlier statements in the batch. Previous values start at the declared defaults or typed nulls. Previous tables start empty. Give the table a column list and give a variable one `SET`. A previous read can refer to a later writer.
- A statement that supplies previous state, reads previous input state or consumes `NEW_EVENTS(source)` keeps its result. Its current inputs include variables, tables and the selection clauses it reads. A change to any member's inputs runs an entire tuple assignment once. A constant such as `SET started = TRUE` can provide a previous value for a one-time initialization guard.
- Each statement that reads `NEW_EVENTS(source)` keeps its own place in that stream. New rows from the source wake the statement, even if its own filter discards them. A change to a different input can give it an empty delta. A successful statement consumes its rows once. A failed statement leaves its position unchanged and stops the batch. Earlier statements keep their results.
- A host can deliver several reports and event frames together. Event rows retain their order. A variable reader sees the final value. For repeated submissions of the same text, read the submission count too. See the [todo example](../examples/todo/README.md).
- Use `OPTIONS (every = 'frame')` for animation and `OPTIONS (every = 100)` to run every 100 milliseconds. Input alone does not tick these clocks. An ordinary query of a timer's previous value still follows its ticks. Use `avenger check --events` to see which statements run on input and which only initialize.

## Statements on a schedule

A `SET` and a `CREATE TABLE` with `OPTIONS (every = ...)` run on a schedule. The options `every`, `enabled`, and `immediate` make the schedule a timer: one that repeats while a condition holds, starts again when the condition turns true, and takes a new period at each run.

```sql
DECLARE fast BOOL DEFAULT FALSE;
DECLARE slow_falls, fast_falls, moves INT64 DEFAULT 0;

SET fast = NOT fast OPTIONS (every = 2500);
SET slow_falls = slow_falls + 1 OPTIONS (every = 1000, enabled = NOT fast);
SET fast_falls = fast_falls + 1 OPTIONS (every = 10, enabled = fast);
SET moves = moves + 1 OPTIONS (every = 100, immediate = TRUE, enabled = fast);

FROM one_row
|> SELECT slow_falls + fast_falls AS falls, moves
```

- `every` is `'frame'`, or a whole number of milliseconds: a literal more than 0, or an expression of an `INT64`. A statement first runs one period after the tick that enabled it, which is the first tick of the script for a statement without `enabled`. A statement of `'frame'` runs at each frame from the first.
- A period is computed when it starts, in the tick that enables the statement and after each run, and keeps its length until it ends. So `every = CAST(1000 + RAND() * 4000 AS INT64)` waits another length before each run, and a change of what `every` reads takes effect at the next run. A period that must change before it ends is two statements that a state enables in turn, as the two falls above: `every = IF(fast, 10, 1000)` on one statement makes the fast fall wait for the end of the slow period.
- A period of zero or less is an error of the tick that computes it. A null period starts no period: each tick computes `every` again until it gives a number.
- `enabled` is a condition, `TRUE` by default, that each tick computes, and a null counts as false. While it is not true, the statement does not run, and its variable or its table keeps what it holds. A period starts in the tick where the condition turns true, and starts again after the condition was false: the time that passed before is not kept.
- `immediate = TRUE` also runs the statement in the tick that enables it, as `moves` above runs when `fast` turns true and then each 100 milliseconds. It takes `TRUE` or `FALSE`, and no other expression.
- An option reads what the value of a `SET` on a schedule reads, at the place of its statement in the tick: the new values and rows of the statements above it, the value or the rows that its own statement holds, and `avenger.previous.name` of a statement below it. So a statement below the `SET` of a state runs in the tick where the state changes. An option cannot read `NEW_EVENTS`. If an option fails, the statement fails.
- A statement that must know that a timer ran stands below the timer and compares its variable with the value of the tick before, as `moves != avenger.previous.moves`.
- A variable that a `SET` keeps fresh takes its first value from its `DEFAULT`: `DECLARE now TIMESTAMP DEFAULT CURRENT_TIMESTAMP()` with `SET now = CURRENT_TIMESTAMP() OPTIONS (every = 1000)`.
- A run that happens once, as `avenger render` does, is the first tick of the script: it runs each enabled statement of `'frame'` or with `immediate = TRUE`, and no other. So an image shows what a page shows at its first frame.

## Tables on a schedule

A temporary table with `OPTIONS (every = ...)` holds rows that change with time, such as the state of a simulation or the points that a reader placed. Its statement runs at each tick where its period ends, and the rows of each run are the rows of the table until the next one. The query reads `avenger.previous.balls`, the rows that the table held when the tick began, so each run steps the rows of the run before it:

```sql
IMPORT MODULE fixture.*;
CREATE TABLE balls (x FLOAT64, y FLOAT64) OPTIONS (every = 'frame') AS (
  FROM avenger.previous.balls
  |> SELECT x, y + 2 AS y
  |> WHERE y < 400
  |> UNION ALL (
       FROM NEW_EVENTS(avenger.events)
       |> WHERE type = 'click'
       |> SELECT px AS x, py AS y
     )
);

FROM balls
|> AGGREGATE mark_symbol(x => x, y => y) AS chart
```

- The statement takes the list of the table's columns, `AS`, and a query, and no `OR REPLACE` or `IF NOT EXISTS`. `every`, `enabled`, and `immediate` are those of a `SET`, and the table is the one table of its name. The table has no row before its first run, which comes when its first period ends without `immediate`, and `avenger.previous.balls` has none during it. In an option of the statement, the plain name of the table is the rows that the table holds. A branch of the query gives the first rows, beside the step: one that an event guards, as the clicks above, or one that a variable guards, as `FROM one_row |> WHERE NOT avenger.previous.started |> SELECT ...` with `SET started = TRUE OPTIONS (every = 'frame')`.
- The plain name of the table is its rows of now, in the statements below the table. `avenger.previous.name` in a `FROM` is the rows that the table `name` held when the latest tick began, in any statement, its own among them. In an expression, `avenger.previous.name` is the value that the variable `name` of a `SET` on a schedule had then, which is its `DEFAULT` before the first tick.
- A tick runs the statements on a schedule that are due, tables and `SET`s, in the order of the script. A statement reads the new rows and the new values of the statements above it by their plain names, and the rows and the values of before the tick through `avenger.previous`. So two tables that each read the other through `avenger.previous` step together.
- `NEW_EVENTS(source)` returns the columns of the input stream and the rows since the last successful run of the statement that reads it. A statement gets no event that arrived while it was not enabled: in the tick that enables it, it reads the events of that tick. A variable `SET` or a typed temporary table can also consume it on input changes.
- What reads the table is computed again when a run changed its rows, and a run that gives the same rows runs nothing. A run that fails ends its tick: its table keeps its rows, the statements below it wait for the next tick, and the statements above it keep their new rows and values.
- A run that happens once, as `avenger render` does, runs each statement once, in the order of the script, from no row and no event. A window of `avenger view` keeps the rows of a table through an edit of its script while the columns stay the same.

## Where to look

- `avenger-sql/README.md`: the language, marks, the table of events, statements on a schedule, transforms, `MATCH_RECOGNIZE`'s choices, and conformance with GoogleSQL.
- `examples/quarto-events`: a document of charts that read the events.
- `avenger-sql-syntax/sql.ungram`: the grammar of the subset.
- `library::reference`: every function, its forms, and its parameters.
- `avenger-chart/VEGA-LITE.md`: the names of Vega-Lite and Altair in the format and in avenger-sql.

## Generic SQL functions

A type parameter links positions in a signature. Each call infers a new set of types.

```sql
CREATE FUNCTION extent_pair<T>(lo T, hi T)
RETURNS STRUCT<low T, high T>
AS (STRUCT(lo AS low, hi AS high));
FROM UNNEST([1]) AS n |> SELECT extent_pair(n, 2.5) AS pair;
```

`extent_pair(1, 2.5)` returns two `FLOAT64` fields. `extent_pair(NULL, 2)` returns two `INT64` fields. A variable with only bare `NULL` inputs defaults to `INT64`, as does the element of an untyped empty list with no other evidence. An omitted default supplies no evidence. Inferred lists of literals can widen to a common element type. An explicitly typed array keeps its element type. Defaults must be literals and fit the inferred type when used.

Scalar, aggregate and caller-window SQL functions can declare several type parameters, as in `pair<K, V>(k K, v V)`. Each must occur in an input type. Types can occur inside arrays and structs. Each `ANY TYPE` parameter remains independent. A type parameter belongs to its declaration. Calls take ordinary arguments. External declarations and parameter value lists require concrete types.

### Generic table functions

A selected column fixes the type of a linked argument. Each field selected by `COLUMNS<T>` must agree on `T`. Use `COLUMNS OF src` for heterogeneous fields. A missing optional selector contributes no type information. A return star preserves the input fields.

```sql
CREATE TABLE FUNCTION for_keys<K>(src ANY TABLE, k COLUMN<K> OF src, keys ARRAY<K>)
RETURNS TABLE<src.*> AS (FROM src |> WHERE k IN UNNEST(keys));
FROM UNNEST(['West', 'East']) AS r |> SELECT r AS region |> CALL for_keys(region, ['West']);
```

The call `FROM sales |> CALL for_keys(region, ['West'])` uses the type of `region` to check the array.

### Component and tool types

A component or tool can link a writable target and its inputs, as in `echo<T>(INOUT v T, step T NOT AGGREGATE)`. The target fixes `T` for its instance. An integer target rejects a fractional step. A type used only by row parameters is inferred when the view receives its rows. Supply an early input for any type needed by private state. A row parameter with `COLUMN` keeps the caller’s field type.

### Structural type aliases

Use `CREATE TYPE` to give a SQL type a local name. Put the definition before its
first use. Like an import, a type can precede `DECLARE` in a script or a Quarto cell.

```sql
CREATE TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>;
CREATE TYPE Body AS STRUCT<position Vec2, velocity Vec2>;
DECLARE ship Body DEFAULT NEW Body {
    position: { x: 3, y: 4 },
    velocity: { y: 1, x: 0 }
};
CREATE FUNCTION move(p Vec2, v Vec2) RETURNS Vec2 AS (
    NEW Vec2 { x: p.x + v.x, y: p.y + v.y }
);
FROM one_row |> SELECT move(ship.position, ship.velocity) AS next_position;
```

In a module write `CREATE PUBLIC TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>` to share
the name or `CREATE PRIVATE TYPE` to keep it local. Append
`OPTIONS (description = 'A point in the plane')` to document a type. Module definitions
can appear in any order. Cycles, duplicate definitions and built-in type names are errors.
Aliases can refer to other aliases. All ordinary type restrictions still apply, including
the restriction on arrays directly containing arrays.

| Import | Type spelling |
| --- | --- |
| `IMPORT MODULE geometry` | `geometry.Vec2` |
| `IMPORT MODULE geometry AS g` | `g.Vec2` |
| `IMPORT MODULE geometry.Vec2` | `Vec2` |
| `IMPORT MODULE geometry.Vec2 AS Point` | `Point` |
| `IMPORT MODULE geometry.*` | `Vec2` |

A public import can re-export a type. One member import can bind a type and a function
of the same name. `NEW Vec2 { x: 1, y: 2 }` uses the type and `vec2(1, 2)` calls the
function. An unqualified type parameter hides a local alias in its declaration. Use a
qualified alias to refer to that concrete type.

`NEW` accepts a struct alias with unique, named fields. Supply every field exactly once,
in any order. A missing `y` produces `Missing field y`. Write `y: NULL` for a null value.
Fields take their declared types and appear in declaration order. `STRUCT { x: 1, y: 2 }`
infers two integer fields in source order. A typed `STRUCT<x INT64, y INT64> { y: 2, x: 1 }`
matches fields by name and returns them in declaration order. Use bare braces only for a typed field, a typed array element
such as `ARRAY<Vec2>[{ x: 3, y: 4 }]`, or the operand of a cast to a struct. In a call
or assignment, name the constructor explicitly.

A type alias can stand anywhere its expansion can, including in a table schema, a generic
bound or the right side of a type test. Inside `STRUCT<...>`, `Alias.*` expands all fields
of a struct type alias, `Alias.* EXCEPT (a, b)` expands all fields except those listed, and
`Alias.field` (or `Alias.nested.field`) projects a single field's type (and inherits the
field's name when unnamed inside `STRUCT<...>`). All three compose with open struct bounds
such as `STRUCT<Body.* EXCEPT (r), ...>`.

```sql
CREATE TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>;
CREATE TYPE Body AS STRUCT<Vec2.*, r FLOAT64>;
CREATE TYPE Point3D AS STRUCT<Body.* EXCEPT (r), z FLOAT64>;
CREATE TYPE OnlyX AS STRUCT<Body.x, label STRING>;

FROM one_row |> SELECT
    NEW Point3D { x: 1.0, y: 2.0, z: 3.0 } AS p,
    NEW OnlyX { x: 4.0, label: 'ok' } AS ox;
```

A parameter declared `p Vec2` accepts a
struct with integer coordinates by ordinary coercion. A bound `T: Vec2 | Vec3` can widen
integer coordinates to the matching shape. Use `NEW Vec2` to supply the type explicitly. `T IS Vec2` also matches a separately named alias of the same
shape. Field names match without regard to case and field order matters. Two equivalent
alternatives in one bound produce a duplicate-bound error.

See the [geometry module](../examples/sql-generics/modules/geometry.av.sql) and
[the distance query](../examples/sql-generics/charts/distances.av.sql) for a table function
that chooses a calculation by the selected column's type.

The [coordinates query](../examples/sql-generics/charts/coordinates.av.sql) uses
`CREATE PUBLIC TYPE Vec2<T = FLOAT64> AS STRUCT<x T, y T>`. Bare `Vec2` always
selects the default, even in `NEW Vec2 { x: 1, y: 2 }`. Write `Vec2<INT64>` to
keep integer coordinates. In `swap_axes<T>(p Vec2<T>) RETURNS Vec2<T>`, both
fields supply evidence for the same function parameter. The body can then
construct `NEW Vec2<T> { x: p.y, y: p.x }`. A bare parameter such as `NEW T`
cannot name a constructor.

Arguments are positional. For `Pair<X, Y = DATE>`, `Pair<STRING>` uses the
default for Y. A required parameter cannot follow an optional one. Each default
must be concrete in the defining scope and may use other aliases. Omit the
brackets when using all defaults. Empty brackets, missing required arguments,
dependent defaults and recursive aliases are errors. All supplied types must
be valid even if the expansion drops one. Only surviving fields contribute
to function inference.

### Type bounds

`time_extent<T: DATE | TIMESTAMP>(lo T, hi T)` accepts a pair of dates or a pair of timestamps. A bound lists allowed concrete SQL types for one parameter. Avenger keeps the common type if allowed, or picks the nearest allowed type that accepts every argument. An integer widens to `FLOAT64` under `FLOAT64 | NUMERIC` in either order. Cast explicitly to break a tie. A column or writable target fixes its type. An untyped `NULL` takes a single allowed type, otherwise Avenger tries `INT64` and its permitted conversions. Omitting every argument for a type parameter still fails. Aliases such as `DECIMAL` and `NUMERIC` count as the same alternative.

### Bound types in a SQL body

A call binds each type parameter from the arguments. Uses in the body read
those bindings. For example, the fallback in `parse_or` determines what type
the function tries to parse. If a conversion is impossible for the two types,
both `CAST` and `SAFE_CAST` fail during analysis.

```sql
CREATE FUNCTION parse_or<T>(s STRING, fallback T) RETURNS T AS (
    COALESCE(SAFE_CAST(s AS T), fallback)
);
CREATE FUNCTION or_empty<T>(xs ARRAY<T>) RETURNS ARRAY<T> AS (
    COALESCE(xs, ARRAY<T>[])
);
FROM one_row |> SELECT
    parse_or('23', 0) AS count_value,
    parse_or('bad', CAST(0 AS FLOAT64)) AS rate_value,
    or_empty(CAST(NULL AS ARRAY<DATE>)) AS dates;
```

A typed constructor can use a parameter in a field type. For example,
`STRUCT<lo T, hi T>(x, NULL)` and `STRUCT<lo T, hi T>{hi: NULL, lo: x}`
both return `lo` followed by `hi` with a typed null in `hi`. The usual type
restrictions apply after substitution. If `T` is an array, `ARRAY<T>` is
invalid. `NEW Vec2<T>` resolves the alias with the bound type. `NEW T`
is invalid even when `T` is a struct.
A chart can pass through a generic function, but cannot be a cast target
or a declared private state type.

### Type tests

Use `T IS DATE` or `T IS NOT DATE` anywhere a Boolean expression is allowed.
The left side must name an in-scope type parameter. Once the call binds `T`,
the result is a constant Boolean. The analyzer resolves aliases and compares
types exactly, including the fields of a struct and the elements of an array.
It does not coerce either type for the comparison.

Use `x T, y T` when both inputs must share one binding. Use `x T, y U` and
compare `T IS U` when the function can handle different input types. The
right side can also contain parameters, as in `T IS NOT ARRAY<U>` or
`T IS STRUCT<x U, y U>`.

```sql
CREATE FUNCTION is_temporal<T>(v T) AS (T IS DATE OR T IS TIMESTAMP);
FROM one_row |> SELECT is_temporal(DATE '2026-01-01') AS temporal;
```

A type test follows the rules of the surrounding expression. A filter can
combine it with a row value. Scalar `IF()` and `CASE` check all branches and
require compatible result types. Pipe `CASE` still checks each subpipeline.

Use pipe `IF` when only the selected subpipeline should be analyzed.
Each `IF` and `ELSEIF` condition must be static. All branches must parse.

```sql
CREATE TABLE FUNCTION daily_counts<T: DATE | TIMESTAMP>(
    src ANY TABLE, event_time COLUMN<T> OF src
) AS (
    FROM src
    |> IF T IS TIMESTAMP THEN (
        |> SELECT DATE(event_time) AS day
    ) ELSE (
        |> SELECT event_time AS day
    )
    |> AGGREGATE COUNT(*) AS n GROUP BY day
);
FROM UNNEST([DATE '2026-01-01']) AS d |> SELECT d AS stamp |> CALL daily_counts(stamp);
```

Ordinary predicates such as `IS NULL` and `IS DISTINCT FROM` keep their meaning.

A component or tool binds private variable and table types separately for
each instance. A private statement can use only types known before the
instance reads its input rows. Here `initial` supplies that type.

```sql
CREATE COMPONENT picker<T>(initial T NOT AGGREGATE) BEGIN
    DECLARE selected T DEFAULT initial;
    DECLARE recent ARRAY<T> DEFAULT ARRAY<T>[];
    CREATE TABLE history (seq INT64, item T);
    FROM one_row |> AGGREGATE mark_text(text => CAST(selected AS STRING)) AS chart;
END;
FROM one_row |> SELECT picker(7) AS chart;
```

If only a row argument supplies `T`, move the use into the final view or
supply an early argument. The final view can use types inferred from rows. Each instance discovers only the children of its selected branches. For a grouped call, start the view with `FROM GROUP ROWS` and put the type test after it. A conditional subquery over `GROUP ROWS` requires an ungrouped call.

See [the activity module](../examples/sql-generics/modules/activity.av.sql) and
[its daily chart](../examples/sql-generics/charts/daily.av.sql). Change the
timestamp field to a date to count already grouped calendar dates. A string
needs an explicit conversion to a date or timestamp before calling
`daily_counts`. A list of keys must match the selected key column. Cast an
empty list or a bare `NULL` if no other argument determines its type.

### Calling a function

Supply positional arguments before named ones. An ordinary parameter accepts
its name with `=>`, including `SQRT(x => 4)`. A chained receiver fills the
first position and a pipe `CALL` supplies the first table parameter. Neither
can be supplied twice. Repeated arguments are positional. `CONCAT`,
`ARRAY_CONCAT`, `COALESCE`, `GREATEST` and `LEAST` require at least one value.

A default applies only to an omitted argument. A typed array keeps its
element type. An inferred list of literals can take an element type from
the other arguments. For example, `IFNULL([1], [1.5])` returns an
`ARRAY<FLOAT64>`. Use an explicit cast to widen an `ARRAY<INT64>` column.
The editor shows the declared signature while you type and can show the
concrete parameter types once the call resolves.
