//! Hover and completion tests for closed union types, string enums, narrowing, and NEW auto-fill.

use crate::common;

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
        assert!(
            !f.contains(&forbidden),
            "unexpected field `{forbidden}` in {f:?}"
        );
    }

    // Narrowed in searched CASE offers variant-specific field `r`.
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT CASE WHEN shape IS Circle THEN shape.$0 ELSE 0.0 END"
    ));
    let f = labels(&c, CompletionKind::Field);
    assert!(
        f.contains(&"r") && f.contains(&"kind") && f.contains(&"id"),
        "{f:?}"
    );
    assert!(!f.contains(&"w") && !f.contains(&"__tag"), "{f:?}");

    // Narrowed in pipe CASE offers `r`.
    let c = complete(&format!(
        "{header} FROM one_row |> CASE WHEN shape IS Circle THEN (|> SELECT shape.$0) ELSE (|> SELECT 0.0) END"
    ));
    let f = labels(&c, CompletionKind::Field);
    assert!(
        f.contains(&"r"),
        "expected `r` in pipe CASE narrowing: {f:?}"
    );

    // Value-table union narrowed dot completions offer `r`.
    let c = complete(&format!(
        "{header} FROM UNNEST(ARRAY<Shape>[NEW Circle {{ id: 1, r: 2.0 }}, NEW Rect {{ id: 2, w: 3.0 }}]) AS s |> SELECT CASE WHEN s IS Circle THEN s.$0 ELSE 0.0 END"
    ));
    let f = labels(&c, CompletionKind::Field);
    assert!(
        f.contains(&"r") && !f.contains(&"w"),
        "value-table narrowing: {f:?}"
    );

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
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT NEW Shape {{ $0 }}"
    ));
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
        shape_fields.iter().any(|i| i.label == "r") && shape_fields.iter().any(|i| i.label == "w"),
        "expected r and w on NEW Shape: {shape_fields:?}"
    );
    assert!(
        kind_item
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("'circle'")
                && d.contains("'rect'")
                && !d.contains("auto-filled")),
        "unexpected kind detail on union NEW: {:?}",
        kind_item
    );

    // Generic union with bare Ty::Var variant appears in `NEW $0`.
    let c = complete(
        "CREATE TYPE Maybe<T> AS T | 'none';
         FROM one_row |> SELECT NEW $0",
    );
    let types = labels(&c, CompletionKind::Type);
    assert!(
        types.contains(&"Maybe"),
        "expected Maybe in NEW completions: {types:?}"
    );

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
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT NEW Circle {{ $0 }}"
    ));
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
        assert_eq!(
            labels(&c, CompletionKind::EnumValue),
            vec!["'circle'", "'rect'"],
            "{query}"
        );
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
    assert_eq!(
        labels(&c, CompletionKind::EnumValue),
        vec!["'left'", "'right'"]
    );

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
        assert_eq!(
            labels(&c, CompletionKind::EnumValue),
            vec!["'click'", "'key'"],
            "{q}"
        );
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

    let narrowed = complete(&format!(
        "{base} |> WHERE event.type = 'click' |> SELECT event.$0"
    ));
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
        vec![
            "'back'",
            "'forward'",
            "'left'",
            "'middle'",
            "'other'",
            "'right'"
        ]
    );

    let types = complete(&format!("{base} |> WHERE event.type = '$0'"));
    let type_vals = labels(&types, CompletionKind::EnumValue);
    assert!(type_vals.contains(&"'click'"), "{type_vals:?}");
    assert!(type_vals.contains(&"'viewport'"), "{type_vals:?}");
}

#[test]
fn struct_defaults_and_docs_in_braced_completions() {
    let header = "
        CREATE TYPE Opts AS STRUCT<
            kind 'opts',
            id INT64 OPTIONS (description = 'Required identifier.'),
            size FLOAT64 DEFAULT 10.0 OPTIONS (description = 'Symbol size.'),
            label STRING DEFAULT 'none'
        >;
        CREATE TYPE HoverEvent AS STRUCT<
            kind 'hover',
            target STRING OPTIONS (description = 'Hovered mark id.'),
            delay INT64 DEFAULT 150 OPTIONS (description = 'Hover delay in ms.')
        >;
        CREATE TYPE DragEvent AS STRUCT<
            kind 'drag',
            dx FLOAT64
        >;
        CREATE TYPE UiEvent AS HoverEvent | DragEvent;
        CREATE FUNCTION fmt_opts(o Opts) RETURNS STRING AS (o.label);
    ";

    // 3-tier ranking: required (id) < defaulted (label, size) < auto-filled singleton (kind).
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT NEW Opts {{ $0 }}"
    ));
    let fields: Vec<_> = c
        .items
        .iter()
        .filter(|i| i.kind == CompletionKind::Field)
        .collect();
    assert_eq!(
        fields.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        vec!["id", "label", "size", "kind"],
        "{fields:?}"
    );
    assert_eq!(fields[0].detail.as_deref(), Some("INT64"));
    assert_eq!(
        fields[0].documentation.as_deref(),
        Some("Required identifier.")
    );
    assert_eq!(fields[1].detail.as_deref(), Some("STRING = 'none'"));
    assert_eq!(fields[1].documentation, None);
    assert_eq!(fields[2].detail.as_deref(), Some("FLOAT64 = 10.0"));
    assert_eq!(fields[2].documentation.as_deref(), Some("Symbol size."));
    assert!(
        fields[3]
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("auto-filled")),
        "expected auto-filled detail on kind: {:?}",
        fields[3]
    );

    // Incomplete edits exclude already-written fields.
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT NEW Opts {{ size: 10.0, $0 }}"
    ));
    let names = labels(&c, CompletionKind::Field);
    assert_eq!(names, vec!["id", "label", "kind"]);

    // Target-typed bare `{ $0 }` in DECLARE default and function call arg.
    for q in [
        "DECLARE o Opts DEFAULT { $0 }; FROM one_row |> SELECT 1",
        "FROM one_row |> SELECT fmt_opts({ $0 })",
    ] {
        let c = complete(&format!("{header} {q}"));
        let names = labels(&c, CompletionKind::Field);
        assert_eq!(names, vec!["id", "label", "size", "kind"], "{q}");
    }

    // Union narrowing + defaults: `{ kind: 'hover', $0 }` narrows to HoverEvent
    // and ranks required `target` before defaulted `delay` with default text and docs.
    let c = complete(&format!(
        "{header} FROM one_row |> SELECT NEW UiEvent {{ kind: 'hover', $0 }}"
    ));
    let fields: Vec<_> = c
        .items
        .iter()
        .filter(|i| i.kind == CompletionKind::Field)
        .collect();
    assert_eq!(
        fields.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        vec!["target", "delay"],
        "{fields:?}"
    );
    assert_eq!(fields[0].detail.as_deref(), Some("STRING"));
    assert_eq!(fields[0].documentation.as_deref(), Some("Hovered mark id."));
    assert_eq!(fields[1].detail.as_deref(), Some("INT64 = 150"));
    assert_eq!(
        fields[1].documentation.as_deref(),
        Some("Hover delay in ms.")
    );
}

#[test]
fn struct_defaults_and_docs_in_hover() {
    let sql = "
        CREATE TYPE Opts AS STRUCT<
            kind 'opts',
            id INT64 OPTIONS (description = 'Required identifier.'),
            size FLOAT64 DEFAULT 10.0 OPTIONS (description = 'Symbol size.'),
            label STRING DEFAULT 'none'
        >;
        CREATE TYPE HoverEvent AS STRUCT<
            kind 'hover',
            target STRING OPTIONS (description = 'Hovered mark id.'),
            delay INT64 DEFAULT 150 OPTIONS (description = 'Hover delay in ms.')
        >;
        CREATE TYPE DragEvent AS STRUCT<
            kind 'drag',
            dx FLOAT64
        >;
        CREATE TYPE UiEvent AS HoverEvent | DragEvent;
        CREATE TYPE Box<T> AS STRUCT<
            val T DEFAULT NULL OPTIONS (description = 'Boxed value.')
        >;
        CREATE FUNCTION fmt_opts(o Opts) RETURNS STRING AS (o.label);
        FROM one_row |> SELECT
            NEW Opts { kind: 'opts', id: 1, size: 20.0, label: 'ok' } AS full_opts,
            fmt_opts({ id: 2, size: 12.0 }) AS bare_opts,
            NEW UiEvent { kind: 'hover', target: 'bars', delay: 200 } AS hover_ev,
            NEW Box<INT64> {} AS boxed;
    ";
    let doc = document(sql);
    let hover = |needle: &str| {
        let offset = avenger_sql_syntax::Offset::from(
            sql.find(needle)
                .unwrap_or_else(|| panic!("missing `{needle}`")) as u32,
        );
        doc.hover(offset)
            .unwrap_or_else(|| panic!("missing hover at `{needle}`"))
            .markdown
    };

    // Braced field key hover on required, defaulted+documented, defaulted-only, and auto-filled.
    let h_id = hover("id: 1");
    assert!(
        h_id.contains("id: INT64") && h_id.contains("Required identifier."),
        "unexpected id hover:\n{h_id}"
    );
    let h_size = hover("size: 20.0");
    assert!(
        h_size.contains("size: FLOAT64 DEFAULT 10.0") && h_size.contains("Symbol size."),
        "unexpected size hover:\n{h_size}"
    );
    let h_label = hover("label: 'ok'");
    assert!(
        h_label.contains("label: STRING DEFAULT 'none'"),
        "unexpected label hover:\n{h_label}"
    );
    let h_kind = hover("kind: 'opts'");
    assert!(
        h_kind.contains("kind: 'opts' (auto-filled)"),
        "unexpected kind hover:\n{h_kind}"
    );

    // Target-typed bare `{ ... }` field hover in function call argument.
    let h_bare_size = hover("size: 12.0");
    assert!(
        h_bare_size.contains("size: FLOAT64 DEFAULT 10.0") && h_bare_size.contains("Symbol size."),
        "unexpected bare size hover:\n{h_bare_size}"
    );

    // Narrowed union braced field hover.
    let h_delay = hover("delay: 200");
    assert!(
        h_delay.contains("delay: INT64 DEFAULT 150") && h_delay.contains("Hover delay in ms."),
        "unexpected delay hover:\n{h_delay}"
    );

    // TypeAlias hover on concrete struct, union, and generic template aliases.
    let h_opts_ty = hover("Opts AS STRUCT");
    assert!(
        h_opts_ty.contains("+ `id`: Required identifier.")
            && h_opts_ty.contains("+ `size` (default `10.0`): Symbol size.")
            && h_opts_ty.contains("+ `label` (default `'none'`)"),
        "unexpected Opts alias hover:\n{h_opts_ty}"
    );
    let h_ui_ty = hover("UiEvent AS HoverEvent");
    assert!(
        h_ui_ty.contains("+ `target`: Hovered mark id.")
            && h_ui_ty.contains("+ `delay` (default `150`): Hover delay in ms."),
        "unexpected UiEvent alias hover:\n{h_ui_ty}"
    );
    let h_box_ty = hover("Box<T> AS STRUCT");
    assert!(
        h_box_ty.contains("+ `val` (default `NULL`): Boxed value."),
        "unexpected Box alias hover:\n{h_box_ty}"
    );
}

#[test]
fn struct_defaults_lsp_edge_regressions() {
    // 1. Hovering a union discriminant key narrows to the active variant instead of merging all.
    let sql = "
        CREATE TYPE HoverEvent AS STRUCT<kind 'hover', target STRING>;
        CREATE TYPE DragEvent AS STRUCT<kind 'drag', dx FLOAT64>;
        CREATE TYPE UiEvent AS HoverEvent | DragEvent;
        FROM one_row |> SELECT NEW UiEvent { kind: 'hover', target: 'bars' };
    ";
    let doc = document(sql);
    let kind_offset = avenger_sql_syntax::Offset::from(sql.find("kind: 'hover'").unwrap() as u32);
    let h_kind = doc.hover(kind_offset).expect("kind hover").markdown;
    assert!(
        h_kind.contains("kind: 'hover'") && !h_kind.contains("'drag'"),
        "expected narrowed discriminant hover, got:\n{h_kind}"
    );

    // 2. Default formatting preserves repeated spaces inside string literals while stripping comments,
    //    and alias hover wraps defaults containing backticks in a wider code span.
    let sql = "
        CREATE TYPE Spaced AS STRUCT<
            s STRING DEFAULT /* note */ 'a  b' -- trailing
        >;
        CREATE TYPE Tick AS STRUCT<
            t STRING DEFAULT 'a`b'
        >;
        FROM one_row |> SELECT NEW Spaced { s: 'x' }, NEW Tick { t: 'y' };
    ";
    let doc = document(sql);
    let s_off = avenger_sql_syntax::Offset::from(sql.find("s: 'x'").unwrap() as u32);
    let h_s = doc.hover(s_off).expect("s hover").markdown;
    assert!(
        h_s.contains("s: STRING DEFAULT 'a  b'") && !h_s.contains("note"),
        "expected verbatim spaced default without comment, got:\n{h_s}"
    );
    let tick_off = avenger_sql_syntax::Offset::from(sql.find("Tick AS STRUCT").unwrap() as u32);
    let h_tick = doc.hover(tick_off).expect("Tick hover").markdown;
    assert!(
        h_tick.contains("``'a`b'``"),
        "expected double-backtick fence in hover, got:\n{h_tick}"
    );
    let c_spaced = complete(
        "CREATE TYPE Spaced AS STRUCT<s STRING DEFAULT /* c */ 'a  b' -- t\n>; FROM one_row |> SELECT NEW Spaced { $0 }",
    );
    let s_item = c_spaced
        .items
        .iter()
        .find(|i| i.label == "s")
        .expect("s completion");
    assert_eq!(s_item.detail.as_deref(), Some("STRING = 'a  b'"));

    // 3. Conflicting defaults across union variants clear rather than showing an arbitrary variant's default.
    let c_conflict = complete(
        "
        CREATE TYPE A AS STRUCT<kind 'a', x INT64 DEFAULT 1>;
        CREATE TYPE B AS STRUCT<kind 'b', x INT64 DEFAULT 2>;
        CREATE TYPE AB AS A | B;
        FROM one_row |> SELECT NEW AB { $0 }
        ",
    );
    let x_item = c_conflict
        .items
        .iter()
        .find(|i| i.label == "x")
        .expect("x completion");
    assert_eq!(x_item.detail.as_deref(), Some("INT64"));

    // 4. Nested struct default/doc notes include the dotted field path.
    let nested_sql = "
        CREATE TYPE Child AS STRUCT<
            x INT64 DEFAULT 1 OPTIONS (description = 'Child x.')
        >;
        CREATE TYPE Wrapper AS STRUCT<child Child>;
        FROM one_row |> SELECT NEW Wrapper { child: {} };
    ";
    let nested_doc = document(nested_sql);
    let wrapper_off =
        avenger_sql_syntax::Offset::from(nested_sql.find("Wrapper AS STRUCT").unwrap() as u32);
    let h_wrapper = nested_doc
        .hover(wrapper_off)
        .expect("Wrapper hover")
        .markdown;
    assert!(
        h_wrapper.contains("+ `child.x` (default `1`): Child x."),
        "expected dotted path in nested hover, got:\n{h_wrapper}"
    );

    // 5. Calling a standard component that uses braced constructors does not leak
    //    foreign `braced_shapes` into the script model.
    let std_sql = "
        DECLARE bins INT64 DEFAULT 20 WITH STREAM;
        IMPORT MODULE avenger.controls.*;
        FROM one_row |> AGGREGATE slider(bins, &bins, domain => [5, 50]) AS chart;
    ";
    let std_doc = document(std_sql);
    let shapes = &std_doc.analysis().expect("analysis").model.braced_shapes;
    assert!(
        shapes.is_empty(),
        "expected no foreign braced_shapes in script without braced literals, got: {shapes:?}"
    );
}

#[test]
fn datashade_scatter_completions_and_hover() {
    let c = complete(
        "IMPORT MODULE avenger.raster.mark_datashade;
         FROM UNNEST([1.0]) AS x
         |> AGGREGATE mark_datashade(x => x, y => x, scatter => { $0 }) AS chart",
    );
    let fields: Vec<_> = c
        .items
        .iter()
        .filter(|i| i.kind == CompletionKind::Field)
        .collect();
    assert_eq!(
        fields.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
        vec![
            "filled",
            "opacity",
            "shape",
            "size",
            "stroke",
            "stroke_width"
        ],
        "{fields:?}"
    );
    let size_item = fields.iter().find(|i| i.label == "size").unwrap();
    assert_eq!(size_item.detail.as_deref(), Some("FLOAT64 = NULL"));
    assert_eq!(
        size_item.documentation.as_deref(),
        Some("Symbol area in square pixels.")
    );
    let shape_item = fields.iter().find(|i| i.label == "shape").unwrap();
    assert!(
        shape_item
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("'circle'") && d.ends_with("= NULL")),
        "unexpected shape detail: {:?}",
        shape_item.detail
    );
    assert_eq!(
        shape_item.documentation.as_deref(),
        Some("Symbol shape name, such as `circle` or `square`.")
    );

    let sql = "IMPORT MODULE avenger.raster.mark_datashade;
         FROM UNNEST([1.0]) AS x
         |> AGGREGATE mark_datashade(x => x, y => x, scatter => { size: 40 }) AS chart";
    let doc = document(sql);
    let h_size = doc
        .hover(avenger_sql_syntax::Offset::from(
            sql.find("size: 40").unwrap() as u32,
        ))
        .expect("scatter size hover")
        .markdown;
    assert!(
        h_size.contains("size: FLOAT64 DEFAULT NULL")
            && h_size.contains("Symbol area in square pixels."),
        "unexpected scatter size hover:\n{h_size}"
    );
}
