//! Hover and completion tests for closed union types, string enums, narrowing, and NEW auto-fill.

mod common;

use avenger_sql_language::{CompletionKind, Completions, Document};
use common::{at_cursor, document, find};

fn complete(text: &str) -> Completions {
    let (document, offset) = at_cursor(text);
    document.completions(offset)
}

fn labels(completions: &Completions, kind: CompletionKind) -> Vec<&str> {
    completions
        .items
        .iter()
        .filter(|item| item.kind == kind)
        .map(|item| item.label.as_str())
        .collect()
}

fn hover_at(document: &Document, needle: &str, n: usize) -> Option<String> {
    let hover = document.hover(find(document, needle, n))?;
    Some(hover.markdown)
}

#[test]
fn hover_displays_union_enum_literal_and_narrowed_types() {
    let sql = "
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;
        CREATE TYPE Align AS 'left' | 'right';
        DECLARE state Status DEFAULT NEW Idle {};
        DECLARE align Align DEFAULT 'left';
        FROM one_row |> SELECT
            state AS raw_state,
            align AS raw_align,
            CASE WHEN state IS Ready THEN state.n ELSE 0 END AS narrowed_n;
    ";
    let doc = document(sql);
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());

    // Union type alias hover shows union syntax, not internal __tag/_0/_1 storage.
    let status_hover = hover_at(&doc, "Status", 0).expect("Status hover");
    assert!(
        status_hover.contains("STRUCT<kind 'idle'> | STRUCT<kind 'ready', n INT64>"),
        "unexpected Status hover:\n{status_hover}"
    );
    assert!(!status_hover.contains("__tag"), "{status_hover}");

    // String enum type and variable hover show literal union, not plain STRING.
    let align_hover = hover_at(&doc, "Align", 0).expect("Align hover");
    assert!(
        align_hover.contains("'left' | 'right'"),
        "unexpected Align hover:\n{align_hover}"
    );
    let align_var = hover_at(&doc, "align", 1).expect("align var hover");
    assert!(
        align_var.contains("'left' | 'right'"),
        "unexpected align var hover:\n{align_var}"
    );

    // Variable hover shows union type cleanly.
    let raw_var = hover_at(&doc, "state", 1).expect("raw state hover");
    assert!(
        raw_var.contains("STRUCT<kind 'idle'> | STRUCT<kind 'ready', n INT64>"),
        "unexpected raw state hover:\n{raw_var}"
    );
    assert!(!raw_var.contains("__tag"), "{raw_var}");

    // Inside `CASE WHEN state IS Ready THEN state.n`, hovering `state` shows narrowed Ready.
    let narrowed_var = hover_at(&doc, "state", 4).expect("narrowed state hover");
    assert!(
        narrowed_var.contains("STRUCT<kind 'ready', n INT64>")
            && !narrowed_var.contains("kind 'idle'"),
        "expected narrowed Ready hover, got:\n{narrowed_var}"
    );
}

#[test]
fn dot_completions_offer_shared_fields_and_narrowed_fields_never_internal_tags() {
    let header = "
        CREATE TYPE Circle AS STRUCT<kind 'circle', id INT64, r FLOAT64>;
        CREATE TYPE Rect AS STRUCT<kind 'rect', id INT64, w FLOAT64>;
        CREATE TYPE Shape AS Circle | Rect;
        DECLARE shape Shape DEFAULT NEW Circle { id: 1, r: 2.0 };
    ";

    // Un-narrowed union offers ONLY shared fields (`kind`, `id`), never `__tag`, `_0`, `_1`, `r`, `w`.
    let c = complete(&format!("{header} FROM one_row |> SELECT shape.$0"));
    let f = labels(&c, CompletionKind::Field);
    assert!(f.contains(&"kind") && f.contains(&"id"), "{f:?}");
    for forbidden in ["__tag", "_0", "_1", "r", "w"] {
        assert!(!f.contains(&forbidden), "unexpected field `{forbidden}` in {f:?}");
    }

    // Narrowed in searched CASE offers variant-specific field `r`.
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT CASE WHEN shape IS Circle THEN shape.$0 ELSE 0.0 END"
    ));
    let f = labels(&c, CompletionKind::Field);
    assert!(f.contains(&"r") && f.contains(&"kind") && f.contains(&"id"), "{f:?}");
    assert!(!f.contains(&"w") && !f.contains(&"__tag"), "{f:?}");

    // Narrowed in pipe CASE offers `r`.
    let c = complete(&format!(
        "{header} FROM one_row |> CASE WHEN shape IS Circle THEN (|> SELECT shape.$0) ELSE (|> SELECT 0.0) END"
    ));
    let f = labels(&c, CompletionKind::Field);
    assert!(f.contains(&"r"), "expected `r` in pipe CASE narrowing: {f:?}");

    // Value-table union narrowed dot completions offer `r`.
    let c = complete(&format!(
        "{header} FROM UNNEST(ARRAY<Shape>[NEW Circle {{ id: 1, r: 2.0 }}, NEW Rect {{ id: 2, w: 3.0 }}]) AS s |> SELECT CASE WHEN s IS Circle THEN s.$0 ELSE 0.0 END"
    ));
    let f = labels(&c, CompletionKind::Field);
    assert!(f.contains(&"r") && !f.contains(&"w"), "value-table narrowing: {f:?}");

    // Partial union narrowing keeps shared fields across the remaining variants.
    let c = complete(
        "CREATE TYPE A AS STRUCT<kind 'a', shared INT64, only_a INT64>;
         CREATE TYPE B AS STRUCT<kind 'b', shared INT64, only_b INT64>;
         CREATE TYPE C AS STRUCT<kind 'c', other INT64>;
         CREATE TYPE ABC AS A | B | C;
         DECLARE v ABC DEFAULT NEW A { shared: 1, only_a: 2 };
         FROM one_row |> SELECT CASE WHEN v IS A | B THEN v.$0 ELSE 0 END",
    );
    let f = labels(&c, CompletionKind::Field);
    assert!(f.contains(&"shared") && f.contains(&"kind"), "{f:?}");
    assert!(!f.contains(&"only_a") && !f.contains(&"only_b"), "{f:?}");

    // Function returning a string enum preserves enum type in call hover.
    let fn_sql = "
        CREATE FUNCTION pick_align(flag BOOL) RETURNS 'left' | 'right' AS (
            IF(flag, CAST('left' AS 'left' | 'right'), CAST('right' AS 'left' | 'right'))
        );
        FROM one_row |> SELECT pick_align(true) AS a;
    ";
    let doc = document(fn_sql);
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    let call_hover = hover_at(&doc, "pick_align", 1).expect("pick_align hover");
    assert!(
        call_hover.contains("'left' | 'right'"),
        "expected enum return type in call hover, got:\n{call_hover}"
    );
}

#[test]
fn new_constructor_completions_support_struct_unions_and_mark_auto_filled_literals() {
    let header = "
        CREATE TYPE Circle AS STRUCT<kind 'circle', r FLOAT64>;
        CREATE TYPE Rect AS STRUCT<kind 'rect', w FLOAT64>;
        CREATE TYPE Shape AS Circle | Rect;
        CREATE TYPE Align AS 'left' | 'right';
        CREATE TYPE Scalar AS INT64 | STRING;
    ";
    // `NEW $0` offers struct aliases (`Circle`, `Rect`) AND struct-bearing union `Shape`,
    // while excluding pure string enum `Align` and scalar union `Scalar`.
    let c = complete(&format!("{header} FROM one_row |> SELECT NEW $0"));
    let types = labels(&c, CompletionKind::Type);
    assert!(
        types.contains(&"Circle") && types.contains(&"Rect") && types.contains(&"Shape"),
        "{types:?}"
    );
    assert!(
        !types.contains(&"Align") && !types.contains(&"Scalar"),
        "non-struct unions should not appear after NEW: {types:?}"
    );

    // `NEW Shape { $0 }` offers `kind` (merged literal detail, NOT auto-filled), `r`, and `w`.
    let c = complete(&format!("{header} FROM one_row |> SELECT NEW Shape {{ $0 }}"));
    let shape_fields: Vec<_> = c
        .items
        .iter()
        .filter(|i| i.kind == CompletionKind::Field)
        .collect();
    let kind_item = shape_fields
        .iter()
        .find(|i| i.label == "kind")
        .expect("kind field");
    assert!(
        shape_fields.iter().any(|i| i.label == "r")
            && shape_fields.iter().any(|i| i.label == "w"),
        "expected r and w on NEW Shape: {shape_fields:?}"
    );
    assert!(
        kind_item
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("'circle'") && d.contains("'rect'") && !d.contains("auto-filled")),
        "unexpected kind detail on union NEW: {:?}",
        kind_item
    );

    // Generic union with bare Ty::Var variant appears in `NEW $0`.
    let c = complete(
        "CREATE TYPE Maybe<T> AS T | 'none';
         FROM one_row |> SELECT NEW $0",
    );
    let types = labels(&c, CompletionKind::Type);
    assert!(types.contains(&"Maybe"), "expected Maybe in NEW completions: {types:?}");

    // Nested braced completion inside a union merges fields from all matching variants.
    let c = complete(
        "CREATE TYPE U AS
            STRUCT<kind 'a', payload INT64>
            | STRUCT<kind 'b', payload STRUCT<x FLOAT64>>
            | STRUCT<kind 'c', payload STRUCT<y STRING>>;
         FROM one_row |> SELECT NEW U { payload: { $0 } }",
    );
    let nested = labels(&c, CompletionKind::Field);
    assert!(
        nested.contains(&"x") && nested.contains(&"y"),
        "expected merged nested union payload fields: {nested:?}"
    );

    // `NEW Shape { kind: 'circle', $0 }` narrows to Circle and offers `r` (not `w` or `kind`).
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT NEW Shape {{ kind: 'circle', $0 }}"
    ));
    let narrowed = labels(&c, CompletionKind::Field);
    assert_eq!(narrowed, vec!["r"]);

    // `NEW Circle { $0 }` ranks required `r` before auto-filled `kind` and labels `kind` as auto-filled.
    let c = complete(&format!("{header} FROM one_row |> SELECT NEW Circle {{ $0 }}"));
    let fields: Vec<_> = c
        .items
        .iter()
        .filter(|i| i.kind == CompletionKind::Field)
        .collect();
    assert_eq!(fields.len(), 2, "{fields:?}");
    assert_eq!(fields[0].label, "r");
    assert_eq!(fields[1].label, "kind");
    assert!(
        fields[1]
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("auto-filled")),
        "expected auto-filled detail on literal field: {:?}",
        fields[1]
    );
}

#[test]
fn comparison_enum_completions_and_pipe_where_dot_completion() {
    let header = "
        CREATE TYPE Input AS
            STRUCT<kind 'down' | 'up' | 'click', button 'left' | 'right', x FLOAT64>
            | STRUCT<kind 'key_press', key STRING>
            | STRUCT<kind 'reload'>;
        DECLARE item Input;
    ";
    let all = vec!["'click'", "'down'", "'key_press'", "'reload'", "'up'"];
    for query in [
        "FROM one_row |> WHERE item.kind = '$0'",
        "FROM one_row |> WHERE item.kind = $0",
        "FROM one_row |> WHERE item.kind IN ('$0')",
        "FROM one_row |> WHERE item.kind IN ('click', $0)",
        "FROM one_row |> SELECT CASE item.kind WHEN '$0' THEN 1 END",
        "FROM one_row |> SELECT CASE item.kind WHEN $0",
    ] {
        let c = complete(&format!("{header} {query}"));
        assert_eq!(labels(&c, CompletionKind::EnumValue), all, "{query}");
    }

    // After `|> WHERE item.kind IN ('down', 'click')`, only the narrowed literals are offered.
    let c = complete(&format!(
        "{header} FROM one_row |> WHERE item.kind IN ('down', 'click') |> WHERE item.kind = '$0'"
    ));
    assert_eq!(
        labels(&c, CompletionKind::EnumValue),
        vec!["'click'", "'down'"]
    );

    // After `|> WHERE item.kind = 'key_press'`, dot completion offers only `key` and `kind`.
    let c = complete(&format!(
        "{header} FROM one_row |> WHERE item.kind = 'key_press' |> SELECT item.$0"
    ));
    let mut fields = labels(&c, CompletionKind::Field);
    fields.sort();
    assert_eq!(fields, vec!["key", "kind"]);

    // Standard non-grouped tagged union offers discriminant completions even on partial/empty literals.
    let simple = "
        CREATE TYPE Shape AS STRUCT<kind 'circle', r FLOAT64> | STRUCT<kind 'rect', w FLOAT64>;
        DECLARE s Shape;
    ";
    for query in [
        "FROM one_row |> WHERE s.kind = '$0'",
        "FROM one_row |> WHERE s.kind = 'cir$0'",
        "FROM one_row |> WHERE s.kind != '$0'",
        "FROM one_row |> WHERE s.kind <> $0",
    ] {
        let c = complete(&format!("{simple} {query}"));
        assert_eq!(labels(&c, CompletionKind::EnumValue), vec!["'circle'", "'rect'"], "{query}");
    }
}

#[test]
fn match_pattern_completions_and_binding_hover() {
    let header = "
        CREATE TYPE Click AS STRUCT<kind 'click', x INT64, y INT64>;
        CREATE TYPE Key AS STRUCT<kind 'key', code STRING>;
        CREATE TYPE Input AS Click | Key;
        DECLARE item Input;
    ";

    // Field completions inside `{ $0 }` offer all fields across union variants.
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT MATCH item WHEN {{ $0 }} THEN 1 ELSE 0 END"
    ));
    let mut fields = labels(&c, CompletionKind::Field);
    fields.sort();
    assert_eq!(fields, vec!["code", "kind", "x", "y"]);

    // Top-level string-enum MATCH arm offers enum values.
    let c = complete(
        "CREATE TYPE Align AS 'left' | 'right';
         DECLARE align Align;
         FROM one_row |> SELECT MATCH align WHEN '$0' THEN 1 END",
    );
    assert_eq!(labels(&c, CompletionKind::EnumValue), vec!["'left'", "'right'"]);

    // Narrowed by literal discriminant: `{ kind: 'click', $0 }` offers only `x` and `y`.
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT MATCH item WHEN {{ kind: 'click', $0 }} THEN 1 ELSE 0 END"
    ));
    let mut fields = labels(&c, CompletionKind::Field);
    fields.sort();
    assert_eq!(fields, vec!["x", "y"]);

    // Field completions inside named-type pattern `Click { $0 }` narrow to `Click`.
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT MATCH item WHEN Click {{ $0 }} THEN 1 ELSE 0 END"
    ));
    let mut fields = labels(&c, CompletionKind::Field);
    fields.sort();
    assert_eq!(fields, vec!["kind", "x", "y"]);

    // Value completions after `kind:` (bare and quoted).
    for q in [
        "FROM one_row |> SELECT MATCH item WHEN { kind: $0 } THEN 1 ELSE 0 END",
        "FROM one_row |> SELECT MATCH item WHEN { kind: '$0' } THEN 1 ELSE 0 END",
    ] {
        let c = complete(&format!("{header} {q}"));
        assert_eq!(labels(&c, CompletionKind::EnumValue), vec!["'click'", "'key'"], "{q}");
    }

    // Hover on destructured binding `x` and `AS` alias `ev` resolves their exact types.
    let sql = format!(
        "{header} FROM one_row |> SELECT MATCH item WHEN Click {{ x, ... }} AS ev THEN x ELSE 0 END, MATCH item WHEN Click {{ x, ... }} AS ev THEN ev.x ELSE 0 END"
    );
    let doc = document(&sql);
    let h_x = doc
        .hover(avenger_sql_syntax::Offset::from(
            (sql.find("THEN x").unwrap() + 5) as u32,
        ))
        .map(|h| h.markdown);
    assert!(
        h_x.as_ref().is_some_and(|h| h.contains("INT64")),
        "unexpected hover for x: {h_x:?}"
    );
    let h_ev = doc
        .hover(avenger_sql_syntax::Offset::from(
            (sql.find("THEN ev.x").unwrap() + 5) as u32,
        ))
        .map(|h| h.markdown);
    assert!(
        h_ev.as_ref()
            .is_some_and(|h| h.contains("click") || h.contains("STRUCT")),
        "unexpected hover for ev: {h_ev:?}"
    );
}

#[test]
fn avenger_events_completions_and_narrowing() {
    let base = "CREATE STREAM s AS (FROM avenger.events";
    let c = complete(&format!("{base} |> SELECT event.$0"));
    let fields = labels(&c, CompletionKind::Field);
    assert_eq!(fields, vec!["type"]);

    let narrowed = complete(&format!("{base} |> WHERE event.type = 'click' |> SELECT event.$0"));
    let mut narrowed_fields = labels(&narrowed, CompletionKind::Field);
    narrowed_fields.sort();
    assert_eq!(
        narrowed_fields,
        vec![
            "button",
            "instance",
            "mark_id",
            "mark_role",
            "mark_type",
            "modifiers",
            "px",
            "py",
            "type",
        ]
    );

    let btns = complete(&format!(
        "{base} |> WHERE event.type = 'click' AND event.button = '$0'"
    ));
    let mut btn_vals = labels(&btns, CompletionKind::EnumValue);
    btn_vals.sort();
    assert_eq!(
        btn_vals,
        vec!["'back'", "'forward'", "'left'", "'middle'", "'other'", "'right'"]
    );

    let types = complete(&format!("{base} |> WHERE event.type = '$0'"));
    let type_vals = labels(&types, CompletionKind::EnumValue);
    assert!(type_vals.contains(&"'click'"), "{type_vals:?}");
    assert!(type_vals.contains(&"'viewport'"), "{type_vals:?}");
}
