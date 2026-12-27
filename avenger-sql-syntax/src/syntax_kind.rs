//! The kinds of the tokens and nodes of the syntax tree.
//!
//! The lexer gives every keyword and name the kind [`SyntaxKind::WORD`]. When the parser reads a
//! word as a keyword, the tree holds it with that keyword's kind, such as
//! [`SyntaxKind::SELECT_KW`], so a non-reserved keyword, such as `OFFSET`, is a keyword where it
//! acts as one and a name where it is a name.

macro_rules! syntax_kinds {
    (
        tokens: [$($(#[$token_meta:meta])* $token:ident),* $(,)?],
        reserved: [$($reserved:ident = $reserved_text:literal),* $(,)?],
        keywords: [$($keyword:ident = $text:literal),* $(,)?],
        nodes: [$($(#[$node_meta:meta])* $node:ident),* $(,)?] $(,)?
    ) => {
        /// The kind of a token or a node.
        #[allow(non_camel_case_types)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        #[repr(u16)]
        pub enum SyntaxKind {
            $($(#[$token_meta])* $token,)*
            $($reserved,)*
            $($keyword,)*
            $($(#[$node_meta])* $node,)*
            #[doc(hidden)]
            __LAST,
        }

        /// The keywords and their kinds, the reserved ones first, in the order of [`SyntaxKind`].
        const KEYWORDS: &[(&str, SyntaxKind)] = &[
            $(($reserved_text, SyntaxKind::$reserved),)*
            $(($text, SyntaxKind::$keyword),)*
        ];

        const FIRST_KEYWORD: u16 = KEYWORDS[0].1 as u16;
        const LAST_RESERVED: u16 = { let kinds = [$(SyntaxKind::$reserved),*]; kinds[kinds.len() - 1] as u16 };
        const LAST_KEYWORD: u16 = KEYWORDS[KEYWORDS.len() - 1].1 as u16;
    };
}

include!(concat!(env!("OUT_DIR"), "/kinds.rs"));

// The node kinds come from `sql.ungram`, through `node_kinds!`, which `build.rs` generates.
node_kinds! { syntax_kinds! {
    tokens: [
        /// Spaces, tabs, line ends and the other whitespace of GoogleSQL.
        WHITESPACE,
        /// `#`, `--` or `/* */`.
        COMMENT,
        /// A keyword or an unquoted name, before the parser reads it.
        WORD,
        /// A name in backticks.
        QUOTED_IDENT,
        STRING,
        BYTES,
        INTEGER,
        FLOAT,
        /// `@name`
        PARAM,
        /// `?`
        POSITIONAL,
        /// `|>`
        PIPE,
        L_PAREN,
        R_PAREN,
        L_BRACK,
        R_BRACK,
        COMMA,
        DOT,
        SEMICOLON,
        EQ,
        /// `!=`
        NEQ,
        LT,
        LT_EQ,
        GT,
        GT_EQ,
        PLUS,
        MINUS,
        STAR,
        SLASH,
        /// `||`
        CONCAT,
        /// `|`
        BIT_OR,
        AMP,
        CARET,
        TILDE,
        /// `<<`
        SHL,
        /// `=>`
        FAT_ARROW,
        THIN_ARROW,
        /// `:`, of GoogleSQL's labels and braced constructors.
        COLON,
        /// `{`
        L_BRACE,
        /// `}`
        R_BRACE,
        /// `$`, the end of a partition in a pattern of `MATCH_RECOGNIZE`.
        DOLLAR,
        /// A hint, `@{...}`, which avenger-sql reads as trivia and reports.
        HINT,
        /// A character outside the grammar, or a malformed token.
        ERROR_TOKEN,
        /// The end of the text, which the parser sees and the tree does not hold.
        EOF,
    ],
    // The reserved keywords of GoogleSQL, as in its `keywords.cc`, which are names only in
    // backticks.
    reserved: [
        ALL_KW = "ALL",
        AND_KW = "AND",
        ANY_KW = "ANY",
        ARRAY_KW = "ARRAY",
        AS_KW = "AS",
        ASC_KW = "ASC",
        ASSERT_ROWS_MODIFIED_KW = "ASSERT_ROWS_MODIFIED",
        AT_KW = "AT",
        BETWEEN_KW = "BETWEEN",
        BY_KW = "BY",
        CASE_KW = "CASE",
        CAST_KW = "CAST",
        COLLATE_KW = "COLLATE",
        CONTAINS_KW = "CONTAINS",
        CREATE_KW = "CREATE",
        CROSS_KW = "CROSS",
        CUBE_KW = "CUBE",
        CURRENT_KW = "CURRENT",
        DEFAULT_KW = "DEFAULT",
        DEFINE_KW = "DEFINE",
        DESC_KW = "DESC",
        DISTINCT_KW = "DISTINCT",
        ELSE_KW = "ELSE",
        END_KW = "END",
        ENUM_KW = "ENUM",
        ESCAPE_KW = "ESCAPE",
        EXCEPT_KW = "EXCEPT",
        EXCLUDE_KW = "EXCLUDE",
        EXISTS_KW = "EXISTS",
        EXTRACT_KW = "EXTRACT",
        FALSE_KW = "FALSE",
        FETCH_KW = "FETCH",
        FOLLOWING_KW = "FOLLOWING",
        FOR_KW = "FOR",
        FROM_KW = "FROM",
        FULL_KW = "FULL",
        GROUP_KW = "GROUP",
        GROUPING_KW = "GROUPING",
        GROUPS_KW = "GROUPS",
        HASH_KW = "HASH",
        HAVING_KW = "HAVING",
        IF_KW = "IF",
        IGNORE_KW = "IGNORE",
        IN_KW = "IN",
        INNER_KW = "INNER",
        INTERSECT_KW = "INTERSECT",
        INTERVAL_KW = "INTERVAL",
        INTO_KW = "INTO",
        IS_KW = "IS",
        JOIN_KW = "JOIN",
        LATERAL_KW = "LATERAL",
        LEFT_KW = "LEFT",
        LIKE_KW = "LIKE",
        LIMIT_KW = "LIMIT",
        LOOKUP_KW = "LOOKUP",
        MATCH_RECOGNIZE_KW = "MATCH_RECOGNIZE",
        MERGE_KW = "MERGE",
        NATURAL_KW = "NATURAL",
        NEW_KW = "NEW",
        NO_KW = "NO",
        NOT_KW = "NOT",
        NULL_KW = "NULL",
        NULLS_KW = "NULLS",
        OF_KW = "OF",
        ON_KW = "ON",
        OR_KW = "OR",
        ORDER_KW = "ORDER",
        OUTER_KW = "OUTER",
        OVER_KW = "OVER",
        PARTITION_KW = "PARTITION",
        PRECEDING_KW = "PRECEDING",
        PROTO_KW = "PROTO",
        QUALIFY_KW = "QUALIFY",
        RANGE_KW = "RANGE",
        RECURSIVE_KW = "RECURSIVE",
        RESPECT_KW = "RESPECT",
        RIGHT_KW = "RIGHT",
        ROLLUP_KW = "ROLLUP",
        ROWS_KW = "ROWS",
        SELECT_KW = "SELECT",
        SET_KW = "SET",
        SOME_KW = "SOME",
        STRUCT_KW = "STRUCT",
        TABLESAMPLE_KW = "TABLESAMPLE",
        THEN_KW = "THEN",
        TO_KW = "TO",
        TREAT_KW = "TREAT",
        TRUE_KW = "TRUE",
        UNBOUNDED_KW = "UNBOUNDED",
        UNION_KW = "UNION",
        UNNEST_KW = "UNNEST",
        USING_KW = "USING",
        WHEN_KW = "WHEN",
        WHERE_KW = "WHERE",
        WINDOW_KW = "WINDOW",
        WITH_KW = "WITH",
        WITHIN_KW = "WITHIN",
    ],
    keywords: [
        AFTER_KW = "AFTER",
        AGGREGATE_KW = "AGGREGATE",
        ALTER_KW = "ALTER",
        BEGIN_KW = "BEGIN",
        BIGDECIMAL_KW = "BIGDECIMAL",
        BIGNUMERIC_KW = "BIGNUMERIC",
        CALL_KW = "CALL",
        COLUMN_KW = "COLUMN",
        COLUMNS_KW = "COLUMNS",
        COMPONENT_KW = "COMPONENT",
        CONSTANT_KW = "CONSTANT",
        CORRESPONDING_KW = "CORRESPONDING",
        DATA_KW = "DATA",
        DATE_KW = "DATE",
        DATETIME_KW = "DATETIME",
        DECIMAL_KW = "DECIMAL",
        DECLARE_KW = "DECLARE",
        DEPTH_KW = "DEPTH",
        DROP_KW = "DROP",
        ELSEIF_KW = "ELSEIF",
        EXTEND_KW = "EXTEND",
        EXTERNAL_KW = "EXTERNAL",
        FILE_KW = "FILE",
        FILES_KW = "FILES",
        FIRST_KW = "FIRST",
        FORMAT_KW = "FORMAT",
        FUNCTION_KW = "FUNCTION",
        IMPORT_KW = "IMPORT",
        INCLUDE_KW = "INCLUDE",
        INOUT_KW = "INOUT",
        INSERT_KW = "INSERT",
        JSON_KW = "JSON",
        LANGUAGE_KW = "LANGUAGE",
        LAST_KW = "LAST",
        LOAD_KW = "LOAD",
        MARK_KW = "MARK",
        MATCH_KW = "MATCH",
        MAX_KW = "MAX",
        STREAM_KW = "STREAM",
        REDUCE_KW = "REDUCE",
        VALUES_KW = "VALUES",
        PER_KW = "PER",
        MEASURE_KW = "MEASURE",
        MEASURES_KW = "MEASURES",
        MIN_KW = "MIN",
        MODULE_KW = "MODULE",
        STYLESHEET_KW = "STYLESHEET",
        NAME_KW = "NAME",
        NEXT_KW = "NEXT",
        NUMERIC_KW = "NUMERIC",
        OFFSET_KW = "OFFSET",
        OPTIONS_KW = "OPTIONS",
        OUT_KW = "OUT",
        OVERWRITE_KW = "OVERWRITE",
        PAST_KW = "PAST",
        PATTERN_KW = "PATTERN",
        PERCENT_KW = "PERCENT",
        PIVOT_KW = "PIVOT",
        PRIVATE_KW = "PRIVATE",
        PUBLIC_KW = "PUBLIC",
        RENAME_KW = "RENAME",
        REPEATABLE_KW = "REPEATABLE",
        REPLACE_KW = "REPLACE",
        RETURNS_KW = "RETURNS",
        ROW_KW = "ROW",
        SAFE_CAST_KW = "SAFE_CAST",
        SCHEMA_KW = "SCHEMA",
        SETS_KW = "SETS",
        SKIP_KW = "SKIP",
        STRICT_KW = "STRICT",
        SYSTEM_TIME_KW = "SYSTEM_TIME",
        TABLE_KW = "TABLE",
        TEMP_KW = "TEMP",
        TEMPORARY_KW = "TEMPORARY",
        TIME_KW = "TIME",
        TIMESTAMP_KW = "TIMESTAMP",
        TOOL_KW = "TOOL",
        TYPE_KW = "TYPE",
        UNKNOWN_KW = "UNKNOWN",
        UNPIVOT_KW = "UNPIVOT",
        VALUE_KW = "VALUE",
        VIEW_KW = "VIEW",
        WEIGHT_KW = "WEIGHT",
        ZONE_KW = "ZONE",
    ],
} }

impl SyntaxKind {
    /// The keyword kind of `word`, without regard to case.
    pub fn keyword(word: &str) -> Option<SyntaxKind> {
        KEYWORDS
            .iter()
            .find(|(text, _)| text.eq_ignore_ascii_case(word))
            .map(|(_, kind)| *kind)
    }

    pub fn is_keyword(self) -> bool {
        (FIRST_KEYWORD..=LAST_KEYWORD).contains(&(self as u16))
    }

    /// A reserved keyword of GoogleSQL, which is a name only in backticks.
    pub fn is_reserved(self) -> bool {
        (FIRST_KEYWORD..=LAST_RESERVED).contains(&(self as u16))
    }

    /// Whitespace and comments, which the parser skips.
    pub fn is_trivia(self) -> bool {
        matches!(
            self,
            SyntaxKind::WHITESPACE | SyntaxKind::COMMENT | SyntaxKind::HINT
        )
    }

    fn from_raw(raw: u16) -> SyntaxKind {
        assert!(
            raw < SyntaxKind::__LAST as u16,
            "{raw} is not a syntax kind"
        );
        // SAFETY: `SyntaxKind` is `repr(u16)` and `raw` is below its last variant.
        unsafe { std::mem::transmute::<u16, SyntaxKind>(raw) }
    }
}

/// The language of avenger-sql's syntax tree, for `rowan`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SqlLanguage {}

impl rowan::Language for SqlLanguage {
    type Kind = SyntaxKind;

    fn kind_from_raw(raw: rowan::SyntaxKind) -> SyntaxKind {
        SyntaxKind::from_raw(raw.0)
    }

    fn kind_to_raw(kind: SyntaxKind) -> rowan::SyntaxKind {
        rowan::SyntaxKind(kind as u16)
    }
}

pub type SyntaxNode = rowan::SyntaxNode<SqlLanguage>;
pub type SyntaxToken = rowan::SyntaxToken<SqlLanguage>;
pub type SyntaxElement = rowan::SyntaxElement<SqlLanguage>;
