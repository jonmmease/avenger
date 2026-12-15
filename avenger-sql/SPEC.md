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

- `DECLARE name [type] [DEFAULT value]` declares variables, before any other statement. `SET name = value` and `SET (a, b) = (...)` assign them, except a variable that a widget sets, which starts from its `DEFAULT` and takes no `SET`. A `DEFAULT` is computed once, when the script opens, and a `SET` is computed again when a value that it reads changes, so a `DEFAULT` that reads the events, `avenger.previous`, a variable with a `SET` on a schedule, or a table on a schedule is an error, which `DECLARE picked STRING; SET picked = (...)` avoids. A variable stands in the options of the transforms, as in `bin(x, step => width)`, also when its value is the result of a query, since the plan binds it before the query runs. A run of a query evaluates the `DECLARE` and each `SET` before the query of the variables that the query reads, and no other variable, so a `SET` after the query does not apply to it.
- `SET name = value OPTIONS (every = 1000)` runs the `SET` on a schedule while a window of `avenger view` or a page keeps the script open: every 1000 milliseconds, first when the first period ends, or at each frame with `every = 'frame'`. What reads the variable is computed again when its value changed. The value reads what the value of any `SET` reads, and the variable itself, so `SET n = n + 1 OPTIONS (every = 1000)` counts the seconds from the `DEFAULT` of `n`, and `SET now = CURRENT_TIMESTAMP() OPTIONS (every = 'frame')` is a clock. The statement is the one `SET` of its variable and stands above every read of it. "Statements on a schedule" below describes the options `enabled` and `immediate`, a period from an expression, and a run that happens once.
- `DECLARE name SELECTION [OPTIONS (resolution = 'global' | 'union' | 'intersect')]` declares a selection, which tools, widgets and `SET` statements can write. `'intersect'`, the default, selects a row that the clause of every writer selects, so the brushes of several charts and the widgets of a panel narrow the rows together. `'union'` selects a row that the clause of some writer selects, and `'global'` holds one clause, which the latest write replaces. A selection's name is a `BOOL` of each row wherever the row's columns are in scope, as `WHERE brush` or `COUNTIF(brush)`, and an empty selection selects every row. `selected(brush, empty => 'none', exclude => 'scatter')` is the same test with options: `empty => 'none'` selects no row while the selection is empty, and `exclude` takes the id of a mark, widget or `SET` statement, or an array of ids, whose clauses the test skips. A selection is not a value: it takes no `DEFAULT`, and it can't stand where a constant goes, be compared, or be computed with. A run binds the state of each selection that its query reads, natively and in a Quarto page, where a query that filters by a selection runs again in the browser, unless it calls a function that the page lacks.
- Every definition in a chart script is local to that script. Give it one name without a schema prefix. Omit `TEMP` and `TEMPORARY`. Only modules declare `PUBLIC` and `PRIVATE` objects.
- `CREATE TABLE t AS (query)` holds one result for all readers. A live chart refreshes the table when an input changes. Two readers of a random value see the same draw. `CREATE TABLE t (columns)` starts empty. A declared column list also lets the analyzer resolve a chart that its own data depends on through event fields.
- `CREATE VIEW v AS (query)` expands the query at each read. The optimizer can push a filter into a view. A materialized table holds all its rows outside the evictable query cache and stops that pushdown. Each table or view needs a distinct name. A view takes neither a column list nor a timer.
- `CREATE TABLE t (columns) OPTIONS (every = 1000) AS (query)` runs the statement on a schedule, as a `SET` with `every` does, with the same options, and the table holds the rows of its latest run between the runs. "Tables on a schedule" below describes it.
- `CREATE EXTERNAL TABLE` and `LOAD DATA {OVERWRITE | INTO}` name a table of files for the statements that follow. An import may precede a `DECLARE` so its default can read an imported table.
- `CREATE [AGGREGATE | TABLE] FUNCTION` defines a function. A parameter takes a type, `ANY TYPE`, `ANY TABLE`, or `TABLE<...>`. A table function's body is a query. Pass a relation with `TABLE name` or `(FROM ...)`, or use `|> CALL` to bind the first table parameter. `ANY TABLE` sees all columns. `TABLE<x INT64, y FLOAT64>` matches columns by name without regard to case, coerces compatible types and exposes just the declared columns in that order. A missing, ambiguous or incompatible column is an error. A parameter of an aggregate function with `NOT AGGREGATE` takes one value for the call: a literal, a variable, a query parameter, or a cast or a negation of one, and any other argument is an error that names the parameter and the function. A parameter with `DEFAULT` and a literal of its type, as `p FLOAT64 DEFAULT 0.5 NOT AGGREGATE`, can be left out of a call, by position at the end or past a named argument, as in `f(1, z => 10)`. A parameter without a default can't follow one with a default, and a table parameter takes no default.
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
- A column of a column list or of `WITH PARTITION COLUMNS (...)` takes `OPTIONS (description = '...')`, as `(region STRING OPTIONS (description = 'The sales region'))`, and `ALTER TABLE t ALTER COLUMN c SET OPTIONS (description = '...'), ...` describes the columns of a table without a column list. `ALTER VIEW v ALTER COLUMN c SET OPTIONS (...), ...` describes the columns of a view, such as a column that the view's query computes. Each goes after the statement that defines its table or view in the same script and before the first statement that reads it, and `description = NULL` removes a description. Neither takes another action, and `ALTER TABLE` of a view and `ALTER VIEW` of a table are errors. A query keeps the description of a column that it reads, through a rename, a join, a key of `GROUP BY`, a pipe `WITH`, a column list, and a view, and a set operation and a pipe `IF` keep a description that every input gives. A computed column, an aggregate, `|> SET` of the column, and a recursive query have none.
- A column's `OPTIONS` also take the options of a chart, beyond BigQuery: `title`, a string, and `scale`, `axis`, and `legend`, each a value that the option of a channel function takes, as `(amount FLOAT64 OPTIONS (title = 'Amount', scale = 'log', axis = axis(grid => FALSE)))`. Each value is a constant, so a variable or a query parameter in one is an error. `ALTER COLUMN ... SET OPTIONS` sets them as it sets a description, and `NULL` removes one. A query keeps them as a SQL function's body keeps the record of an argument: through reads, renames, joins, keys of `GROUP BY`, views, a column list, whose own options win, the calls that keep their scale, and a set operation or a pipe `IF` whose inputs agree on them. A mark channel that shows the column takes each option that its channel function takes, as its own, and skips the rest, as `axis` on `color`. The mark's own options win, and so do the options of an argument of a SQL function. Their style fields rank as a mark's own do: above a project's stylesheet, and below its `!important` rules. A column of a table with a schedule takes only a description.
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
- In `FROM`: tables, `(query)`, joins in parentheses, `UNNEST(...)`, table function calls such as `f(TABLE t, 3)`, `LATERAL`, and `WITH OFFSET`.
- A scalar subquery returns `NULL` for no rows and fails at run time for more than one row. A correlated scalar subquery, an `ARRAY` subquery or a projected `EXISTS` can match an inner column to an outer value by equality. A subquery can read columns from the immediately enclosing query. To expand an array column, use `CROSS JOIN UNNEST` in the query that supplies the column. Use `LEFT JOIN UNNEST` to keep rows with empty arrays. For a correlated `ARRAY` subquery, rank and filter the rows per key before collecting them if you need a limit. A filter `EXISTS` without a limit can also compare a range. Compute a correlated value in an earlier pipe `EXTEND` before using it in an aggregate or window call. Use `IN (FROM ...)` and `NOT IN (FROM ...)` in filters.
- For `IN UNNEST(array)`, a null or empty array gives false even for a null probe. A match gives true. Otherwise a null probe or null candidate gives null, and all other misses give false. `NOT IN` reverses true and false and preserves null.
- Struct equality and membership compare fields by position, including nested structs. Field names can differ. For example, `STRUCT(1 AS x, 2 AS y) IN UNNEST([(1, 2), (3, 4)])` is true. The field counts must match and the types at each position must be compatible. A pair of unequal fields makes equality false. Otherwise a null comparison makes equality null.
- `REPLACE_FIELDS(s, 1 AS a, 'y' AS b.d)` returns a struct with the named fields updated. Paths are case insensitive and cannot overlap. A null input gives null. Traversing a null parent is an error. Use `IF(s.b IS NULL, s, REPLACE_FIELDS(s, 'y' AS b.d))` to keep the original struct in that case. The `SAFE.` prefix does not apply.
- Expressions are GoogleSQL's: subqueries, `EXISTS`, `IN`, `CASE`, `CAST` and `SAFE_CAST`, `EXTRACT`, intervals, `ARRAY` and `STRUCT` literals, typed literals, window functions with named windows and a `WINDOW` clause, and `SAFE.` calls. `IS_NAN(x)` tests a `FLOAT64` for NaN, and `ERROR(message)` fails the query with its message when it runs for a row, so a branch of an `IF` or a `CASE` that no row takes does not fail.
- Names are case-insensitive. Quote a name that is a reserved word, or has dashes outside a table path, in backticks.
- A call can name its arguments, as in `f(x, step => 2)`. A parameter keeps its name when it is a reserved word, as `range` of `scale` does, by two rules beyond GoogleSQL. A word that `=>` follows is an argument's name, reserved or not. `SELECT` and `INTERVAL` that `(` follows are calls, as `select(...)` and `interval(...)` are, except that `INTERVAL (x) DAY` is an interval literal, since a date part follows the parentheses.
- The `WHERE` modifier of an aggregate selects the rows that it reads, after its arguments, as `SUM(v WHERE v > 1)` or `COUNT(* WHERE region = 'east')`, with `OVER` too. The condition is a `BOOL` of each row, which calls no aggregate and no window. In the `MEASURES` of a `MATCH_RECOGNIZE`, the arguments of an aggregate choose its rows, those of a pattern variable or of the match, and its condition reads the columns of those rows without a pattern variable, as `ARRAY_AGG(b.x WHERE x < 5)`. A scalar function, `selected`, a window function such as `LAG`, a SQL function, a widget, `FIRST` and `LAST` of `MATCH_RECOGNIZE`, and a `PIVOT` expression take no modifier.
- GoogleSQL's syntax outside the subset, such as DDL and DML statements, is an error that names it as unsupported.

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
- `avenger.controls`: `slider`, `range_slider`, `radio`, `checkboxes`, `checkbox`, and `playback`.
  - `playback(&v, col, step => NULL, domain => NULL, every => 250, loop => TRUE, title => NULL, readout => TRUE, width => NULL, max_width => NULL)` is a component for `controls => [...]` (or standalone) that draws play/pause, previous/next step buttons, and a draggable timeline scrubber that animates a numeric variable on a schedule. Space toggles playback, Left/Right/Up/Down step by `step`, PageUp/PageDown jump by ten steps, Home/End jump to the bounds, and Escape cancels a drag. When `loop` is `FALSE`, playback pauses at the end and Play restarts from the start. `plot[role=playback]` caps at `max-width: 480` centered by default, configurable via CSS (`max-width`, `align`) or `max_width` / `width`. `avenger docs avenger.controls` lists the module's controls.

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
- `role` names the part that a mark or a composition plays, as `role => 'outliers'`. Each mark function takes it, and so do `layer`, `hconcat`, `vconcat`, their aggregates, and the facet functions. A role is not empty and holds no whitespace and no dot, and another value is an error at the call. Unlike an id, a role identifies nothing, so two marks can share one. A stylesheet selects a role as `mark[role=outliers]` or `plot[role=panels]`, and the attribute `roles` of a mark holds the roles above it and its own, so `mark[roles~=boxplot]` selects each part of a box plot. A `layer` moves the role of each chart that it overlays to the chart's marks, so the parts of a box plot keep `boxplot` among their roles inside a `layer`.
- A channel restyles by selections without a query through a searched `CASE` or an `IF` over them, as `fill => CASE WHEN brush THEN species ELSE value('lightgray') END` or `opacity => IF(brush, value(0.9), value(0.2))`. Each condition combines selections and `selected(..., empty => 'none')` calls with `AND`, `OR`, and `NOT`, the first that selects a row gives its value, and the `ELSE` value draws the rows that none selects. The renderer tests the conditions as a reader brushes, in every chart of the script, natively and in a page. A mark that draws bins tests each bin against a range of the selection, and a bin is selected when the range covers it, so `fill => IF(picks, value('red'), value('gray'))` on a histogram draws the bars of the selected range in red. A condition that tests anything else of a row, a `selected` with `exclude`, a `CASE` without an `ELSE`, a restyle of a position, `detail`, or `order`, and another read of a selection in a channel are errors, since a restyle can't hold them: filter by the selection with `WHERE` instead.
- The analysis checks each selection against the tools, widgets and `SET` statements that write it, in any statement or cell of the script. A selection's fields are the columns that its tools' clauses test: the columns of a box's or a lasso's positional channels, or of the channels that `interval(channels => [...])`, `point(channels => [...])`, or `lasso(channels => [...])` names, each renamed by its channel's `selection_field`. The fields of a click without channels and of a keyed lasso are the `keys` of their mark. The column of a channel that the mark computes takes the text of its value, and a `bin` or a `timeunit` takes the text of its first argument, so a box along `x => bin(body_mass_g)` tests `body_mass_g`, the column that the bins divide, and needs no `selection_field`. When another channel of the mark draws `body_mass_g` itself, the column of the bins takes its complete text, `bin(body_mass_g)`, and the channel names its column with `selection_field`. A read over rows that lack a field is an error, and so is a restyle of a mark whose items lack one. An `exclude` id that names no writer of the selection is an error, and a query that filters a mark's rows by the selection that the mark's own tool writes, without `exclude` of the mark, is a warning, since the mark's rows would change under the pointer.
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
- The options of a composition are named constants, as in `facet_wrap(chart, species, max_columns => 2)`. `resolve => resolve(y => 'independent')` gives each child its own scale of `y`, `parts => parts(legend => 'keep')` keeps a legend beside each plot, and `tracks => [200, 400]` sets the length of each child's track. An array that mixes lengths and shares writes a constructor for each track, as in `tracks => [track(200), track(share => 2, max => 600)]`.
- The scalars `layer(a, b, ...)`, `hconcat(...)`, and `vconcat(...)` compose the charts of one row, in the order of their arguments, such as the marks of one `AGGREGATE` item: `layer(mark_bar(...), mark_symbol(...))`. Their options follow the charts by name.

### Flex layout and labels

Use `flex_row` for one horizontal line and `flex_column` for one vertical line. Each child occupies one slot and keeps its scales, guides and internal layout. A nested concat can share scales within its slot. `flex_wrap` places children from left to right and starts a new line when the next child would overflow. The default `wrap_mode` is `'greedy'`. Use `wrap_mode => 'column'` to switch to one child per line when the whole row no longer fits. The aggregate forms `flex_row_agg`, `flex_column_agg` and `flex_wrap_agg` place the charts of a group in the order of the call's `ORDER BY`.

- `gap` defaults to 6 CSS pixels between items and `padding` to 0 inside the edges. Cross-axis `align_items` takes `'start'`, `'center'`, `'end'` or `'stretch'`. A row centers its children vertically. Columns and wrapping rows align them at the start. Set these defaults in a stylesheet with `plot[type=flex_row]`, `plot[type=flex_column]` or `plot[type=flex_wrap]` and the properties `gap`, `padding` and `align-items`.
- In a single row or column, wrap a direct child in `flex` to size its slot, including guides. For example, `flex_row(icon, flex(slider, grow => 1), label)` gives the slider the extra width. Use `flex(icon, length => 14)` for a fixed size. For flexible items, `min` and `basis` override the measured minimum and preferred sizes. When space is tight, each item gives up the same fraction of the distance from its preferred size to its minimum. Only items with a positive `grow` divide the surplus by weight, up to an optional `max`.
- In `flex_row_agg(flex(item, grow => weight) ORDER BY position)` the weight comes from the same row as the chart. A NULL child drops its slot in both scalar and aggregate calls. To keep an empty slot, use `flex(layer(NULL, NULL), length => 14)`. Both wrapping forms use measured sizes and take bare charts only. Concats keep their `tracks` array and `track(...)` constructor.
- `text_box(value)` draws a formatted scalar label. For example, `text_box(score, format => '%.1f', measure_over => [0, 100], min_width => 36, text_align => 'end')` reserves the widest of the actual value, the formatted candidates and 36 pixels. The candidates must convert to the value's type without loss. An empty string or NULL keeps a line of height. Use `syntax => 'plain_lines'` for explicit line breaks or typst for markup. `text_align` positions the text at the start, center or end of the reserved space.
- A single row or column with `interactive => TRUE` needs an `id`. Its entire box takes hits, including padding and internal gaps. Interactive children take priority. Use `interactive => FALSE` on decorative marks. In `flex_row` or `flex_column` supply `keys => ['item_id']` to identify repeated occurrences of `id => 'choice'`. The key columns must be available at the call, grouped in an aggregate query, non-null and unique together within each partition. An event has a `mark_id`, `mark_type` of `flex_row` or `flex_column`, and typed keys such as `keys.choice.item_id`. It has no plotted position, domain or mark instance. An aggregate row or column can be one unkeyed target. To target individual items, put a keyed row or column inside the aggregate.

[The choices example](../examples/canvas/choices.av.sql) groups a canvas square and label into a checkbox and wraps the ordered checkboxes as the window resizes.

## Widgets

A widget is an aggregate function in `avenger.controls` that returns a `CHART`, as a mark is: `slider`, `range_slider`, `radio`, `checkboxes`, `checkbox`, and `text_input` (imported via `IMPORT MODULE avenger.controls;` or `IMPORT MODULE avenger.controls.slider;` / `IMPORT MODULE avenger.controls.*;`). It acts as a built-in component with an `INOUT` target, which the call marks with `&`: the widget of a variable starts from the variable's `DEFAULT` and writes it. Its first argument is its target, a selection or a variable that the script declares, and a widget that takes a column accepts it as the second argument. A widget of a selection writes a clause of its selection over its column, as a select tool of a mark does, so a query that filters by the selection and a channel that restyles by it follow the widget. A widget of a variable sets the variable, so a query that reads the variable follows the widget.

```sql
IMPORT MODULE fixture.*;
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

- A `range_slider` selects the rows from its low thumb to its high thumb. A `slider` with `comparison => 'at_least'` selects the rows at or above its thumb, and with `'at_most'` the rows at or below it. An `'equal'` slider, the default, selects the rows in the bin of its `step` at the thumb. Without a `step`, it steps by 1 over a column of integers and by a day over a column of dates, so `slider(&f, year)` selects the rows of one year. Over another column it takes a `step`, as `slider(&f, price, step => 0.5)`. A `radio` selects the rows of its chosen item, `checkboxes` the rows of its checked items, and `checkbox(&f, sex, value => 'FEMALE')` the rows whose column is its `value` while it is checked. A widget in its clear state selects every row: a thumb at an end of its domain leaves that end open, and so do a radio group without a chosen item, a check box list with every item checked, and an unchecked box.
- The domain of a widget follows the domain of a scale. Without `domain`, the widget fits its domain to the rows of its `AGGREGATE`: the least and the greatest value of its column for a slider or a range slider, and the distinct values of its column for a radio group or a check box list. `zero`, `nice`, `pin`, and `domain_empty` change the fit of a slider, and `sort` the order of items, with the values and the constructors that they take in `scale(...)`. A slider over dates or timestamps takes no `zero` and no `nice`. `domain => [2000, 7000]` is an explicit domain of constants, which takes no fit option, and `domain => domain(summary => [2500, 6300])` fits the domain to constants. A `checkbox` has no domain.
- The clause of a widget tests its column by its name. A column that is another expression takes `selection_field => 'name'`, the name of the column that the rows of the selection's reads hold.
- The other options are named constants: `title`, `width`, `orient`, and `classes` of every widget, `step` and `readout` of the sliders, `labels` of the items, and `clear_label` of a `radio`, the label of an item that clears it. A title, a readout, and the labels take the forms that they take in a mark, as `readout => '%.0f g'` and `title => title('Mass', font_size => 12)`.
- `id` is the id of a widget, in its chart and in a stylesheet, where `#mass` selects the widget of `id => 'mass'`. A widget without an `id` takes one that names its function and its number among the calls of the script that take a generated id, the marks with select tools and the widgets, such as `slider_1`. An id names one part of the charts of a script: a widget whose `id` is the `id` of a mark, of a `layer`, or of another composition is an error at the later of the two calls, in any statement or cell of the script.
- A widget draws in one place of its chart. One `id` in two cells of one chart, or in a cell and in `controls => [...]`, is an error of the chart. The calls of one `id` in the charts of several statements or cells are one widget: a window shows one of them, and a page keeps them in step, so a document can show a widget in a sidebar and again beside a chart.
- A widget is a writer of its selection, by the rules of a select tool: its column is a field of the selection, so a read over rows that lack the column is an error, and `exclude` takes its id. A query that filters the rows of a widget by the widget's own selection, without `exclude` of the widget, is a warning when the widget fits its domain to those rows, since the domain shrinks to the rows that the widget kept. A widget with an explicit `domain` gets none.
- A widget of a variable sets the value of its kind, and the type of the variable is the type of that value: the value at the thumb of a `slider`, in the type of its domain, a number, a date, or a timestamp, `STRUCT<low T, high T>` of the values at the two thumbs of a `range_slider`, the chosen item of a `radio`, or `NULL` with the item of its `clear_label` chosen, `ARRAY<T>` of the checked items of `checkboxes`, in the order of the domain, and `BOOL` of a `checkbox`. A constant of a `domain` takes the type of the variable as a literal does, so `domain => [0, 1]` fits a `FLOAT64` variable.
- A widget of a variable takes a column, to whose values it fits its domain, as `slider(&min_hp, horsepower)`, or a `domain`, as `slider(&bins, domain => [5, 50], step => 5)`, and not both. Neither `checkbox(&show_trend)` nor `text_input(&search)` takes a column or a domain. Such a widget writes no clause, so it takes no `comparison`, `selection_field`, or `value`, and a slider without a `step` moves continuously. Without a `title`, its title is the name of the variable.
- The primary variable of a widget starts from its `DEFAULT`, which can be a query, and an image draws the widget at that value. A first value outside the domain is no error: a slider extends its extent to hold it, and a radio group draws no chosen item. Only the variable of a `radio` can lack a `DEFAULT`: it starts as `NULL`, with no chosen item.
- One widget sets a variable. `SET` can't assign the variable, before the widget or after it, and two widgets of different ids on one variable are an error, so the calls that show the widget in two cells of a document take one `id`. A `SET` of another variable can read the variable, and is computed again when the widget moves, as is each query that reads either. A `DEFAULT` that reads it keeps the value from the widget's first value. A window of `avenger view` runs the graph of its chart again with the widget's value, and so does a Quarto page, for the charts of every cell of its document.
- A widget alone, or a widget of `hconcat` or `vconcat`, draws in a cell of its own, so a `vconcat` of widgets is a panel. Passing widgets in `controls => [...]` on a mark or a `layer` places them in the guide area of that plot, with the plot's legends, on the side of each widget's `orient`. Widgets are not positional arguments of `layer(...)`, and a `layer` with only `controls` and no marks is an error, since no plot holds them. A facet or a concat of the charts of a mark or `layer` with `controls => [...]`, as `|> AGGREGATE mark_symbol(..., controls => [range_slider(&f, body_mass_g)]) AS chart GROUP BY island |> AGGREGATE facet_wrap(chart, island)`, draws one widget for its plots, whose domain fits the rows of every group and whose clause tests the rows of them all. A widget in a cell of its own stands once: a concat of the charts of groups that each hold such a cell is an error, so write the widget once, beside the concat.

```sql
IMPORT MODULE fixture.*;
DECLARE f SELECTION;
IMPORT MODULE avenger.controls.slider;

FROM penguins
|> WHERE f
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => bill_depth_mm,
    controls => [slider(&f, body_mass_g, domain => [2000, 7000], comparison => 'at_least')],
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

### Text input

`text_input(&search)` edits one line of text. Declare the `INOUT` variable with a non-null `STRING` default. The field preserves case and whitespace. The `placeholder` is plain text that appears when the field is empty. The usual `title`, `width`, `orient`, `id` and `classes` options apply. If you supply an `id`, use a string the checker can evaluate, such as `id => 'search'`.

`update => 'input'` is the default. Each edit updates the variable. Use `update => 'submit'` to keep edits in the field until Enter. Tab and loss of focus preserve the draft. By default Escape restores the last published string. In submit mode, `clear_on_submit => TRUE` clears the field after Enter and leaves the variable at the submitted value. Clearing defaults to `FALSE`.

In submit mode, `initial_text => edit_title` loads a private draft when the field appears. Supply a non-null, single-line `STRING`, including `''` for an empty draft. The expression may read a variable and must be independent of the input rows. Opening a field leaves its variable and counter alone. Recomputing the initial text, moving the field or switching focus preserves the draft. Escape restores the initial text until an accepted submission or an external change to the bound variable replaces it. Removing and reopening the field starts a fresh draft.

`autofocus => TRUE` asks to focus a newly mounted field and select its contents. When a chart update adds the field, the chart must have keyboard focus in its host and no other widget in the chart may have focus. The first eligible field in Tab order wins. Any chart update can add a field, including a scheduled query or a variable change. The initial load, a redraw of an existing field, and returning focus to the chart do not trigger autofocus. Wait for the field to appear before typing. Input received while a query is still preparing goes to the current view.

`submissions` is an optional named `OUT INT64` parameter. Declare its variable without a default. The widget supplies zero before the first query runs. Enter increments the count in either mode, including for empty or repeated text. A component that forwards this output declares it as `OUT`. Omit the argument when the count is unnecessary.

```sql
IMPORT MODULE avenger.controls.*;
DECLARE search STRING DEFAULT '';
DECLARE guess STRING DEFAULT '';
DECLARE attempts INT64;

FROM one_row
|> AGGREGATE vconcat(
    text_input(&search, placeholder => 'Search movies…'),
    text_input(&guess, submissions => &attempts, update => 'submit',
               clear_on_submit => TRUE, title => 'Guess', width => 240)
) AS controls;

FROM one_row |> SELECT search, guess, attempts
```

The submitted text and count change together. Two submissions of `apple` leave `guess` at `apple` and advance `attempts` twice. A query that runs after several submissions sees the latest string and the total count. It cannot recover intermediate strings. Copies share published variables. Each mounted editor keeps its own draft. In a browser, copy and cut use the selection from the last completed update. If an earlier input is still pending, cut copies the selection and skips deletion. A canvas does not provide a full input method editor.

The [todo example](../examples/todo/README.md) uses a single editor for different tasks. A change to the submission count commits the latest text to the previously active task. If several submissions arrive before the next evaluation, the count includes each one and only the last text is available.

Run [the movie filter and guessing example](../examples/text-input/fields.av.sql) with `avenger view examples/text-input/fields.av.sql`. Type `z` in the filter to clear the results, then delete it to bring them back. In the second field, submit the same title twice to see the count advance.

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
    SET n_clicks = (
        FROM avenger.events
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

- A parameter without a mode, or with `IN`, is a value. With `NOT AGGREGATE` it is a constant of the call, which every statement of the body reads, and its `DEFAULT` lets a call leave it out. Without `NOT AGGREGATE` it is a row parameter. The view reads one column per row parameter through `FROM GROUP ROWS`, using the parameter names. A row parameter takes no `DEFAULT`. A component with row parameters is called in the items of a pipe `AGGREGATE`, and its view can read all of the rows. With `GROUP BY`, each panel has its own instance and the view reads the rows of that group. A component without row parameters is a scalar, so its call goes in `|> SELECT` or in the argument of a composition. A table parameter is an error.
- `OUT` and `INOUT` parameters are targets: variables of the script that the instance writes. The call passes a declared variable of the target's type with `&`. The body reads and sets the target by the parameter's name, and a query of the script that reads the variable follows the instance. An `OUT` target starts as `NULL`, so the `DECLARE` of its variable takes no `DEFAULT`, and a call can leave it out, which gives the instance a variable of its own. An `INOUT` target starts from the `DEFAULT` of the caller's variable, so the script gives the starting state, and a call gives it always. A variable has one writer: an instance, a widget, or a `SET`.
- A parameter of `ANY TYPE` takes the type of each instance: a `NOT AGGREGATE` parameter takes the type of its argument, or of its `DEFAULT` when the call leaves it out, and a row parameter the type of its argument's column. A target of `ANY TYPE` takes the type of the caller's variable, so a call gives it always, and a `SET` of the body coerces its value to that type, as a `SET` of the script does: `SET v = 2` writes an `INT64` or a `FLOAT64` variable, and `SET v = 2.5` is an error for an `INT64` variable, which takes `CAST`. The body and the view are checked with the types of each instance, so an error that a type causes appears at the call that gives the type.
- `INOUT name SELECTION` is a selection target. The call passes a declared selection with `&`, and the body reads it by the parameter's name in a select tool, a widget, a `WHERE`, a restyle, and `selected`. The body can also assign a predicate to the target with `SET`. Several instances can write one selection. A select tool over a row parameter tests the caller's column, so `brush_histogram(&picked, body_mass_g)` writes clauses on `body_mass_g`, and `FROM penguins |> WHERE picked` holds. A selection target without `INOUT`, and a body that declares a selection, are errors.
- `id` names the instance, as a string literal that is not empty and has no dot. Ids ignore case, so two ids that differ only in case are an error. A call without an `id` takes one that names the component and its number, such as `counter_1`, and skips the ids that the script writes. The marks and the widgets of the view have ids qualified by the instance, as `apples.button`, and so do its plots, axes, legends, and compositions. The calls of one `id` in several statements or cells are one instance of one component, with equal targets and equal `NOT AGGREGATE` arguments. Two calls of one `id` in one chart, and a call above the definition, are errors. So is a facet of charts that show one instance in two panels, as the charts of the rows of an `EXTEND` that calls a component, when the query runs.
- A component takes no name of a function, and a function no name of a component. The body reads its parameters, its own variables and tables by their names, and the script's temporary tables and functions, so it declares no name of a parameter. It reads none of the script's variables, and none of the pipe `WITH` names of the query that calls it. The variables and the tables that it creates are private to the instance. An error of the body appears at the instance's first call, after the name of the component.
- In `avenger.events`, a body reads `mark_id` as the id of its own mark, as `'button'`, and as `NULL` on a mark outside the instance, so `counter` counts only the clicks on its own button. `keys.button` and `inverted.button` take the local id too. A body reads the rows of pointer moves anywhere on the charts, and the rows of the keyboard while its instance has the focus, as `OPTIONS (focusable = TRUE)` below describes. The script reads the instance's id in `mark_id`, as `'apples'`, for an event on any mark of the instance. A body takes a `SET` on a schedule and `avenger.previous`.
- In a stylesheet, the element `component` is the instance of a `CREATE COMPONENT` and `tool` is the instance of a `CREATE TOOL`, whose id is the instance's id: `component#apples mark#button` selects the mark `button` of the component instance `apples`, `tool#mean mark#rule` selects the mark `rule` of the tool instance `mean`, and `#button` selects the mark `button` of every instance.
- In the script, `exclude => 'mass'` skips every selection writer, mark and widget of the instance `mass`, and `exclude => 'mass.bars'` skips one of them. In the body, `exclude => 'bars'` names the instance's own mark.

#### Column parameters

A component or tool declares which arguments must identify columns. The call uses the same syntax for all three kinds of input.

| Parameter | Argument | What the body reads |
|---|---|---|
| `v FLOAT64` | A row expression such as `grams / 1000.0` | A column named `v` in `FROM GROUP ROWS` |
| `v FLOAT64 COLUMN` | A named column such as `grams` | The local column `v` and the caller's field name and type for selection predicates |
| `v FLOAT64 NOT AGGREGATE` | One value for the call | A value available to each statement |

In `SET sel = v BETWEEN lo AND hi OPTIONS (id = 'range')`, declare `v` with `COLUMN`. The analyzer checks this requirement when it analyzes the body at a call. The modifier also works with `ANY TYPE`. If another component forwards a row parameter to `v`, declare that parameter with `COLUMN` too. The selection tests the original field even when each component uses a different local name. Guards and bounds can use private variables and `NOT AGGREGATE` parameters. They cannot use row values.

To filter on a computed value, name it in a shared view, for example with `|> EXTEND grams / 1000.0 AS kg`. Pass `kg` to the writer and keep it in the queries that read the selection. Each call of the same instance must supply the same column name and type. Give the call a different instance ID to write a filter on another column.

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

An ordinary row parameter requires `FROM GROUP ROWS` in the view. If every row parameter has `COLUMN`, the view can omit `FROM GROUP ROWS` and draw from `one_row`. It still takes its arguments in an `AGGREGATE`. The tool can keep writing a filter when no rows reach the plot. For example, [range_brush](../examples/selection-set/modules/filters.av.sql) takes a `FLOAT64` column because numeric pointer positions in `inverted` have that type. The [host plots](../examples/selection-set/reports/ranges.av.qmd) supply fixed domains so users can drag across an empty plot.

```sql
IMPORT MODULE fixture.*;
DECLARE clicks INT64;
DECLARE mean_mass FLOAT64 DEFAULT (FROM penguins |> AGGREGATE AVG(body_mass_g));

CREATE TOOL mean_rule(OUT n_clicks INT64, spot FLOAT64 NOT AGGREGATE)
BEGIN
    SET n_clicks = (
        FROM avenger.events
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

A `CREATE COMPONENT` view can stand alone or sit beside a plot. Pass a component call in `controls => [...]` on a mark or a `layer` to place its whole view on one side of the plot. The call's `orient` overrides `OPTIONS (orient = ...)` on the definition. The default is `'bottom'`. A component can return a single plot, `flex_row`, `flex_column` or `flex_wrap`. The array accepts widget and component calls. To use a flex container there, define a component that returns it. A component cannot be a positional argument of `layer(...)`.

The [player component](../examples/canvas/modules/transport.av.sql) puts a reset button, slider and frame number in one row. The [standalone player](../examples/canvas/player.av.sql) selects `player(&frame, id => 'player')` as its chart. The [hosted player](../examples/canvas/hosted-player.av.sql) uses `controls => [player(&frame, id => 'player')]` on a bar chart.

This slider takes the full width of the plot and sets its height to 40 pixels.

```sql
IMPORT MODULE fixture.*;
DECLARE least FLOAT64 DEFAULT 4000;

CREATE COMPONENT mass_slider(INOUT v FLOAT64, col FLOAT64)
OPTIONS (orient = 'bottom')
BEGIN
    SET v = IFNULL((
        FROM avenger.events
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

- Each side keeps widgets and components in call order. A single plot without a length along its side takes a line of its own. Set `width` at the top or bottom, or `height` at the left or right, to give it a fixed length. Use `min_width` and `preferred_width` (or their height counterparts) for a flexible plot.
- A flex container occupies one slot. Its children and padding determine how much room it needs. Flexible controls shrink to their minima before the next control wraps to a new line. Each line shares spare room among flexible controls. A `flex_wrap` can also wrap inside its slot.
- The stylesheet sets `offset` to 12 pixels for both components and widgets. Each control sits that far from the near edge of its line. The largest offset in the line sets the gap between controls. Use `component#mass { offset: 20; }` to change the offset of one instance.
- Hosted views omit axes, grid lines, plot borders and legends by default. A local scale can request an axis or legend explicitly, for example `x(v, axis => title('Frame'))`. The view reserves space for it. Standalone views retain their usual guides.
- A component fits its own scales by default. Add `OPTIONS (inherit_scales = ['color', 'size'])` to its definition to read those scales from a host without changing the host's domain, palette or legend. Each requested channel matches independently and exactly. If the host supplies `color` alone, the component still fits `size` locally. A host's `fill` cannot supply `color`. Standalone calls use local scales.
- Several host layers can share a matching scale. If they use independent scales for a requested channel, share the scale or remove that channel from `inherit_scales`. Positions always stay local. Direct encodings such as `value('red')` bypass scales.
- A drag that starts on a control stays with the control: `inverted.<id>` gives the pointer through the control's scales, and a pointer past its edge gives the value at the edge.
- A `layer` with only `tools` or `controls` and no marks is an error, since no plot holds them.
- A pipe `WHERE` above the call, in its query, that reads a target of the call warns when the view reads the call's rows and the call gives no `domain`, since the filter changes the rows that the view fits as the target moves.
- `orient` is an option of a component's call, so a parameter takes another name, as it does for `id`. `orient` on a `CREATE TOOL` definition or call is an error.

`OPTIONS (focusable = TRUE)` makes an instance take the keyboard focus. The Tab key moves the focus through the focusable instances of a chart in the order of its composition, a press in the plot of an instance gives it the focus, and a press beside every instance or on a widget, or the Tab key past the last instance, takes it away:

- The body of a focusable instance reads the key rows of `avenger.events` only while it has the focus, and its own `focus` and `blur` rows, whose `mark_id` is its `id`. A `focus` row from the Tab key has the `key` `Tab`.
- The body of an instance without the option reads no key row and no `focus` or `blur` row, and a test of `type` against one of their types is an error, with a help that adds the option.
- An instance is one stop of the Tab key, also when its view holds several plots.
- While an instance has the focus from the Tab key, or from a key pressed after a press gave it the focus, the chart draws one focus ring around the outer box of a flex container, or around each plot in other views. The selectors `component:focus-visible` and `tool:focus-visible` style the ring with the outline properties. `OPTIONS (focus_ring = FALSE)` draws none, for a view that draws its own ring. `focus_ring` without `focusable = TRUE` is an error.

A module holds `CREATE PUBLIC COMPONENT`, `CREATE PRIVATE COMPONENT`, `CREATE PUBLIC TOOL`, and `CREATE PRIVATE TOOL`. A script calls a public component or tool through an import, as `controls.toggle(...)` after `IMPORT MODULE controls`, or `toggle(...)` after `IMPORT MODULE controls.*`. The body of a module's component or tool reads the items of its module, its private functions among them, and the names that the module's imports bind, and none of the script's.

The view of a component calls other components, whose instances are private parts of the instance that runs the view. Each instance has its own parts, with their own state, and the script, its events, the Tab key, and the focus ring see only the outer instance:

```sql
DECLARE low FLOAT64;
DECLARE high FLOAT64;

CREATE COMPONENT knob(OUT v FLOAT64, active BOOL NOT AGGREGATE)
OPTIONS (focusable = TRUE)
BEGIN
    SET v = IFNULL((
        FROM avenger.events
        |> WHERE (type = 'click' AND mark_id = 'thumb') OR (active AND type = 'key_press')
        |> AGGREGATE COUNT(*)
    ), 0);
    FROM one_row
    |> AGGREGATE mark_symbol(x => value(0.5), y => value(0.5), size => 300, id => 'thumb') AS chart;
END;

CREATE COMPONENT span(OUT lo FLOAT64, OUT hi FLOAT64)
OPTIONS (focusable = TRUE)
BEGIN
    FROM one_row
    |> SELECT hconcat(knob(&lo, TRUE, id => 'lo'), knob(&hi, FALSE, id => 'hi')) AS chart;
END;

FROM one_row
|> SELECT span(&low, &high, id => 'r') AS chart
```

- Only the view calls components. A call in another statement of a body is an error.
- A part's head, which checks its call and binds its targets and its `NOT AGGREGATE` arguments, and its body run after the body of its instance and before its view, as an instance of the script runs before the statement that calls it. Its targets name the variables of its instance, as `&lo` names the target `lo` of `span`, and its arguments read the parameters of its instance. A part's own variables are those of its instance's id, its own id, and their names, as `r.hi.v`.
- A variable keeps one writer through the parts: two parts that write one target of their instance, and a part that writes a variable that a `SET` or a widget of a component above it also writes, are errors at the call of the instance.
- A part's id is its own `id`, or `{component}_{n}` counted among the calls of the view. In the chart, its marks have its id after its instance's, as `r.lo.thumb` for an instance `r` of `span`.
- Each body reads the `mark_id` of its own marks by their ids and of each part as the part's id, so a click on `r.lo.thumb` is on `thumb` in the body of `knob`, on `lo` in the body of `span`, and on `r` in the script. A part's id that the id of a mark of the view also takes is an error.
- `exclude => 'r'` in the script skips the clauses of every mark and widget of `r` and of its parts, and the body of `span` skips those of one part by the part's id, as `exclude => 'lo'`.
- A focusable part reads the keys while the instance of the script that holds it has the focus, and the view gates which part acts through an argument, as `active` above. A focusable part of an instance without `focusable = TRUE` is an error, and a part's `focus_ring` has no effect.
- A part's `component` or `tool` stands under its instance's, so `component#r component#lo mark#thumb` selects the `thumb` of one part and `component#r mark#thumb` selects the `thumb` of each. The outline and (for a component) the `offset` of the outer instance apply to the plots of its parts.
- A component that calls itself, directly or through other components, is an error at the call that closes the cycle. A control part in `controls => [...]` of a view that draws as a control itself is an error, since a control holds no controls.
- The view of a module's component calls the components of its module, its private ones too, and those that the module's imports bind, so the public components of a module can share private parts.

## Targets of a call

`&` marks the target of a call, the variable or the selection that the call writes: the target of a widget, the selection of `select`, and a target of a component. A read of a variable or a selection takes no `&`, as `WHERE picked`.

- `&` stands at the start of an argument, before a name.
- A target without `&` is an error, with a help that adds it. `&` on an argument that is no target is an error, with a help that removes it.
- `&` says that the call writes the target, and nothing of whether it reads it: `OUT` and `INOUT` targets both take it.
- A selection that a body passes on to a tool or a widget takes `&` again, as `select(&sel, ...)` in the body of `brush_histogram(&picked, ...)`.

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
  a position scale must agree on its inset.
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
  `height` without a minimum or preference on that axis.
- In a flex row or column, `flex` sizes the entire child including its guides. Use
  `flex(child, grow => 1)` to let a child grow past its preferred size.

## Drawing in canvas coordinates

Use `mark_canvas_rect`, `mark_canvas_rule`, `mark_canvas_symbol`, `mark_canvas_line`,
`mark_canvas_path`, `mark_canvas_text` and `mark_canvas_image` in an `AGGREGATE`.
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

For a resizable drawing, give a mark `coord => canvas(view_box => [240, 120])`.
The optional four-number form is `[x, y, width, height]`. Layers of one canvas
share the same view box. Avenger scales the drawing uniformly, centers it and
clips it at the fitted edges. A host that supplies only the width or height
gets the other dimension from the view box's aspect ratio. When both are fixed,
any remaining space forms gutters. Text, strokes, images and shapes resize with
the drawing. Symbol `size` is an area in square drawing units.

Canvas positions have no scales, axes or navigation. Non-position encodings such
as `color` retain their usual scale behavior. Use a keyed point selection or read
`inverted.ball.x` and `inverted.ball.y` for a mark with `id => 'ball'`. Both
coordinates are `FLOAT64` in drawing units. A press in a gutter misses the drawing.
A drag that starts inside stays at the nearest edge when it leaves.

Try `avenger view examples/canvas/playfield.av.sql` and click to move the ball.
Resize the window and check that clicks still place the ball under the pointer.

### Anchored overlays

Use `overlay(base, foreground)` to draw a second chart over the first. For example,
place a script update meter 8 CSS pixels from the top-right corner of a canvas.

```sql
IMPORT MODULE avenger.controls.fps;

FROM one_row
|> AGGREGATE mark_canvas_rect(fill => '#acdace', coord => canvas(view_box => [240, 120])) AS game
|> SELECT overlay(game, fps(), anchor => 'top_right', inset => 8) AS chart
```

The base determines the chart size. The foreground keeps its own scales, guides and
coordinates. A label stays the same size as the base grows or shrinks. Use `layer`
for marks that share a coordinate system. A `NULL` base gives `NULL`. A `NULL`
foreground leaves the base unchanged.

- `relative_to => 'chart'` uses the entire chart, including guides and canvas gutters.
  Use `'plot'` for the drawing area inside the axes or the fitted canvas. This requires
  a single base plot, which can have several layers. To put a badge on one plot of a
  dashboard, apply `overlay` to that plot before composing the dashboard.
- `anchor` defaults to `'center'`. The other positions are `'top_left'`, `'top'`,
  `'top_right'`, `'left'`, `'right'`, `'bottom_left'`, `'bottom'` and `'bottom_right'`.
- `inset` reserves the same nonnegative space on each edge. `stretch` fills the
  remaining space on `'x'`, `'y'`, `'both'` or `'none'` (the default). On the other
  axes the foreground uses its natural size. After placement, `dx` moves it right
  and `dy` moves it down. Use negative values to move left or up. All three distances
  default to zero CSS pixels.
- `clip` limits drawing and hits to the original reference box. It defaults to `TRUE`
  for `'plot'` and `FALSE` for `'chart'`. The outermost foreground draws above the
  other chart marks. Built-in widgets occupy a separate layer above all chart
  marks in the viewer, on a page and in still exports.
  If the pointer misses its interactive targets, the chart underneath receives the event.
  Only a hit on an interactive mark targets a foreground plot. Its empty
  background passes the pointer through. Set `interactive => FALSE` on decorative marks.

`avenger.controls.fps` counts scheduled script updates. It shows `— FPS` until at
least half a second has elapsed, then divides the number of updates by the elapsed
time and rounds to whole updates per second. A still image shows the initial label.
The rate can differ from the number of frames the display presents. Calling `fps()`
keeps an idle view ticking. A host can request a chart on every tick, but the private
counter alone does not change the label. Importing the component alone adds no schedule.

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

## Choices of a pipeline

`|> IF condition THEN (subpipeline) [ELSEIF condition THEN (subpipeline) ...] ELSE (subpipeline)` runs the rows of its input through a branch. `ELSE` is required, and `ELSE ()` passes the rows through. The branches give the same names of columns in the same order, and each column takes the common type of its branches, as in a set operation. A branch reads the range variables of the input, and the rows after the operator have none, so `|> AS name` names them. A variable, which a checkbox can set, switches a chart between the rows and their means:

```sql
IMPORT MODULE fixture.*;
DECLARE detail BOOL DEFAULT FALSE;
FROM penguins
|> IF detail THEN (|> SELECT species, body_mass_g)
   ELSE (|> AGGREGATE AVG(body_mass_g) AS body_mass_g GROUP BY species)
|> AGGREGATE mark_symbol(x => species, y => body_mass_g) AS chart
```

- A condition that reads no column of the input and calls no volatile function outside a subquery is scalar: a declared variable, a query parameter, or a subquery, such as `(FROM penguins |> AGGREGATE COUNT(*)) > 10000`. The scalar conditions choose one branch for every row before the rows run, and only that branch runs, on an input of no rows too. The rows keep the order of the branch.
- A condition that reads a column of the input is per-row, and so is each condition after it. Each row goes to the branch of the first condition that holds, and `FALSE` and `NULL` pass it on. The rows of every branch come out with no order, and an `ORDER BY` that ends a per-row branch has a warning. A branch that no row reaches gives no rows, even an aggregate without groups. When scalar conditions come first, they choose first, and the per-row conditions run when none of them holds.
- A subquery of a condition doesn't read a column of the input. A per-row condition holds no `IN` or `EXISTS` of a subquery: join the rows of the subquery before the `IF`, and test a column of the join. An aggregate or a window function in a condition is an error outside a subquery.
- A per-row `IF` doesn't take the rows of the last run of a recursion, so a recursive term writes such a choice with `CASE` or `WHERE`. An `IF` doesn't read a column of the query around it.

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
- `GROUP ROWS` in another place is an error: in `WHERE`, `SELECT`, `EXTEND`, `ORDER BY`, or `GROUP BY`, in an aggregate's argument or a mark's channel, in a subquery of the subquery, or in a `JOIN`'s query. `IN` over `GROUP ROWS` is an error, which `EXISTS(FROM GROUP ROWS |> WHERE column = value)` replaces. So is `GROUP ROWS` in an `AGGREGATE` with `GROUPING SETS`, `ROLLUP`, `CUBE`, or `()`, or whose input reads a column of a query around it, and a subquery over `GROUP ROWS` that reads a column of a query around the `AGGREGATE`.

## Events

Use [`avenger interact`](../avenger-cli/README.md#scripted-interaction) to replay input offscreen, inspect event rows and selections, and record a chart. The command advances the clock of scheduled statements with the script.

The built-in table `avenger.events` holds the events of the pointer and of the keyboard on the charts of a script, one row for each event, in their order. A query reduces the events to what a chart needs, such as the latest click, and the chart follows the reader in a window of `avenger view` and in a page:

```sql
IMPORT MODULE fixture.*;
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

- A row has `seq`, the place of its event from 1, `ts`, its time, and `type`: `mouse_down`, `mouse_up`, `mouse_cancel`, `cursor_moved`, `cursor_left`, `mouse_wheel`, `key_press`, `key_release`, `click`, `double_click`, `focus`, `blur`, or `set`, the row of a variable below. It has the `button` of a press, a release, or a click, the `key` of a key event, the modifier keys `shift`, `alt`, `ctrl`, and `meta`, and whether a tool of the chart `consumed` the input. `px` and `py` are the position of the pointer in the pixels of its chart, `mark_id` is the `id` of the mark under the pointer, `mark_type` the mark function that drew it, as `mark_symbol`, and `mark_role` the roles from the root of the chart down to the mark, joined by dots, as `boxplot.outliers`, or `NULL` when no node on the path has a role. `instance` is the index of the instance there. `focused` is the `id` of the focusable component instance or of the widget that has the keyboard focus before the event, or after the move in a `focus` or a `blur` row, or `NULL`.
- After `py`, `wheel_x` and `wheel_y` are the horizontal and vertical amounts of a `mouse_wheel` row in notches, as `FLOAT64`. One line or 100 logical pixels is one notch. Positive amounts move content right and down respectively. Both values are present, including zero for a stationary axis. Other rows have `NULL` in both columns. A pinch on a page gives vertical travel of one notch for each factor of 1.2 by which the fingers spread. The amounts have no navigation limit.
- Consecutive wheel rows of one chart with the same `shift`, `alt`, `ctrl` and `meta` combine until the host takes the rows. The row holds the sum on each axis, even when it is zero, and `consumed` is true if any input was consumed. All other input fields come from the latest row. An intervening move or any other row starts a new run. The log gives each combined row one `seq`. A native window takes rows once per frame. A browser can take rows after each input, so row counts can differ for the same travel.
- A mark with an `id` has a field of its name in three struct columns. `keys.bars` holds the `keys` of the mark `bars`, with the names and the types of their columns, in the rows of an event on an instance of the mark. `inverted.bars` holds the position of the pointer through the scales of the mark, as `inverted.bars.x`, in the rows of an event in a plot that draws the mark, on an instance or not. `domain.bars` holds the domains of the scales of its positions, as arrays, in the same rows and in key rows while its instance has the keyboard focus, and a navigation changes them from the row after its input. A facet with an `id` has a field in the struct column `facet`, as `facet.panels.island`, which holds the key of the panel of the event.
- A statement has the fields of the marks and of the facets that it names, which are those of the other statements of the script, above the read or below it. So a read of the events of a mark stands in another statement than the mark.
- A chart follows the events of its own mark through a name with a declared type, as `picked` above: the read stands above the statement of the mark, which reads the variable. The declaration is the type of a `DECLARE`, or the column list of a temporary table, as `CREATE TABLE picked (species STRING) AS ...`. Without it, the read has an error that names the declaration to add. A statement of a mark that does not read the result of the read needs no declaration.
- A script reads the events in the query of a `SET` of a variable, in the query of a `CREATE TABLE`, and in the query of a chart. The table has no row before the first event, so a scalar subquery of it gives `NULL`, and a `SET` gives the first state of its variable with `IFNULL` or with an aggregate that has a value over no row, such as `COUNT`. A run that happens once reads no event, so an image of `avenger render` shows a chart before any event.
- A query of the events runs incrementally when it reduces them with an aggregate, with `DISTINCT`, with an `ORDER BY ... LIMIT` whose last key is `seq` and whose count is a literal or a variable that no widget, event, or schedule changes, or with a `MATCH_RECOGNIZE` ordered by `seq`, over steps that read one event at a time, such as `WHERE` and `SELECT`. Each frame of events then costs the query its new events. A join of the result with a table, or a filter of it, runs after the reduction. An `ORDER BY ... LIMIT` directly over the matches of a `MATCH_RECOGNIZE` keeps only the matches of its limit, as `ORDER BY last_seq DESC |> LIMIT 1` keeps the latest match. A pattern whose last variable is optional matches a gesture in progress, so the measures of a drag follow the pointer.
- A query that does not reduce the events so, such as one with a window function or a join over the events themselves, reads every event again at each frame. It gives the same rows, and `avenger check` gives it a warning at the operator that causes it, with a help that tells what to write in its place.
- A query that runs incrementally can still have a cost that grows, and `avenger check` gives each such cost a warning too. A pointer move can start a match of a `MATCH_RECOGNIZE` whose first variable does not test `type`, as `a AS mark_id = 'track'`, so a match stays for each move. A match that can end in a repetition of a variable with the condition `TRUE` has no row that closes it. An aggregate with `seq` as a group key keeps a group for each event. A reduction that reads a variable which a statement over the events or on a schedule sets builds again from every event at each new value. A lower bound of `seq` or of a timestamp of the events is the form without that cost, as `|> WHERE ts >= since` or `|> WHERE seq > n - 10` before the reduction: a new value builds the reduction from the events at and after it. The comparison is `>=`, `>`, or `=`, at the top level of the `WHERE`, between the column itself and a value of variables and literals, and the reduction reads the variable at no other place. Such a bound by a variable that a statement with `every = 'frame'` sets, or by a variable that a `SET` gives such a value, still builds the reduction at each frame, which has its own warning. An `ORDER BY ... LIMIT` over the matches of a `MATCH_RECOGNIZE` keeps every match, and not only the matches of its limit, when the query reads the matches at several places under orders or limits that differ, when its count is no literal, or when the stages or order before the `LIMIT` read a selection or a subquery. A temporary table that holds the order and the limit gives them to each statement that reads it, so its reads are equal.
- `avenger check --events` lists each read of the events with how it runs: `fast` with its reduction, `grows` with its cost, or `batch` with the causes for which it reads every event again.

A `SET` on a schedule with `events = TRUE` adds a row to the events for each new value of its variable. So a query reads the values that the variable had, and a pattern reads its changes among the clicks:

```sql
DECLARE gap FLOAT64;

SET gap = RAND() OPTIONS (every = 1500, events = TRUE);

FROM avenger.events
|> WHERE variable = 'gap'
|> AGGREGATE COUNT(*) AS chances, AVG(value.gap) AS mean
```

- The row has the `type` `set`, the name of the variable in `variable`, and the time of the run in `ts`. `value.gap` is the new value, with the type of the `DECLARE` of `gap`: the struct column `value` has a field of each variable that the statement names in it, and the field is `NULL` in the rows of the other variables and of the pointer.
- The variable has a number, a string, a boolean, a date, or a timestamp. A run that leaves the value as it is adds no row, and a variable without `events = TRUE` makes none, so a path in `value` that names it is an error.
- The rows of a tick are one frame of events after its statements. A `SET` with `events = TRUE` that reads the events, its own rows among them, runs at its periods only. So a `SET` of each frame keeps a condition among the events: the frame in which it comes true writes one row, which a pattern reads between the clicks.

## State that changes on input

A variable `SET` or a typed temporary `CREATE TABLE` can remember a value or rows between interactions. Omit `every` to run it once when the script opens, then only when a current input changes. Use `avenger.previous.name` for the value or rows at the start of the update. Use `avenger.new_events` for the events this statement has yet to consume.

```sql
DECLARE clicks INT64 DEFAULT 0;
DECLARE delta INT64 DEFAULT 0;
SET clicks = avenger.previous.clicks + (
    FROM avenger.new_events
    |> WHERE type = 'click'
    |> AGGREGATE COUNT(*)
);
SET delta = clicks - avenger.previous.clicks;
FROM one_row |> SELECT clicks, delta
```

Two clicks in one batch increase `clicks` by two. The current value of `clicks` changes, so `delta` becomes two. A pointer move gives the counter another event. Its value stays the same, so `delta` stays two. An idle chart needs no timer.

- A previous read supplies state to a statement that is already running. It never requests an update. `SET old = avenger.previous.clicks` alone samples once when the script opens. To sample on changes to `clicks`, assign `SET (now_count, old_count) = (clicks, avenger.previous.clicks)` to two declared variables.
- Statements run in script order. Current names give the results of earlier statements in the batch. Previous values start at the declared defaults or typed nulls. Previous tables start empty. Give the table a column list and give a variable one `SET`. A previous read can refer to a later writer.
- A statement that supplies previous state, reads previous input state or consumes `avenger.new_events` keeps its result. Its current inputs include variables, tables and the selection clauses it reads. A change to any member's inputs runs an entire tuple assignment once. A constant such as `SET started = TRUE` can provide a previous value for a one-time initialization guard.
- Each reader of `avenger.new_events` keeps its own place in the log. All new rows wake that reader, even when a filter discards them. A change to a different input can give it an empty delta. A successful statement consumes its rows once. A failed statement leaves its position unchanged and stops the batch. Earlier statements keep their results.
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
- An option reads what the value of a `SET` on a schedule reads, at the place of its statement in the tick: the new values and rows of the statements above it, the value or the rows that its own statement holds, and `avenger.previous.name` of a statement below it. So a statement below the `SET` of a state runs in the tick where the state changes. An option does not read `avenger.new_events`, and an option that fails is a statement that fails.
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
       FROM avenger.new_events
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
- `avenger.new_events` has the columns of `avenger.events`, and holds the events since the latest run of the statement that reads it, so each event reaches the statement once. A statement gets no event that arrived while it was not enabled: in the tick that enables it, it reads the events of that tick. A variable `SET` or a typed temporary table can also consume it on input changes.
- What reads the table is computed again when a run changed its rows, and a run that gives the same rows runs nothing. A run that fails ends its tick: its table keeps its rows, the statements below it wait for the next tick, and the statements above it keep their new rows and values.
- A run that happens once, as `avenger render` does, runs each statement once, in the order of the script, from no row and no event. A window of `avenger view` keeps the rows of a table through an edit of its script while the columns stay the same.

## Where to look

- `avenger-sql/README.md`: the language, marks, the table of events, statements on a schedule, transforms, `MATCH_RECOGNIZE`'s choices, and conformance with GoogleSQL.
- `examples/quarto-events`: a document of charts that read the events.
- `avenger-sql-syntax/sql.ungram`: the grammar of the subset.
- `library::reference`: every function, its forms, and its parameters.
- `avenger-chart/VEGA-LITE.md`: the names of Vega-Lite and Altair in the format and in avenger-sql.
