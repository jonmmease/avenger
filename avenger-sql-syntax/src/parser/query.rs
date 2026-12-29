//! Queries, the items of `FROM`, and the pipe operators.

use super::{expr::BIT_OR_LEVEL, is_reserved, CompletedMarker, Parser};
use crate::{
    diagnostic::{DiagnosticCode, TextEdit},
    Expected, FunctionRole, NameRole,
    SyntaxKind::{self, *},
};

/// The help for a query that doesn't start with `FROM`.
const FROM_FIRST: &str = "a query starts with FROM, as in `FROM t |> SELECT a`";

/// The words that start each pipe operator that avenger-sql reads, with the words that the first
/// takes after it, such as `ORDER BY`.
pub const PIPE_OPERATORS: &[&str] = &[
    "SELECT",
    "EXTEND",
    "SET",
    "DROP",
    "RENAME",
    "AS",
    "WHERE",
    "AGGREGATE",
    "DISTINCT",
    "ORDER BY",
    "LIMIT",
    "UNION ALL",
    "UNION DISTINCT",
    "INTERSECT ALL",
    "INTERSECT DISTINCT",
    "EXCEPT ALL",
    "EXCEPT DISTINCT",
    "FULL UNION ALL BY NAME",
    "LEFT UNION ALL BY NAME",
    "INNER UNION ALL BY NAME",
    "RECURSIVE UNION ALL",
    "RECURSIVE UNION DISTINCT",
    "IF",
    "CASE",
    "MATCH",
    "JOIN",
    "INNER JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "NATURAL JOIN",
    "CALL",
    "TABLESAMPLE",
    "WITH",
    "PIVOT",
    "UNPIVOT",
    "MATCH_RECOGNIZE",
];

/// The sampling methods of `TABLESAMPLE`.
const SAMPLE_METHODS: &[&str] = &["BERNOULLI", "SYSTEM", "RESERVOIR"];

/// The pipe operators of GoogleSQL that avenger-sql does not read.
const UNSUPPORTED_OPERATORS: &[&str] = &[
    "WINDOW",
    "FINISH",
    "DESCRIBE",
    "STATIC_DESCRIBE",
    "ASSERT",
    "LOG",
    "FORK",
    "TEE",
    "EXPORT",
    "CREATE",
    "INSERT",
    "ALIGN",
];

impl Parser<'_> {
    /// `FROM from_clause pipe_operator*`, or `(query) [AS alias] pipe_operator*`.
    pub(super) fn query(&mut self) -> Option<CompletedMarker> {
        if !self.enter() {
            return None;
        }
        let marker = self.start();
        if self.at(L_PAREN) {
            self.parenthesized_query();
            if self.at_keyword("AS") {
                let alias = self.start();
                self.bump_keyword();
                self.name(NameRole::Alias);
                alias.complete(self, ALIAS);
            }
        } else if self.at_keyword("FROM") {
            let from = self.start();
            self.bump_keyword();
            self.sources();
            from.complete(self, FROM_CLAUSE);
        } else if self.at_keyword("SELECT") && !self.has_non_pipe_select_clause() {
            let select = self.start();
            self.pipe_select_body();
            select.complete(self, PIPE_SELECT);
            if !self.at_operator_end() {
                self.error_expected("`|>`, `;` or the end of the query");
                self.skip_until(|p| p.at_sync());
            }
        } else if self.keyword_at(0, "TABLE") && matches!(self.nth(1), WORD | QUOTED_IDENT | STRING)
        {
            // GoogleSQL's `TABLE t`, a query of a table's rows.
            let range = self.range();
            self.error(
                DiagnosticCode::NotPipeSyntax,
                range,
                "avenger-sql reads pipe queries, so a query of a table is `FROM t`",
            );
            let error = self.start();
            self.bump_keyword();
            match self.current() == STRING {
                true => {
                    self.bump();
                }
                false => {
                    self.table_path();
                }
            }
            error.complete(self, ERROR);
        } else if self.current() == PIPE {
            // GoogleSQL's subpipeline on its own, which avenger-sql has no input for.
            let range = self.range();
            self.error(
                DiagnosticCode::Unsupported,
                range,
                "avenger-sql has no subpipelines on their own",
            )
            .help(FROM_FIRST);
        } else {
            let select = self.keyword_at(0, "SELECT");
            let with = self.keyword_at(0, "WITH");
            // GoogleSQL's long form of the rows of a group, `WITH g() AS GROUP ROWS`.
            let group_rows = with
                && matches!(self.nth(1), WORD | QUOTED_IDENT)
                && self.nth(2) == L_PAREN
                && self.nth(3) == R_PAREN
                && self.keyword_at(4, "AS")
                && self.keyword_at(5, "GROUP")
                && self.keyword_at(6, "ROWS");
            let rewrite = select.then(|| self.pipe_rewrite()).flatten();
            let diagnostic = self.error_expected("`FROM`");
            if select {
                diagnostic.code = DiagnosticCode::NotPipeSyntax;
                diagnostic.help(format!("avenger-sql reads pipe queries: {FROM_FIRST}"));
                if let Some((range, replacement)) = rewrite {
                    diagnostic.fix(
                        "Rewrite as a pipe query",
                        vec![TextEdit { range, replacement }],
                    );
                }
            } else if with {
                diagnostic.code = DiagnosticCode::NotPipeSyntax;
                diagnostic.help(match group_rows {
                    true => "a query reads the rows of the group as its source, as in `(FROM GROUP ROWS |> AGGREGATE COUNT(*))`",
                    false => "a pipe WITH names queries, as in `FROM t |> WITH u AS (FROM v) |> JOIN u USING (k)`",
                });
            }
            self.skip_until(|p| p.at_sync());
        }
        // `at` records that a pipe operator can come here, which completion offers.
        while self.at(PIPE) {
            self.pipe_operator();
        }
        self.leave();
        Some(marker.complete(self, QUERY))
    }

    /// Whether a `SELECT` at token 0 contains a non-pipe SQL clause keyword at depth 0 before
    /// `|>`, `;`, `)`, `]`, `}`, or EOF. Tracks `CASE`/`MATCH ... END` blocks and `{ ... }`
    /// delimiters, and exempts `IS [NOT] DISTINCT FROM` and `EXCEPT (`.
    fn has_non_pipe_select_clause(&self) -> bool {
        let mut delim_depth: usize = 0;
        let mut block_depth: usize = 0;
        let mut n = 1;
        loop {
            match self.nth(n) {
                EOF => return false,
                SEMICOLON | PIPE if delim_depth == 0 => return false,
                L_PAREN | L_BRACK | L_BRACE => delim_depth += 1,
                R_PAREN | R_BRACK | R_BRACE if delim_depth == 0 => return false,
                R_PAREN | R_BRACK | R_BRACE => delim_depth -= 1,
                WORD if delim_depth == 0 => {
                    let word = self.nth_text(n).to_ascii_uppercase();
                    match word.as_str() {
                        "CASE" => block_depth += 1,
                        "MATCH" if self.match_expr_ahead_at(n) => block_depth += 1,
                        "END" if block_depth > 0 => block_depth -= 1,
                        "FROM" if block_depth == 0 => {
                            let is_distinct = n >= 2
                                && self.keyword_at(n - 1, "DISTINCT")
                                && self.keyword_at(n - 2, "IS");
                            let is_not_distinct = n >= 3
                                && self.keyword_at(n - 1, "DISTINCT")
                                && self.keyword_at(n - 2, "NOT")
                                && self.keyword_at(n - 3, "IS");
                            if !is_distinct && !is_not_distinct {
                                return true;
                            }
                        }
                        "EXCEPT" if block_depth == 0 => {
                            if self.nth(n + 1) != L_PAREN {
                                return true;
                            }
                        }
                        "WHERE" | "GROUP" | "HAVING" | "QUALIFY" | "ORDER" | "LIMIT" | "UNION"
                        | "INTERSECT"
                            if block_depth == 0 =>
                        {
                            return true;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            n += 1;
        }
    }

    /// The body of a pipe `SELECT` (shared by `|> SELECT` and bare `SELECT`).
    fn pipe_select_body(&mut self) {
        self.bump_keyword();
        if !self.eat_keyword("DISTINCT") {
            self.eat_keyword("ALL");
        }
        // `AS STRUCT` and `AS VALUE`, which the parser expects whole: `AS` and a type is
        // an error.
        let as_struct = self.at_keywords(&["AS", "STRUCT"]);
        let as_value = self.at_keywords(&["AS", "VALUE"]);
        if self.keyword_at(0, "AS") {
            if as_struct || as_value {
                let marker = self.start();
                self.bump_keyword();
                self.bump_keyword();
                marker.complete(self, SELECT_AS);
            } else {
                // `AS <type>` names a protocol buffer type.
                let range = self.range().cover(self.nth_range(1));
                self.error(
                    DiagnosticCode::Unsupported,
                    range,
                    "avenger-sql has no protocol buffer types, so no SELECT AS a type",
                );
                self.skip_until(|p| p.at_sync());
                return;
            }
        }
        self.select_list();
        self.window_clause();
    }

    /// The range of the standard query at the current `SELECT` and the pipe query that says the
    /// same, for the shape `SELECT items FROM sources [WHERE c] [ORDER BY k] [LIMIT n]`, without
    /// aggregates, grouping, windows or set operations, whose rewrite is the order of its clauses.
    fn pipe_rewrite(&self) -> Option<(rowan::TextRange, String)> {
        const CLAUSES: &[&str] = &["SELECT", "FROM", "WHERE", "ORDER", "LIMIT"];
        const OTHERS: &[&str] = &[
            "GROUP",
            "HAVING",
            "QUALIFY",
            "WINDOW",
            "UNION",
            "INTERSECT",
            "EXCEPT",
            "WITH",
        ];
        const AGGREGATES: &[&str] = &[
            "COUNT",
            "COUNTIF",
            "SUM",
            "AVG",
            "MIN",
            "MAX",
            "ANY_VALUE",
            "ARRAY_AGG",
            "STRING_AGG",
            "LOGICAL_AND",
            "LOGICAL_OR",
            "BIT_AND",
            "BIT_OR",
            "BIT_XOR",
            "APPROX_COUNT_DISTINCT",
            "STDDEV",
            "VARIANCE",
            "CORR",
            "COVAR_POP",
            "COVAR_SAMP",
        ];
        // The clauses at the query's own depth, each a keyword and the token after it.
        let mut clauses: Vec<(&str, usize)> = Vec::new();
        let mut depth = 0i32;
        let mut n = 0;
        let end = loop {
            match self.nth(n) {
                EOF => break n,
                SEMICOLON if depth == 0 => break n,
                PIPE if depth == 0 => return None,
                L_PAREN | L_BRACK => depth += 1,
                R_PAREN | R_BRACK if depth == 0 => break n,
                R_PAREN | R_BRACK => depth -= 1,
                WORD => {
                    let word = self.nth_text(n).to_ascii_uppercase();
                    if depth == 0 && OTHERS.contains(&word.as_str()) {
                        return None;
                    }
                    if AGGREGATES.contains(&word.as_str()) && self.nth(n + 1) == L_PAREN {
                        return None;
                    }
                    if depth == 0 {
                        if let Some(clause) = CLAUSES.iter().find(|clause| **clause == word) {
                            if clauses.iter().any(|(seen, _)| seen == clause) {
                                return None;
                            }
                            let skip = if word == "ORDER" { 2 } else { 1 };
                            clauses.push((clause, n + skip));
                        }
                    }
                }
                _ => {}
            }
            n += 1;
        };
        let order: Vec<&str> = clauses.iter().map(|(clause, _)| *clause).collect();
        let expected: Vec<&str> = (CLAUSES.iter().copied())
            .filter(|clause| order.contains(clause))
            .collect();
        if end == 0 || order != expected || !order.contains(&"FROM") {
            return None;
        }
        // The text of each clause, from the token after its keyword to the next clause.
        let text = |index: usize| -> &str {
            let start = self.nth_range(clauses[index].1).start();
            let stop = match clauses.get(index + 1) {
                Some((clause, after)) => {
                    let keyword = after - if *clause == "ORDER" { 2 } else { 1 };
                    self.nth_range(keyword).start()
                }
                None => self.nth_range(end - 1).end(),
            };
            if start > stop {
                return "";
            }
            self.source[usize::from(start)..usize::from(stop)].trim()
        };
        let clause_text = |name: &str| (clauses.iter().position(|(c, _)| *c == name)).map(text);
        let mut out = format!("FROM {}", clause_text("FROM")?);
        if let Some(filter) = clause_text("WHERE") {
            out.push_str(&format!(" |> WHERE {filter}"));
        }
        out.push_str(&format!(" |> SELECT {}", clause_text("SELECT")?));
        if let Some(keys) = clause_text("ORDER") {
            out.push_str(&format!(" |> ORDER BY {keys}"));
        }
        if let Some(count) = clause_text("LIMIT") {
            out.push_str(&format!(" |> LIMIT {count}"));
        }
        let range = self.range().cover(self.nth_range(end - 1));
        Some((range, out))
    }

    /// `(query)`
    pub(super) fn parenthesized_query(&mut self) -> CompletedMarker {
        let marker = self.start();
        self.parens(|p| {
            p.query();
        });
        marker.complete(self, PAREN_QUERY)
    }

    /// The sources of `FROM` and their joins. Commas and joins associate to the left, as in
    /// GoogleSQL, so `a, b JOIN c` joins `c` to the cross join of `a` and `b`.
    fn sources(&mut self) {
        let Some(mut item) = self.source() else {
            return;
        };
        loop {
            if self.current() == COMMA && self.operator_end_at(1) {
                self.bump();
                // A source can also start here: at the cursor, record what a source takes.
                if self.at_cursor() {
                    let checkpoint = self.checkpoint();
                    self.source();
                    self.rewind(&checkpoint);
                }
                return;
            }
            if self.current() == COMMA {
                let marker = item.precede(self);
                let op = self.start();
                self.bump();
                op.complete(self, JOIN_OP);
                self.source();
                item = marker.complete(self, JOIN);
                continue;
            }
            if !self.at_join() {
                return;
            }
            let marker = item.precede(self);
            self.join_op();
            self.source();
            self.join_condition();
            item = marker.complete(self, JOIN);
        }
    }

    /// Whether a join starts at the current token.
    fn at_join(&self) -> bool {
        let offset = usize::from(self.at_keyword("NATURAL"));
        [
            "JOIN", "INNER", "CROSS", "LEFT", "RIGHT", "FULL", "HASH", "LOOKUP",
        ]
        .iter()
        .any(|word| self.keyword_at(offset, word))
            || offset == 1
    }

    /// `[NATURAL] [INNER | CROSS | {LEFT | RIGHT | FULL} [OUTER]] JOIN`
    fn join_op(&mut self) {
        let marker = self.start();
        let natural = self.eat_keyword("NATURAL");
        let kind = SyntaxKind::keyword(self.nth_text(0));
        match kind {
            Some(JOIN_KW) => {}
            Some(INNER_KW | CROSS_KW) => {
                self.bump_keyword();
            }
            Some(LEFT_KW | RIGHT_KW | FULL_KW) => {
                self.bump_keyword();
                self.eat_keyword("OUTER");
            }
            // GoogleSQL's join hints.
            Some(HASH_KW | LOOKUP_KW) => {}
            _ if natural => {
                self.error_expected("a join").help =
                    Some("NATURAL comes before a join, as in `NATURAL JOIN u`".to_string());
            }
            _ => {}
        }
        if self.keyword_at(0, "HASH") || self.keyword_at(0, "LOOKUP") {
            self.unsupported_tokens(
                1,
                "avenger-sql's joins take no HASH or LOOKUP; its planner chooses how to join",
            );
        }
        self.expect_keyword("JOIN");
        marker.complete(self, JOIN_OP);
    }

    /// GoogleSQL's `PARTITION BY` and `ORDER BY` of a table function call, which avenger-sql
    /// reports and skips.
    fn call_order(&mut self) {
        if !((self.at_keyword("PARTITION") || self.at_keyword("ORDER")) && self.keyword_at(1, "BY"))
        {
            return;
        }
        let range = self.range();
        self.error(
            DiagnosticCode::Unsupported,
            range,
            "avenger-sql's table function calls take no PARTITION BY or ORDER BY",
        );
        self.skip_until(|p| p.at_sync());
    }

    /// `[ON expr | USING (columns)]`
    fn join_condition(&mut self) {
        let marker = self.start();
        let kind = if self.eat_keyword("ON") {
            self.expr();
            ON_CONDITION
        } else if self.eat_keyword("USING") {
            self.column_list_or_selectors();
            USING_CONDITION
        } else {
            marker.abandon(self);
            return;
        };
        marker.complete(self, kind);
        // GoogleSQL's several conditions after nested joins, as in `a JOIN b JOIN c USING (x)
        // USING (y)`.
        if self.at_keyword("ON") || self.at_keyword("USING") {
            let range = self.range();
            self.error(
                DiagnosticCode::Unsupported,
                range,
                "avenger-sql's joins take one condition each",
            )
            .help("put each join in parentheses with its condition");
            self.skip_until(|p| p.at_sync() || p.at_join() || p.current() == COMMA);
        }
    }

    /// A source of `FROM` or of a join, with its `TABLESAMPLE` clauses.
    fn source(&mut self) -> Option<CompletedMarker> {
        let mut item = self.source_primary()?;
        // As in GoogleSQL, `TABLESAMPLE` and `MATCH_RECOGNIZE` follow a source in any order.
        loop {
            let sample = self.at_keyword("TABLESAMPLE");
            if !sample && !self.at_keyword("MATCH_RECOGNIZE") {
                break;
            }
            let marker = item.precede(self);
            let kind = match sample {
                true => {
                    self.sample();
                    SAMPLE_SOURCE
                }
                false => {
                    self.match_recognize();
                    MATCH_RECOGNIZE_SOURCE
                }
            };
            item = marker.complete(self, kind);
        }
        Some(item)
    }

    /// A table, a query in parentheses, `UNNEST`, a table function call, `GROUP ROWS`, or a
    /// join in parentheses. A table, a query, `UNNEST`, a call and `GROUP ROWS` take an alias
    /// and then one `PIVOT` or `UNPIVOT`.
    fn source_primary(&mut self) -> Option<CompletedMarker> {
        let marker = self.start();
        let lateral = self.eat_keyword("LATERAL");
        let kind = if self.current() == L_PAREN {
            // A query, or a join when the join reads further than the query before its first
            // error.
            let query = match self.query_at(1) {
                true => Err(None),
                false => self
                    .attempt(|p| {
                        p.parenthesized_query();
                    })
                    .map_err(Some),
            };
            match query {
                Err(Some(at)) if !lateral && self.attempt_past(at, Self::parenthesized_join) => {
                    return Some(marker.complete(self, PAREN_JOIN));
                }
                Err(_) => {
                    self.parenthesized_query();
                }
                Ok(()) => {}
            }
            self.table_alias();
            SUBQUERY_SOURCE
        } else if !lateral && self.at_keyword("UNNEST") {
            self.bump_keyword();
            self.unnest_arguments();
            self.table_alias();
            self.with_offset();
            UNNEST_SOURCE
        } else if !lateral && self.at_keyword("GROUP") && self.keyword_at(1, "ROWS") {
            self.bump_keyword();
            self.bump_keyword();
            self.table_alias();
            GROUP_ROWS_SOURCE
        } else if matches!(self.current(), STRING) {
            // GoogleSQL's table named by a string, as in `FROM 'a.csv'`.
            self.unsupported_tokens(1, "avenger-sql names tables with names, not strings");
            self.table_alias();
            TABLE_SOURCE
        } else {
            self.record_name(NameRole::Table);
            if !self.table_path() {
                // A `LATERAL` without its source stays in the tree as an error.
                match lateral {
                    true => {
                        marker.complete(self, ERROR);
                    }
                    false => marker.abandon(self),
                }
                self.error_recover_source();
                return None;
            }
            if self.current() == L_PAREN {
                self.table_arguments();
                self.table_alias();
                TVF_SOURCE
            } else {
                self.table_alias();
                self.with_offset();
                self.locking();
                if self.keyword_at(0, "FOR") && self.keyword_at(1, "SYSTEM_TIME") {
                    let range = self.range();
                    self.error(
                        DiagnosticCode::Unsupported,
                        range,
                        "avenger-sql reads no FOR SYSTEM_TIME AS OF",
                    );
                    self.skip_until(|p| p.at_sync() || p.at_join() || p.current() == COMMA);
                }
                TABLE_SOURCE
            }
        };
        let item = marker.complete(self, kind);
        Some(self.pivot_or_unpivot(item))
    }

    /// GoogleSQL's locking clause, `FOR UPDATE`, which avenger-sql reports and skips.
    fn locking(&mut self) {
        if !(self.keyword_at(0, "FOR") && self.keyword_at(1, "UPDATE")) {
            return;
        }
        self.unsupported_tokens(
            2,
            "avenger-sql reads tables without locking them, so no FOR UPDATE",
        );
    }

    /// Reports that no source is at the current token, and skips it when it is not a token
    /// that ends a skip.
    fn error_recover_source(&mut self) {
        if self.at_sync() || self.current() == COMMA {
            return;
        }
        let marker = self.start();
        self.skip_balanced();
        marker.complete(self, ERROR);
    }

    /// `(join)`, a join in parentheses, which holds a join and no commas.
    fn parenthesized_join(&mut self) {
        self.parens(|p| {
            if let Some(mut item) = p.source() {
                let mut joined = false;
                while p.at_join() {
                    let marker = item.precede(p);
                    p.join_op();
                    p.source();
                    p.join_condition();
                    item = marker.complete(p, JOIN);
                    joined = true;
                }
                if !joined {
                    p.error_expected("a JOIN").help(
                        "parentheses in FROM hold a join or a query, as in `(a JOIN b USING (k))`",
                    );
                }
            }
        });
    }

    /// `(array [[AS] alias], ... [, mode => value])` of `UNNEST`.
    fn unnest_arguments(&mut self) {
        self.parens(|p| loop {
            if p.at_ident() && p.nth(1) == FAT_ARROW {
                let marker = p.start();
                p.name_ref(NameRole::Parameter);
                p.bump();
                p.expr();
                marker.complete(p, NAMED_ARG);
                break;
            }
            p.aliased_expr();
            if !p.eat(COMMA) || p.at_list_close() {
                break;
            }
        });
    }

    /// `[WITH OFFSET [[AS] alias]]`
    fn with_offset(&mut self) {
        if !self.at_keywords(&["WITH", "OFFSET"]) {
            return;
        }
        let marker = self.start();
        self.eat_keywords(&["WITH", "OFFSET"]);
        self.alias(NameRole::Alias);
        marker.complete(self, WITH_OFFSET);
    }

    /// Whether `MEASURES` starts the clause after a trailing comma of `MATCH_RECOGNIZE`'s `ORDER BY`,
    /// and isn't a key named `measures`, which the clause would follow. A key goes on with an
    /// operator, as `measures + 1`, so a measure that starts with a unary `+` or `-` after a
    /// trailing comma reads as a key.
    fn at_measures(&self) -> bool {
        if self.at_pattern_clause() {
            return true;
        }
        let continues_key = matches!(self.nth(1), COMMA | DOT | L_BRACK | L_PAREN)
            || self.infix_at(1)
            || ["ASC", "DESC", "NULLS", "MEASURES"]
                .iter()
                .any(|keyword| self.keyword_at(1, keyword));
        self.keyword_at(0, "MEASURES") && !continues_key
    }

    fn at_live_rows(&self) -> bool {
        ["ALL", "ROWS", "PER", "MATCH"]
            .iter()
            .enumerate()
            .all(|(i, word)| self.keyword_at(i, word))
    }

    /// Whether `AFTER MATCH`, or `PATTERN (...)` and `DEFINE`, start the clause after a trailing
    /// comma of `MEASURES`, and aren't a measure that reads a column or calls a function of the
    /// name.
    fn at_pattern_clause(&self) -> bool {
        if self.at_live_rows() || (self.keyword_at(0, "AFTER") && self.keyword_at(1, "MATCH")) {
            return true;
        }
        if !self.keyword_at(0, "PATTERN") || self.nth(1) != L_PAREN {
            return false;
        }
        let mut depth = 0;
        let mut n = 1;
        loop {
            match self.nth(n) {
                L_PAREN => depth += 1,
                R_PAREN => {
                    depth -= 1;
                    if depth == 0 {
                        return self.keyword_at(n + 1, "DEFINE");
                    }
                }
                EOF => return false,
                _ => {}
            }
            n += 1;
        }
    }

    /// `item` and the `PIVOT` or `UNPIVOT` after it, when it has one.
    fn pivot_or_unpivot(&mut self, item: CompletedMarker) -> CompletedMarker {
        let kind = if self.pivot_ahead() {
            let marker = item.precede(self);
            self.pivot();
            (marker, PIVOT_SOURCE)
        } else if self.unpivot_ahead() {
            let marker = item.precede(self);
            self.unpivot();
            (marker, UNPIVOT_SOURCE)
        } else {
            return item;
        };
        kind.0.complete(self, kind.1)
    }

    /// A table name, whose first part can hold single dashes, as in `my-project.dataset.table`,
    /// when no space separates the dashes from the words, and whether there is one. As in
    /// GoogleSQL, a part after a dash is a name that isn't reserved, or a number, and
    /// `my-project-2.dataset` holds the float `2.`.
    pub(super) fn table_path(&mut self) -> bool {
        if !self.at_ident() {
            return self.path(NameRole::Table).is_some();
        }
        let path = self.start();
        let first = self.start();
        let quoted = self.current() == QUOTED_IDENT;
        self.bump();
        let mut reserved = false;
        if !quoted {
            while self.current() == MINUS && self.touches_previous() && self.adjacent(0) {
                let next_kind = self.nth(1);
                let next_text = self.nth_text(1);
                let ok = match next_kind {
                    WORD => !super::is_reserved(next_text),
                    INTEGER => true,
                    FLOAT => {
                        next_text.ends_with('.')
                            && next_text[..next_text.len() - 1]
                                .bytes()
                                .all(|b| b.is_ascii_digit())
                    }
                    _ => false,
                };
                if !ok {
                    reserved = next_kind == WORD;
                    break;
                }
                self.bump();
                self.bump();
                if next_kind == FLOAT {
                    // `2.` ends the first part, and the word after it starts the second.
                    first.complete(self, NAME_REF);
                    if self.current() == WORD && self.touches_previous() {
                        let second = self.start();
                        self.bump();
                        second.complete(self, NAME_REF);
                    }
                    self.path_rest(path, 2);
                    return true;
                }
            }
        }
        first.complete(self, NAME_REF);
        // As GoogleSQL does, a reserved word after a dash is an error at the word.
        if reserved {
            let word = self.nth_text(1);
            let range = self.nth_range(1);
            self.error(
                DiagnosticCode::ReservedName,
                range,
                format!("`{word}` is reserved, so it can't follow a dash in a table name"),
            )
            .help("quote the table name in backticks");
            let error = self.start();
            self.bump();
            self.bump();
            error.complete(self, ERROR);
        }
        self.path_rest(path, 1);
        true
    }

    /// Whether the current tokens start `COLUMN(...)` or `COLUMNS(...)`.
    pub(super) fn at_column_selector(&self) -> bool {
        (self.keyword_at(0, "COLUMN") || self.keyword_at(0, "COLUMNS")) && self.nth(1) == L_PAREN
    }

    /// A column of a pipe `SET`, `DROP` or `RENAME`, which names it alone. As GoogleSQL does, a
    /// path is an error at its start, and its fields go in an `ERROR` node.
    fn column_name(&mut self, operator: &str) {
        let start = self.range();
        self.name_ref(NameRole::Column);
        if self.current() != DOT {
            return;
        }
        let error = self.start();
        while self.current() == DOT {
            self.bump();
            if matches!(self.current(), WORD | QUOTED_IDENT) {
                self.bump();
            }
        }
        error.complete(self, ERROR);
        let range = start.cover(self.previous_range());
        self.error(
            DiagnosticCode::Unsupported,
            range,
            format!("a pipe {operator} names a column alone, not a path"),
        );
    }

    /// The alias of a source. Without `AS`, `PIVOT` and `UNPIVOT` start operators, not aliases.
    fn table_alias(&mut self) {
        if self.pivot_ahead() || self.unpivot_ahead() {
            return;
        }
        self.alias(NameRole::Alias);
    }

    /// `MATCH_RECOGNIZE ([PARTITION BY ...] ORDER BY ... MEASURES ... [AFTER MATCH SKIP ...]
    /// PATTERN (...) DEFINE ... [OPTIONS (...)]) [[AS] alias]`, in GoogleSQL's fixed order of
    /// clauses, without trailing commas.
    fn match_recognize(&mut self) {
        let marker = self.start();
        self.bump_keyword();
        self.parens(|p| {
            if p.at_keyword("PARTITION") {
                let partition = p.start();
                p.bump_keyword();
                p.expect_keyword("BY");
                p.comma_list_until(Self::expr, |p| p.keyword_at(0, "ORDER") || p.at_measures());
                partition.complete(p, PARTITION_BY);
            }
            if p.at_keyword("ORDER") {
                p.order_by(Self::at_measures);
            }
            if p.at_keyword("MEASURES") {
                let measures = p.start();
                p.bump_keyword();
                p.comma_list_until(
                    |p| {
                        let measure = p.start();
                        p.expr();
                        p.expect_keyword("AS");
                        p.name(NameRole::Alias);
                        measure.complete(p, MEASURE);
                    },
                    Self::at_pattern_clause,
                );
                measures.complete(p, MEASURES);
            } else if !p.at_live_rows() {
                p.error_expected("`MEASURES` or `ALL ROWS PER MATCH`");
            }
            if p.at_keyword("ALL") {
                let live = p.start();
                p.bump_keyword();
                p.expect_keyword("ROWS");
                p.expect_keyword("PER");
                p.expect_keyword("MATCH");
                live.complete(p, ALL_ROWS_PER_MATCH);
            }
            if p.at_keyword("AFTER") {
                let skip = p.start();
                p.bump_keyword();
                p.expect_keyword("MATCH");
                p.expect_keyword("SKIP");
                if p.eat_keyword("PAST") {
                    p.expect_keyword("LAST");
                    p.expect_keyword("ROW");
                } else if p.eat_keyword("TO") {
                    p.expect_keyword("NEXT");
                    p.expect_keyword("ROW");
                } else {
                    p.error_expected("`PAST` or `TO`");
                }
                skip.complete(p, AFTER_MATCH_SKIP);
            }
            let pattern = p.start();
            if p.expect_keyword("PATTERN") {
                p.parens(|q| {
                    q.pattern_alternation();
                });
            }
            pattern.complete(p, ROW_PATTERN);
            let define = p.start();
            if p.expect_keyword("DEFINE") {
                p.comma_list(|p| {
                    let definition = p.start();
                    p.name(NameRole::PatternVariable);
                    p.expect_keyword("AS");
                    p.expr();
                    definition.complete(p, PATTERN_DEFINITION);
                });
            }
            define.complete(p, DEFINE);
            p.options();
        });
        // As in GoogleSQL, a `PIVOT` after the clause is its alias.
        self.alias(NameRole::Alias);
        marker.complete(self, MATCH_RECOGNIZE_CLAUSE);
    }

    /// Alternatives of a pattern, separated by `|` or `||`, each of which can be empty.
    fn pattern_alternation(&mut self) {
        let marker = self.start();
        self.pattern_sequence();
        while matches!(self.current(), BIT_OR | CONCAT) {
            self.bump();
            self.pattern_sequence();
        }
        marker.complete(self, PATTERN_ALTERNATION);
    }

    /// The terms of a concatenation of a pattern: variables, groups and anchors.
    fn pattern_sequence(&mut self) {
        let marker = self.start();
        loop {
            let term = self.start();
            let kind = match self.current() {
                CARET | DOLLAR => {
                    self.bump();
                    PATTERN_ANCHOR
                }
                L_PAREN => {
                    if !self.enter() {
                        term.abandon(self);
                        break;
                    }
                    let opened = self.open_paren();
                    self.pattern_alternation();
                    self.close_paren(opened);
                    self.leave();
                    self.quantifier();
                    PATTERN_GROUP
                }
                _ if self.at_ident() => {
                    self.name_ref(NameRole::PatternVariable);
                    self.quantifier();
                    PATTERN_VARIABLE
                }
                _ => {
                    term.abandon(self);
                    break;
                }
            };
            term.complete(self, kind);
        }
        marker.complete(self, PATTERN_SEQUENCE);
    }

    /// `?`, `*`, `+`, `{n}`, `{n,}`, `{n,m}`, `{,m}` or `{,}`, reluctant with a trailing `?`
    /// but for `{n}`. A bound is an integer or a query parameter.
    fn quantifier(&mut self) {
        let bound = |p: &Self| matches!(p.current(), INTEGER | PARAM | POSITIONAL);
        let marker = self.start();
        let mut exact = false;
        match self.current() {
            POSITIONAL | PLUS => {
                self.bump();
            }
            // GoogleSQL reads `**` as one token, which no pattern takes.
            STAR if self.nth(1) == STAR && self.adjacent(0) => {
                marker.abandon(self);
                return;
            }
            STAR => {
                self.bump();
            }
            L_BRACE => {
                self.bump();
                let min = bound(self);
                if min {
                    let node = self.start();
                    self.primary();
                    node.complete(self, QUANTIFIER_MIN);
                }
                if self.eat(COMMA) {
                    if bound(self) {
                        let node = self.start();
                        self.primary();
                        node.complete(self, QUANTIFIER_MAX);
                    }
                } else if min {
                    exact = true;
                } else {
                    self.error_expected("`,`");
                }
                self.expect(R_BRACE, "`}`");
            }
            _ => {
                marker.abandon(self);
                return;
            }
        }
        if !exact && self.current() == POSITIONAL {
            self.bump();
        }
        marker.complete(self, QUANTIFIER);
    }

    fn pivot_ahead(&self) -> bool {
        self.at_keyword("PIVOT") && self.nth(1) == L_PAREN
    }

    fn unpivot_ahead(&self) -> bool {
        self.at_keyword("UNPIVOT")
            && (self.nth(1) == L_PAREN
                || self.keyword_at(1, "INCLUDE")
                || self.keyword_at(1, "EXCLUDE"))
    }

    /// `|> operator`
    fn pipe_operator(&mut self) {
        let marker = self.start();
        self.bump();
        self.record(Expected::PipeOperator);
        self.record(Expected::Words(PIPE_OPERATORS));
        let word = match self.current() {
            WORD => self.nth_text(0).to_ascii_uppercase(),
            _ => String::new(),
        };
        let kind = self.operator(&word);
        match kind {
            Some(kind) => {
                marker.complete(self, kind);
            }
            None => {
                marker.complete(self, ERROR);
            }
        }
        if !self.at_operator_end() {
            self.error_expected("`|>`, `;` or the end of the query");
            self.skip_until(|p| p.at_sync());
        }
    }

    /// The operator after `|>`, and the kind of its node.
    fn operator(&mut self, word: &str) -> Option<SyntaxKind> {
        let kind = match word {
            "SELECT" => {
                self.pipe_select_body();
                PIPE_SELECT
            }
            "EXTEND" => {
                self.bump_keyword();
                self.comma_list_until(
                    |p| {
                        if p.current() == STAR && p.nth(1) != STAR {
                            let range = p.range();
                            p.error(
                                DiagnosticCode::Expected,
                                range,
                                "a pipe EXTEND adds columns, so it takes no `*`",
                            );
                        }
                        p.select_item();
                    },
                    |p| p.at_operator_end() || p.at_keyword("WINDOW"),
                );
                self.window_clause();
                PIPE_EXTEND
            }
            "SET" => {
                self.bump_keyword();
                self.comma_list_until(
                    |p| {
                        let marker = p.start();
                        if p.at_column_selector() {
                            p.column_alias();
                        } else {
                            p.name_ref(NameRole::Column);
                        }
                        if p.current() == DOT {
                            let path = p.start();
                            while p.eat(DOT) {
                                p.name_ref(NameRole::Field);
                            }
                            path.complete(p, FIELD_PATH);
                        }
                        p.expect(EQ, "`=`");
                        p.expr();
                        marker.complete(p, ASSIGNMENT);
                    },
                    Self::at_operator_end,
                );
                PIPE_SET
            }
            "DROP" => {
                self.bump_keyword();
                self.comma_list_until(
                    |p| match p.current() == STAR && p.nth(1) == STAR {
                        // GoogleSQL's `DROP **s`, of a struct's fields.
                        true => {
                            p.primary();
                        }
                        false if p.at_column_selector() => p.column_alias(),
                        false => p.column_name("DROP"),
                    },
                    Self::at_operator_end,
                );
                PIPE_DROP
            }
            "RENAME" => {
                self.bump_keyword();
                self.comma_list_until(
                    |p| {
                        let marker = p.start();
                        if p.at_column_selector() {
                            p.column_alias();
                        } else {
                            p.column_name("RENAME");
                        }
                        p.eat_keyword("AS");
                        if p.at_column_selector() {
                            p.column_alias();
                        } else {
                            p.name(NameRole::Alias);
                        }
                        marker.complete(p, RENAME_ITEM);
                    },
                    Self::at_operator_end,
                );
                PIPE_RENAME
            }
            "AS" => {
                self.bump_keyword();
                self.name(NameRole::Alias);
                PIPE_AS
            }
            "WHERE" => {
                self.bump_keyword();
                self.expr();
                PIPE_WHERE
            }
            "AGGREGATE" => {
                self.aggregate();
                PIPE_AGGREGATE
            }
            "DISTINCT" => {
                self.bump_keyword();
                PIPE_DISTINCT
            }
            "ORDER" => {
                self.order_by(Self::at_operator_end);
                PIPE_ORDER_BY
            }
            "LIMIT" => {
                self.bump_keyword();
                if self.keyword_at(0, "ALL") {
                    self.unsupported_tokens(
                        1,
                        "avenger-sql's LIMIT takes a count; without one, leave the LIMIT out",
                    );
                } else {
                    self.expr();
                }
                if self.at_keyword("OFFSET") {
                    let marker = self.start();
                    self.bump_keyword();
                    self.expr();
                    marker.complete(self, LIMIT_OFFSET);
                }
                PIPE_LIMIT
            }
            "UNION" | "INTERSECT" | "EXCEPT" => {
                self.set_operation(false);
                PIPE_SET_OPERATION
            }
            "INNER" | "LEFT" | "FULL" | "OUTER"
                if !(self.keyword_at(1, "JOIN")
                    || self.keyword_at(1, "HASH")
                    || self.keyword_at(1, "LOOKUP")
                    || self.keyword_at(1, "OUTER") && self.keyword_at(2, "JOIN")) =>
            {
                self.set_op_mode();
                self.set_operation(true);
                PIPE_SET_OPERATION
            }
            "RECURSIVE" => {
                self.recursive_union();
                PIPE_RECURSIVE_UNION
            }
            "CASE" => {
                self.pipe_case();
                PIPE_CASE
            }
            "MATCH" => {
                self.pipe_match();
                PIPE_MATCH
            }
            "IF" => {
                self.pipe_if();
                PIPE_IF
            }
            "ELSEIF" | "ELSE" => {
                let range = self.range();
                self.error(
                    DiagnosticCode::Expected,
                    range,
                    format!("{word} is a part of a pipe IF, without `|>` before it"),
                );
                self.skip_until(|p| p.at_sync());
                return None;
            }
            "JOIN" | "INNER" | "LEFT" | "RIGHT" | "FULL" | "CROSS" | "NATURAL" | "HASH"
            | "LOOKUP" => {
                self.join_op();
                self.source();
                self.join_condition();
                PIPE_JOIN
            }
            "CALL" => {
                self.bump_keyword();
                self.path(NameRole::Function(FunctionRole::Table));
                self.table_arguments();
                self.alias(NameRole::Alias);
                self.call_order();
                PIPE_CALL
            }
            "TABLESAMPLE" => {
                self.sample();
                PIPE_SAMPLE
            }
            "WITH" => {
                self.bump_keyword();
                self.eat_keyword("RECURSIVE");
                self.comma_list_until(
                    |p| {
                        let marker = p.start();
                        p.name(NameRole::Query);
                        p.expect_keyword("AS");
                        p.parenthesized_query();
                        p.with_depth();
                        marker.complete(p, NAMED_QUERY);
                    },
                    Self::at_operator_end,
                );
                PIPE_WITH
            }
            "PIVOT" => {
                self.pivot();
                PIPE_PIVOT
            }
            "UNPIVOT" => {
                self.unpivot();
                PIPE_UNPIVOT
            }
            "MATCH_RECOGNIZE" => {
                self.match_recognize();
                PIPE_MATCH_RECOGNIZE
            }
            "GROUP" => {
                let range = self.range();
                self.error(
                    DiagnosticCode::Expected,
                    range,
                    "GROUP BY goes in a pipe AGGREGATE",
                )
                .help("write `|> AGGREGATE COUNT(*) GROUP BY k`");
                self.skip_until(|p| p.at_sync());
                return None;
            }
            _ if UNSUPPORTED_OPERATORS.contains(&word) => {
                let range = self.range();
                let diagnostic = self.error(
                    DiagnosticCode::Unsupported,
                    range,
                    format!("avenger-sql has no pipe {word}"),
                );
                if word == "WINDOW" {
                    diagnostic.help(
                        "windows go in EXTEND, as in `|> EXTEND SUM(x) OVER (ORDER BY t) AS total`",
                    );
                }
                self.skip_until(|p| p.at_sync());
                return None;
            }
            _ => {
                self.error_expected("a pipe operator");
                self.skip_until(|p| p.at_sync());
                return None;
            }
        };
        Some(kind)
    }

    /// The items of a pipe `SELECT` or `EXTEND`.
    fn select_list(&mut self) {
        self.comma_list_until(Self::select_item, |p| {
            p.at_operator_end() || p.at_keyword("WINDOW")
        });
    }

    fn select_item(&mut self) {
        let marker = self.start();
        if (self.current() != STAR || self.nth(1) == STAR) && self.qualified_star_ahead().is_none()
        {
            self.item_expr();
            // `expression.*` of a struct.
            if self.current() == DOT && self.nth(1) == STAR {
                self.bump();
                self.wildcard_rest();
                marker.complete(self, WILDCARD);
                return;
            }
            self.output_alias();
            marker.complete(self, SELECT_ITEM);
            return;
        }
        if self.current() != STAR {
            self.path(NameRole::Table);
            self.expect(DOT, "`.`");
        }
        self.wildcard_rest();
        marker.complete(self, WILDCARD);
    }

    /// The expression of a select or aggregate item, which can end before `.*`.
    fn item_expr(&mut self) {
        let saved = self.dot_star_at.replace(self.position);
        self.expr();
        self.dot_star_at = saved;
    }

    /// The `*` of a wildcard and its `EXCEPT` and `REPLACE`.
    fn wildcard_rest(&mut self) {
        self.expect(STAR, "`*`");
        if self.at_keyword("EXCEPT") {
            let except = self.start();
            self.bump_keyword();
            self.column_list_or_selectors();
            except.complete(self, EXCEPT_LIST);
        }
        if self.at_keyword("REPLACE") && self.nth(1) == L_PAREN {
            let replace = self.start();
            self.bump_keyword();
            self.paren_list(
                |p| {
                    let item = p.start();
                    p.expr();
                    p.expect_keyword("AS");
                    if p.at_column_selector() {
                        p.column_alias();
                    } else {
                        p.name(NameRole::Alias);
                    }
                    item.complete(p, REPLACE_ITEM);
                },
                false,
            );
            replace.complete(self, REPLACE_LIST);
        }
    }

    /// The number of names before `.*` when the current tokens are `name(.name)*.*`.
    fn qualified_star_ahead(&self) -> Option<usize> {
        if !self.at_ident() {
            return None;
        }
        let mut offset = 1;
        loop {
            if self.nth(offset) != DOT {
                return None;
            }
            match self.nth(offset + 1) {
                STAR => return Some(offset.div_ceil(2)),
                WORD | QUOTED_IDENT => offset += 2,
                _ => return None,
            }
        }
    }

    /// `[WINDOW name AS window, ...]`
    fn window_clause(&mut self) {
        if !self.at_keyword("WINDOW") {
            return;
        }
        let marker = self.start();
        self.bump_keyword();
        self.comma_list_until(
            |p| {
                let window = p.start();
                p.name(NameRole::Window);
                p.expect_keyword("AS");
                p.window_ref();
                window.complete(p, NAMED_WINDOW);
            },
            Self::at_operator_end,
        );
        marker.complete(self, WINDOW_CLAUSE);
    }

    /// `AGGREGATE [items] [GROUP [AND ORDER] BY items]`, where either list can be empty.
    fn aggregate(&mut self) {
        self.bump_keyword();
        // The items are optional, so an expression can start here even where the operator ends.
        self.record_expression(0);
        let at_group = |p: &Self| p.at_keyword("GROUP") || p.at_operator_end();
        if !at_group(self) {
            self.comma_list_until(
                |p| {
                    let marker = p.start();
                    p.item_expr();
                    // `expression.*` of an aggregate's struct, which takes no alias or order.
                    if p.current() == DOT && p.nth(1) == STAR {
                        let wildcard = p.start();
                        p.bump();
                        p.wildcard_rest();
                        wildcard.complete(p, WILDCARD);
                        marker.complete(p, AGGREGATE_ITEM);
                        return;
                    }
                    p.output_alias();
                    p.order_suffix(false);
                    marker.complete(p, AGGREGATE_ITEM);
                },
                at_group,
            );
        }
        if self.at_keyword("GROUP") {
            let marker = self.start();
            self.bump_keyword();
            if self.at_keywords(&["AND", "ORDER"]) {
                self.bump_keyword();
                self.bump_keyword();
            }
            self.expect_keyword("BY");
            self.comma_list_until(Self::grouping_item, Self::at_operator_end);
            marker.complete(self, GROUP_BY);
        }
    }

    /// An item of the `GROUP BY` of a pipe `AGGREGATE`: `()`, `ROLLUP`, `CUBE`, `GROUPING SETS`,
    /// or an expression with an alias and an order suffix.
    fn grouping_item(&mut self) {
        if self.grouping_base() {
            return;
        }
        if self.at_keywords(&["GROUPING", "SETS"]) {
            let marker = self.start();
            self.eat_keywords(&["GROUPING", "SETS"]);
            self.paren_list(
                |p| {
                    if !p.grouping_base() {
                        p.expr();
                    }
                },
                false,
            );
            marker.complete(self, GROUPING_SETS);
            return;
        }
        let marker = self.start();
        self.expr();
        self.output_alias();
        self.order_suffix(true);
        marker.complete(self, GROUP_ITEM);
    }

    /// `()`, `ROLLUP (exprs)` or `CUBE (exprs)`, when one is at the current token.
    fn grouping_base(&mut self) -> bool {
        if self.current() == L_PAREN && self.nth(1) == R_PAREN {
            let marker = self.start();
            self.bump();
            self.bump();
            marker.complete(self, GROUPING_EMPTY);
            return true;
        }
        let rollup = self.at_keyword("ROLLUP");
        if !rollup && !self.at_keyword("CUBE") {
            return false;
        }
        let marker = self.start();
        self.bump_keyword();
        self.paren_list(Self::expr, false);
        marker.complete(self, if rollup { ROLLUP } else { CUBE });
        true
    }

    /// `{ASC | DESC} [NULLS {FIRST | LAST}]` after an item of a pipe `AGGREGATE`. A group item
    /// can also take `NULLS {FIRST | LAST}` alone, when `nulls_alone`.
    fn order_suffix(&mut self, nulls_alone: bool) {
        let direction = self.at_keyword("ASC") || self.at_keyword("DESC");
        if !(direction || nulls_alone && self.at_keyword("NULLS")) {
            return;
        }
        let marker = self.start();
        if direction {
            self.bump_keyword();
        }
        self.nulls();
        marker.complete(self, ORDER_SUFFIX);
    }

    /// `INNER`, `OUTER`, or `{FULL | LEFT} [OUTER]`, the mode of a set operation, when one is at
    /// the current word.
    fn set_op_mode(&mut self) -> bool {
        let word = match self.current() {
            WORD => self.nth_text(0).to_ascii_uppercase(),
            _ => return false,
        };
        if !matches!(word.as_str(), "INNER" | "LEFT" | "FULL" | "OUTER") {
            return false;
        }
        let mode = self.start();
        self.bump_keyword();
        if word != "INNER" && word != "OUTER" {
            self.eat_keyword("OUTER");
        }
        mode.complete(self, SET_OP_MODE);
        true
    }

    /// `set_operator [BY NAME | CORRESPONDING] (query), ...`, after the mode.
    fn set_operation(&mut self, mode: bool) {
        self.set_operator(mode);
        self.comma_list_until(Self::parenthesized_query, Self::at_operator_end);
    }

    /// `RECURSIVE [mode] set_operator [BY NAME | CORRESPONDING] [WITH DEPTH ...]
    /// {(query) | (subpipeline)} [AS alias]`. As in GoogleSQL, the operator takes one term, so a
    /// comma after it is an error of the operator's end. After an error before the term, the
    /// rest of the operator is skipped, since its errors would follow from the first.
    fn recursive_union(&mut self) {
        self.bump_keyword();
        let mode = self.set_op_mode();
        let operator = ["UNION", "INTERSECT", "EXCEPT"]
            .iter()
            .any(|word| self.keyword_at(0, word));
        if !operator {
            self.error_expected("`UNION`, `INTERSECT` or `EXCEPT`");
            self.skip_until(|p| p.at_sync());
            return;
        }
        self.set_operator(mode);
        let depth = self.with_depth();
        if depth && self.current() != L_PAREN {
            self.error_expected("`(`");
        }
        if !depth || self.current() != L_PAREN {
            self.skip_until(|p| p.at_sync());
            return;
        }
        if matches!(self.nth(1), PIPE | R_PAREN) {
            self.subpipeline();
        } else {
            self.parenthesized_query();
        }
        // As in GoogleSQL, the alias takes `AS`, an error at a name without one.
        if !self.at_keyword("AS") && self.at_ident() {
            let range = self.range();
            self.error(
                DiagnosticCode::Expected,
                range,
                "the alias of a RECURSIVE UNION takes AS before it",
            )
            .fix(
                "Write AS before the alias",
                vec![TextEdit {
                    range: rowan::TextRange::empty(range.start()),
                    replacement: "AS ".to_string(),
                }],
            );
        }
        self.alias(NameRole::Alias);
    }

    fn pipe_case(&mut self) {
        self.bump_keyword();
        let boundary = |p: &Self| {
            p.at_sync() || p.at_keyword("WHEN") || p.at_keyword("ELSE") || p.at_keyword("END")
        };
        if !self.at_keyword("WHEN") {
            self.error_expected("`WHEN`");
            self.skip_until(boundary);
        }
        while self.at_keyword("WHEN") {
            let marker = self.start();
            self.bump_keyword();
            if !self.if_case() {
                self.skip_until(boundary);
            }
            marker.complete(self, PIPE_WHEN);
        }
        if self.at_keyword("ELSE") {
            let marker = self.start();
            self.bump_keyword();
            if !self.if_branch() {
                self.skip_until(boundary);
            }
            marker.complete(self, IF_ELSE);
        }
        if self.at_sync()
            && self
                .diagnostics
                .last()
                .is_some_and(|d| d.range.start() == self.range().start())
        {
            return;
        }
        if !self.expect_keyword("END") {
            self.skip_until(|p| p.at_sync() || p.at_keyword("END"));
            if self.at_keyword("END") {
                self.bump_keyword();
            }
        }
    }

    fn pipe_match(&mut self) {
        let boundary = |p: &Self| {
            p.at_keyword("WHEN") || p.at_keyword("ELSE") || p.at_keyword("END") || p.at_sync()
        };
        self.bump_keyword();
        self.expr();
        if !self.at_keyword("WHEN") {
            self.error_expected("`WHEN`");
            self.skip_until(boundary);
        }
        while self.at_keyword("WHEN") {
            let marker = self.start();
            self.bump_keyword();
            if self.pattern().is_none() {
                self.skip_until(boundary);
                marker.complete(self, PIPE_MATCH_ARM);
                continue;
            }
            self.match_guard();
            if !(self.expect_keyword("THEN") && self.if_branch()) {
                self.skip_until(boundary);
            }
            marker.complete(self, PIPE_MATCH_ARM);
        }
        if self.at_keyword("ELSE") {
            let marker = self.start();
            self.bump_keyword();
            if !self.if_branch() {
                self.skip_until(boundary);
            }
            marker.complete(self, IF_ELSE);
        }
        if self.at_sync()
            && self
                .diagnostics
                .last()
                .is_some_and(|d| d.range.start() == self.range().start())
        {
            return;
        }
        if !self.expect_keyword("END") {
            self.skip_until(|p| p.at_sync() || p.at_keyword("END"));
            if self.at_keyword("END") {
                self.bump_keyword();
            }
        }
    }

    /// `IF condition THEN (subpipeline) [ELSEIF condition THEN (subpipeline)]...
    /// [ELSE (subpipeline)]`. Skip the rest of a malformed operator to avoid cascading errors.
    fn pipe_if(&mut self) {
        self.bump_keyword();
        if !self.if_case() {
            self.skip_until(|p| p.at_sync());
            return;
        }
        while self.at_keyword("ELSEIF") {
            let marker = self.start();
            self.bump_keyword();
            let read = self.if_case();
            marker.complete(self, IF_ELSE_IF);
            if !read {
                self.skip_until(|p| p.at_sync());
                return;
            }
        }
        if !self.at_keyword("ELSE") {
            return;
        }
        if self.keyword_at(1, "IF") {
            let range = self.range().cover(self.nth_range(1));
            self.error(
                DiagnosticCode::Expected,
                range,
                "a pipe IF takes ELSEIF, not ELSE IF",
            )
            .fix(
                "Write ELSEIF",
                vec![TextEdit {
                    range,
                    replacement: "ELSEIF".to_string(),
                }],
            );
            self.skip_until(|p| p.at_sync());
            return;
        }
        let marker = self.start();
        self.bump_keyword();
        let read = self.if_branch();
        marker.complete(self, IF_ELSE);
        if !read {
            self.skip_until(|p| p.at_sync());
        }
    }

    /// `condition THEN (subpipeline)`, after `WHEN`, `IF` or `ELSEIF`, and whether it has no error.
    fn if_case(&mut self) -> bool {
        if self.expr().is_none() {
            return false;
        }
        self.expect_keyword("THEN") && self.if_branch()
    }

    /// `(subpipeline)`, a branch of a pipe IF or CASE, and whether it has no error. As in GoogleSQL, a
    /// query in the parentheses is an error at its first token.
    fn if_branch(&mut self) -> bool {
        if self.current() != L_PAREN {
            self.error_expected("`(`");
            return false;
        }
        if !matches!(self.nth(1), PIPE | R_PAREN) {
            let range = self.nth_range(1);
            self.error(
                DiagnosticCode::Expected,
                range,
                "a branch of a pipe IF or CASE is a subpipeline, which starts with `|>`",
            )
            .help("write `(|> WHERE x > 0)`; a branch reads the rows of the pipeline's input");
            return false;
        }
        self.subpipeline();
        true
    }

    /// `(|> operator ...)`, the pipe operators of a recursive term on the rows of its last run,
    /// or of a branch of a pipe IF or CASE on the rows of its input.
    fn subpipeline(&mut self) {
        let marker = self.start();
        if self.enter() {
            self.parens(|p| {
                while p.at(PIPE) {
                    p.pipe_operator();
                }
            });
            self.leave();
        }
        marker.complete(self, SUBPIPELINE);
    }

    /// `[WITH DEPTH [AS alias] [MAX bound | BETWEEN bound AND bound]]`, after the modifiers of a
    /// recursive union or after a named query, and whether it has no error. As in GoogleSQL, the
    /// alias takes `AS`.
    fn with_depth(&mut self) -> bool {
        if !self.at_keyword("WITH") {
            return true;
        }
        let marker = self.start();
        self.bump_keyword();
        let mut read = self.expect_keyword("DEPTH");
        if read && self.at_keyword("AS") {
            self.alias(NameRole::Alias);
        }
        if read && self.at_keyword("MAX") {
            let max = self.start();
            self.bump_keyword();
            read = self.depth_bound();
            max.complete(self, DEPTH_MAX);
        } else if read && self.at_keyword("BETWEEN") {
            let between = self.start();
            self.bump_keyword();
            read = self.depth_bound() && self.expect_keyword("AND") && self.depth_bound();
            between.complete(self, DEPTH_BETWEEN);
        }
        marker.complete(self, WITH_DEPTH);
        read
    }

    /// A bound of `WITH DEPTH`, when one is at the current token: an integer, a query parameter,
    /// or `UNBOUNDED`, as in GoogleSQL, or the name of a variable, which a widget sets, beyond
    /// GoogleSQL. A name is not a call, since the term's parenthesis can follow it.
    fn depth_bound(&mut self) -> bool {
        let marker = self.start();
        if matches!(self.current(), INTEGER | PARAM | POSITIONAL) {
            self.primary();
        } else if self.eat_keyword("UNBOUNDED") {
        } else if matches!(self.current(), WORD | QUOTED_IDENT) && !is_reserved(self.nth_text(0)) {
            if let Some((path, _)) = self.path(NameRole::Column) {
                path.precede(self).complete(self, PATH_EXPR);
            }
        } else {
            marker.abandon(self);
            self.error_expected("an integer, a query parameter, a variable or `UNBOUNDED`");
            return false;
        }
        marker.complete(self, DEPTH_BOUND);
        true
    }

    /// `set_operator {ALL | DISTINCT} [BY NAME | CORRESPONDING]`, after the mode.
    fn set_operator(&mut self, mode: bool) {
        let operator = self.nth_text(0).to_ascii_uppercase();
        if !matches!(operator.as_str(), "UNION" | "INTERSECT" | "EXCEPT") {
            self.error_expected("`UNION`, `INTERSECT` or `EXCEPT`");
        } else {
            self.bump_keyword();
        }
        // A mode goes with `BY NAME` or `CORRESPONDING`, so after one the parser expects them
        // with `ALL` or `DISTINCT`.
        let (all, distinct) = match mode {
            true => {
                for phrase in [
                    &["ALL", "BY", "NAME"][..],
                    &["ALL", "CORRESPONDING"],
                    &["DISTINCT", "BY", "NAME"],
                    &["DISTINCT", "CORRESPONDING"],
                ] {
                    self.record(Expected::Phrase(phrase));
                }
                (self.keyword_at(0, "ALL"), self.keyword_at(0, "DISTINCT"))
            }
            false => (self.at_keyword("ALL"), self.at_keyword("DISTINCT")),
        };
        if all || distinct {
            self.bump_keyword();
        } else {
            self.error_expected("`ALL` or `DISTINCT`").help(format!(
                "GoogleSQL writes `{operator} ALL` or `{operator} DISTINCT`"
            ));
        }
        // As GoogleSQL does, `STRICT BY NAME` is an error at `STRICT`.
        if self.keyword_at(0, "STRICT") && self.keyword_at(1, "BY") && self.keyword_at(2, "NAME") {
            let range = self.range();
            self.error(
                DiagnosticCode::Expected,
                range,
                "STRICT takes CORRESPONDING, not BY NAME",
            )
            .help("write `STRICT CORRESPONDING` or `BY NAME`");
            let error = self.start();
            self.bump_keyword();
            error.complete(self, ERROR);
        }
        if self.at_keywords(&["BY", "NAME"]) {
            let marker = self.start();
            self.eat_keywords(&["BY", "NAME"]);
            if self.eat_keyword("ON") {
                self.name_list(NameRole::Column);
            }
            marker.complete(self, BY_NAME);
        } else if self.at_keyword("STRICT") || self.at_keyword("CORRESPONDING") {
            let marker = self.start();
            self.eat_keyword("STRICT");
            self.expect_keyword("CORRESPONDING");
            if self.eat_keyword("BY") {
                self.name_list(NameRole::Column);
            }
            marker.complete(self, CORRESPONDING);
        }
    }

    /// `TABLESAMPLE method (size {ROWS | PERCENT} [PARTITION BY exprs]) [REPEATABLE (seed)]
    /// [WITH WEIGHT [[AS] alias] [REPEATABLE (seed)]]`
    fn sample(&mut self) {
        let marker = self.start();
        self.bump_keyword();
        self.record(Expected::Words(SAMPLE_METHODS));
        self.name_ref(NameRole::Other);
        self.parens(|p| {
            let size = p.start();
            p.sample_number(true);
            p.expect_keyword_of(&["ROWS", "PERCENT"]);
            if p.at_keyword("PARTITION") {
                let partition = p.start();
                p.bump_keyword();
                p.expect_keyword("BY");
                p.comma_list(Self::expr);
                partition.complete(p, PARTITION_BY);
            }
            size.complete(p, SAMPLE_SIZE);
        });
        let repeatable = self.repeatable();
        if !repeatable && self.at_keywords(&["WITH", "WEIGHT"]) {
            let weight = self.start();
            self.eat_keywords(&["WITH", "WEIGHT"]);
            if self.at_keyword("AS") || (self.at_ident() && !self.at_keyword("REPEATABLE")) {
                self.alias(NameRole::Alias);
            }
            weight.complete(self, WEIGHT);
            self.repeatable();
        }
        marker.complete(self, SAMPLE_CLAUSE);
    }

    /// `[REPEATABLE (seed)]`
    fn repeatable(&mut self) -> bool {
        if !(self.at_keyword("REPEATABLE") && self.nth(1) == L_PAREN) {
            return false;
        }
        let marker = self.start();
        self.bump_keyword();
        self.parens(|p| {
            p.sample_number(false);
        });
        marker.complete(self, REPEATABLE);
        true
    }

    /// A number of `TABLESAMPLE`: an integer, or a float when `float`, a query parameter, or a
    /// `CAST` of one of them.
    fn sample_number(&mut self, float: bool) {
        let fits = match self.current() {
            INTEGER | PARAM | POSITIONAL => true,
            FLOAT => float,
            _ => self.at_keyword("CAST") && self.nth(1) == L_PAREN,
        };
        if !fits {
            let what = match float {
                true => "a number, a query parameter, or a CAST of one",
                false => "an integer, a query parameter, or a CAST of one",
            };
            self.error_recover(what);
            return;
        }
        self.primary();
    }

    /// `PIVOT (aggregates FOR column IN (values)) [alias]`
    fn pivot(&mut self) {
        let marker = self.start();
        self.bump_keyword();
        self.parens(|p| {
            p.comma_list_until(Self::aliased_expr, |p| p.keyword_at(0, "FOR"));
            p.expect_keyword("FOR");
            // The column binds tighter than the `IN` after it.
            p.expr_at(BIT_OR_LEVEL);
            p.expect_keyword("IN");
            let values = p.start();
            p.paren_list(Self::aliased_expr, false);
            values.complete(p, PIVOT_VALUES);
        });
        self.table_alias();
        marker.complete(self, PIVOT_CLAUSE);
    }

    /// An expression and its alias.
    pub(super) fn aliased_expr(&mut self) {
        let marker = self.start();
        self.expr();
        self.alias(NameRole::Alias);
        marker.complete(self, ALIASED_EXPR);
    }

    /// `UNPIVOT [{INCLUDE | EXCLUDE} NULLS] (values FOR name IN (columns)) [alias]`
    fn unpivot(&mut self) {
        let marker = self.start();
        self.bump_keyword();
        if self.at_keyword("INCLUDE") || self.at_keyword("EXCLUDE") {
            self.bump_keyword();
            self.expect_keyword("NULLS");
        }
        self.parens(|p| {
            // The value columns and the label column are new names.
            p.path_or_paths(NameRole::Alias);
            p.expect_keyword("FOR");
            p.path(NameRole::Alias);
            p.expect_keyword("IN");
            p.paren_list(
                |p| {
                    let item = p.start();
                    if p.at_column_selector() {
                        p.column_alias();
                    } else {
                        p.path_or_paths(NameRole::Column);
                    }
                    let has_as = p.eat_keyword("AS");
                    match p.current() {
                        STRING | INTEGER => {
                            p.primary();
                        }
                        _ if has_as => {
                            let range = p.range();
                            p.error(
                                DiagnosticCode::Expected,
                                range,
                                "an UNPIVOT label is a string or an integer",
                            );
                            if !p.at_sync() && !matches!(p.current(), COMMA | R_PAREN) {
                                let error = p.start();
                                p.bump();
                                error.complete(p, ERROR);
                            }
                        }
                        _ => {}
                    }
                    item.complete(p, UNPIVOT_ITEM);
                },
                false,
            );
        });
        self.table_alias();
        marker.complete(self, UNPIVOT_CLAUSE);
    }

    /// A path, or paths in parentheses, in a `PATH_LIST` node.
    fn path_or_paths(&mut self, role: NameRole) {
        if self.unpack().is_some() {
            return;
        }
        let marker = self.start();
        if self.current() != L_PAREN {
            self.path(role);
            marker.complete(self, PATH_LIST);
            return;
        }
        self.paren_list(
            |p| {
                if p.unpack().is_none() {
                    p.path(role);
                }
            },
            false,
        );
        marker.complete(self, PATH_LIST);
    }
}
