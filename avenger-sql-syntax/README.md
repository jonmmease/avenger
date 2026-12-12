# avenger-sql-syntax

The parser builds a lossless syntax tree for a script or a module. Typed nodes expose the statements and their source ranges.

```rust
use avenger_sql_syntax::{ast, parse};

let parse = parse("FROM orders |> WHERE total > 10 |> AGGREGATE SUM(total) GROUP BY region");
assert!(parse.ok());
let script = parse.script().unwrap();
let Some(ast::Stmt::Query(query)) = script.stmts().next() else { unreachable!() };
for operator in query.pipe_operators() {
    println!("{operator}");
}
```

## Choosing a parser

Use `parse` for scripts and `parse_module` for modules. The host chooses the role from the project layout.

## Shared and local definitions

A module begins with `MODULE` and a path. Its definitions take `PUBLIC` or `PRIVATE`. A script defines local tables and views without a scope keyword. It can import module members and stylesheets. See the [language guide](../avenger-sql/SPEC.md#tables-and-views-in-modules).

## The tree

`parse` and `parse_module` never fail. Each returns a `rowan` tree that holds every byte of the text, comments and whitespace included, with a range on every node. Every node is a `SyntaxNode` of a `SyntaxKind`. A comment before a statement or a pipe operator belongs to that node, and no node starts or ends with trivia.

`sql.ungram` describes the children of each kind of node, with notes on the GoogleSQL sources, the subset, and the forms left out. The grammar describes the tree, and the hand-written parser builds it. A test checks that every tree of the test corpora has the shape that the grammar describes.

## Typed nodes

`build.rs` reads `sql.ungram` and generates the node kinds of `SyntaxKind` and the typed nodes of `ast`. A typed node, such as `ast::PipeWhere`, wraps a node of its kind and has an accessor for each child, such as `condition()`. A rule that chooses between nodes, such as `Expr`, is an enum. Since a tree of a text with errors can lack any part, an accessor returns an `Option` or an iterator. `src/ast/manual.rs` adds the accessors that decode text: the values of literals, the text of names, the operators of expressions, and the modifiers of `CREATE` statements.

## Diagnostics

Each error is a `Diagnostic`, with a `DiagnosticCode`, a range, a message, help, and fixes, which are the edits that repair the text. Three stages report errors:

- The lexer reports malformed tokens, such as an unclosed string.
- The parser reports the errors of the grammar. It puts what it cannot read into `ERROR` nodes and goes on at the next `,`, `)`, `|>` or `;`.
- The validation pass, `src/validation.rs`, reports the checks that GoogleSQL makes after its parser and the statements that each role of a text holds: the rules of modules and scripts, the order of `DECLARE`, the clauses that each kind of function takes, the joins after comma joins, and the escapes of literals.

## Completion

`expected_at(text, offset, role)` returns what the grammar accepts at a cursor of a text of `role`: keywords, tokens, names in their roles (a column, a table, a function, and so on), expressions, types, pipe operators, and statements, and words outside the lexer's keywords: a set of words, such as the date parts, the sampling methods, and the words that start an expression or a pipe operator, and phrases, such as `BY NAME`, which the grammar takes only whole. When the text ends inside a phrase, the result holds the rest of it, as `NAME` after `UNION ALL BY`. When a word ends at the cursor, the result is what can take that word's place.

Completion depends on the role and the tokens before the cursor. For example, a script can import a stylesheet and a module cannot.

## Highlighting

`highlight(root)` classifies the tokens of a tree for syntax highlighting, in the order of the text. A word is a keyword only where the parser read it as one, so a column named `name` is a name in `|> SELECT name` and `NAME` is a keyword in `BY NAME`. A name takes the role of the node around it, with the roles of completion: the path of a `FROM` item is a table, the path of a call is a function, and the first name of a path in an expression is a column. A function after `FROM` or a pipe `CALL` is a table function, and a `CREATE` tells the kind of the function that it defines, while the syntax leaves the kind of another call unresolved. In the options of the files that a statement reads, an external table's `OPTIONS (...)` or `FROM FILES (...)`, the string of `format` is a `Format` and each string of `uris` a `Uri`, so that a theme can show a format as a constant and a URI as a path. Each range also says whether it defines a name, as an alias or a parameter does. Only scope tells a column from a variable of a script or a range variable, and a scalar function from an aggregate, so a semantic model refines these ranges, as avenger-sql's `Model::refine_highlights` does. The refinement also gives the classes that the syntax never gives: `RangeVariable`, the roles of the functions of avenger-chart, and `EnumValue`, a string that a parameter takes as one value of a set.

## Layout

`layout` lays out text in lines of at most 100 characters. A `Doc` is text with the places where it can break, and a group of a `Doc` stays on one line when it fits in the rest of its line, and otherwise breaks while the groups inside it decide again. `list` lays out a call or an array: on one line, or with each item on a line of its own, a step deeper than the line that opens it, followed by a comma, and the closer back at that line's depth. The step is `INDENT`, 4, or `PIPE_STEP`, 1, for a list that a pipe operator's line opens, whose depth is that of the operator's keyword, so that its items are 4 deeper than the `|>`. avenger-sql's printer of lifted calls writes the calls that it generates with it.

## Formatting

`format::format(text, role)` applies the [SQL style guide](../avenger-sql/STYLE.md).

## Indentation

`indent::depth(text, line_start)` computes indentation at the start of a line.

## Tests

The tests check the corpora in `tests/common` against GoogleSQL's grammar and parser tests, and compare five trees with the baselines in `tests/baselines`. A test that finds a different tree writes it to `tests/output/`, and copying it to `tests/baselines/` accepts it.

## Conformance with GoogleSQL

The ignored test in `tests/conformance.rs` compares shared grammar with GoogleSQL.

The check needs the binary at `scratch/tools/googlesql/execute_query_macos` and the corpus, which `tests/conformance/extract.py` writes to `scratch/tools/googlesql/parser-corpus.txt` from a checkout of GoogleSQL at the binary's tag, so the repository holds no text of GoogleSQL's tests. Without them, the test skips with a message. From the repository's root:

```bash
python3 avenger-sql-syntax/tests/conformance/extract.py
```

```bash
CARGO_TARGET_DIR=target cargo test --release -p avenger-sql-syntax --test conformance -- --ignored
```
