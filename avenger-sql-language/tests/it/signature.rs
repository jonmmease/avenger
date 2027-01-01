//! Signature help: the forms of a call's function, and the form and the parameter at a cursor.

use crate::common;

use avenger_sql_language::{SignatureHelp, SignatureInfo};
use common::at_cursor;

fn help(text: &str) -> Option<SignatureHelp> {
    let (document, offset) = at_cursor(text);
    document.signature_help(offset)
}

/// The text of the active parameter of `signature`.
fn active(signature: &SignatureInfo) -> Option<&str> {
    let parameter = &signature.parameters[signature.active_parameter?];
    Some(&signature.label[parameter.range.clone()])
}

#[test]
fn the_active_parameter_follows_the_cursor() {
    let at = |text: &str| {
        let help = help(text).unwrap();
        let signature = &help.signatures[help.active_signature];
        active(signature).map(str::to_string)
    };
    assert_eq!(
        at("FROM penguins |> SELECT SUBSTR($0species, 1)").as_deref(),
        Some("value: STRING")
    );
    assert_eq!(
        at("FROM penguins |> SELECT SUBSTR(species, $0").as_deref(),
        Some("position: INT64")
    );
    assert_eq!(
        at("FROM penguins |> SELECT SUBSTR(species, 1, 3$0)").as_deref(),
        Some("length: INT64")
    );
    let help = help("FROM penguins |> SELECT SUBSTR(species, 1$0)").unwrap();
    // Each parameter's range in its label holds the parameter.
    for signature in &help.signatures {
        let names: Vec<&str> = (signature.parameters.iter())
            .map(|parameter| {
                signature.label[parameter.range.clone()]
                    .split(':')
                    .next()
                    .unwrap()
            })
            .collect();
        assert_eq!(
            names,
            ["value", "position", "length"],
            "{}",
            signature.label
        );
        assert!(signature.documentation.is_some());
    }
}

#[test]
fn the_active_form_is_the_one_that_the_call_resolved() {
    let active = |text: &str| {
        let help = help(text).unwrap();
        assert_eq!(help.signatures.len(), 2);
        help.active_signature
    };
    // `AVG`'s first form takes an INT64, and its second a FLOAT64.
    assert_eq!(
        active("FROM penguins |> AGGREGATE AVG(body_mass_g$0) AS a"),
        0
    );
    assert_eq!(
        active("FROM penguins |> AGGREGATE AVG(bill_length_mm$0) AS a"),
        1
    );
}

#[test]
fn a_named_argument_of_a_mark_is_the_active_parameter() {
    let help = help("FROM penguins |> AGGREGATE mark_bar(x => species, y => $0) AS chart").unwrap();
    let signature = &help.signatures[help.active_signature];
    assert!(
        signature.label.starts_with("mark_bar("),
        "{}",
        signature.label
    );
    assert_eq!(active(signature), Some("y: ANY"), "{}", signature.label);
}

#[test]
fn a_temporary_function_and_a_table_function_have_signatures() {
    let text = "CREATE FUNCTION twice(v INT64) AS (v * 2);\nFROM penguins |> SELECT twice($0)";
    let twice = help(text).unwrap();
    assert_eq!(twice.signatures.len(), 1);
    assert_eq!(twice.signatures[0].label, "twice(v: INT64)");
    assert_eq!(active(&twice.signatures[0]), Some("v: INT64"));
    assert_eq!(twice.signatures[0].documentation, None);
    // The description of a function documents its signature.
    let text = "CREATE FUNCTION twice(v INT64) OPTIONS (description = 'Twice v') AS (v * 2);
FROM penguins |> SELECT twice($0)";
    let twice = help(text).unwrap();
    assert_eq!(
        twice.signatures[0].documentation.as_deref(),
        Some("Twice v")
    );
    // A parameter's options document it, and its label leaves them out.
    let text = "CREATE FUNCTION shift(
    x INT64,
    step 'none' | 'up' DEFAULT 'none' OPTIONS (description = 'How x moves'),
) AS (x);
FROM penguins |> SELECT shift(1, $0)";
    let shift = help(text).unwrap();
    assert_eq!(
        shift.signatures[0].label,
        "shift(x: INT64[, step: 'none' | 'up' DEFAULT 'none']) -> INT64"
    );
    assert_eq!(
        active(&shift.signatures[0]),
        Some("step: 'none' | 'up' DEFAULT 'none'")
    );
    let documentation = |index: usize| shift.signatures[0].parameters[index].documentation.clone();
    assert_eq!(documentation(0), None);
    assert_eq!(documentation(1).as_deref(), Some("How x moves"));
    let impute = help("FROM penguins |> CALL impute($0)").unwrap();
    assert!(
        impute.signatures[0].label.starts_with("impute("),
        "{:?}",
        impute.signatures
    );
}

#[test]
fn outside_an_argument_list_there_is_no_help() {
    assert_eq!(help("FROM penguins |> WHERE $0species = 'Adelie'"), None);
    assert_eq!(help("FROM penguins |> SELECT SUBSTR(species, 1)$0"), None);
}

#[test]
fn a_trailing_comma_keeps_the_call_and_names_no_parameter_past_the_last() {
    let help = help("FROM penguins |> SELECT SUBSTR(species, 1, 3,$0)").unwrap();
    let signature = &help.signatures[help.active_signature];
    assert!(
        signature.label.starts_with("SUBSTR("),
        "{}",
        signature.label
    );
    assert_eq!(active(signature), None);
}

#[test]
fn the_charts_of_a_layer_repeat_and_its_options_go_by_name() {
    let at = |text: &str| {
        let help = help(text).unwrap();
        let signature = &help.signatures[help.active_signature];
        active(signature).map(str::to_string)
    };
    let charts =
        "FROM (FROM penguins |> AGGREGATE mark_bar(x => species) AS a, mark_bar(x => island) AS b)";
    for text in [
        format!("{charts} |> SELECT layer($0a, b) AS c"),
        format!("{charts} |> SELECT layer(a, b, $0) AS c"),
    ] {
        assert_eq!(at(&text).as_deref(), Some("chart: ANY"), "{text}");
    }
    assert_eq!(
        at(&format!("{charts} |> SELECT layer(a, b, id => $0) AS c")).as_deref(),
        Some("id => STRING")
    );
}

#[test]
fn a_parameter_that_takes_constructors_documents_its_forms() {
    // The documentation of the active parameter at the cursor.
    let doc = |text: &str| {
        let help = help(text).unwrap();
        let signature = &help.signatures[help.active_signature];
        let parameter = &signature.parameters[signature.active_parameter.unwrap()];
        parameter.documentation.clone().unwrap()
    };
    let pin = doc(
        "FROM penguins |> AGGREGATE mark_symbol(x => x(body_mass_g, scale => scale(pin => $0)), \
         y => species) AS f",
    );
    assert!(
        pin.ends_with(
            "```googlesql\npin => pin(value: ANY, position => 'high' | 'low' | 'mid')\n```"
        ),
        "{pin}"
    );
    let scale = doc(
        "FROM penguins |> AGGREGATE mark_symbol(x => x(body_mass_g, scale => $0), y => species) AS s",
    );
    assert!(
        scale.contains("\n- One level down: `type(...)`, `domain(...)`"),
        "{scale}"
    );
    // The forms of a constructor under the name that its place gives it.
    let help = help(
        "FROM penguins |> AGGREGATE mark_symbol(x => x(body_mass_g, scale => scale(type => log($0))), \
         y => species) AS s",
    )
    .unwrap();
    let label = &help.signatures[help.active_signature].label;
    assert!(label.starts_with("log([base => "), "{label}");
}

#[test]
fn a_channel_function_shows_the_options_of_its_channel() {
    let label = |text: &str| {
        let help = help(text).unwrap();
        help.signatures[help.active_signature].label.clone()
    };
    // A position with a scale of its own takes its axis, and the second position takes only its value.
    let x =
        label("FROM penguins |> AGGREGATE mark_symbol(x => x(body_mass_g, $0), y => species) AS s");
    assert!(
        x.starts_with("x(value: T[, scale => ") && x.contains("axis => ") && !x.contains("legend"),
        "{x}"
    );
    let x2 = label(
        "FROM penguins |> AGGREGATE mark_rule(x => body_mass_g, x2 => x2(body_mass_g, $0)) AS s",
    );
    assert!(x2.starts_with("x2(value: T) -> T"), "{x2}");
    // Another channel takes its legend.
    let color = label(
        "FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => species, \
         color => color(species, $0)) AS s",
    );
    assert!(
        color.contains("legend => ") && !color.contains("axis =>"),
        "{color}"
    );
}

#[test]
fn a_widget_shows_its_target_and_its_options() {
    let mut project = avenger_sql_language::Project::new(
        std::sync::Arc::new(common::catalog()),
        std::sync::Arc::new(avenger_sql::library::Library::new()),
        avenger_sql::analysis::Options::default(),
    );
    let mut at = |call: &str| {
        let text = format!(
            "DECLARE f STRING DEFAULT '' WITH STREAM;\nIMPORT MODULE avenger.controls.text_input;\nFROM one_row |> SELECT {call} AS chart"
        );
        let pos = text.find("$0").unwrap();
        let clean = text.replacen("$0", "", 1);
        project.add(
            "chart.av.sql",
            avenger_sql_language::FileRole::Chart,
            &clean,
        );
        let help = project
            .signature_help(
                "chart.av.sql",
                avenger_sql_language::Offset::from(pos as u32),
            )
            .unwrap();
        let signature = &help.signatures[help.active_signature];
        assert!(
            signature
                .label
                .starts_with("text_input(value: STRING NOT AGGREGATE[, &on_input: STREAM (value STRING) DEFAULT NULL]"),
            "{}",
            signature.label
        );
        active(signature).map(str::to_string)
    };
    assert_eq!(
        at("text_input($0)").as_deref(),
        Some("value: STRING NOT AGGREGATE")
    );
    assert_eq!(
        at("text_input(f, &f, placeholder => $0)").as_deref(),
        Some("placeholder: STRING NOT AGGREGATE DEFAULT ''")
    );
}

#[test]
fn a_component_shows_the_modes_of_its_parameters_and_its_target_is_an_argument() {
    let create = "DECLARE clicks INT64;\n\
                  CREATE COMPONENT tally(OUT n INT64, color STRING NOT AGGREGATE) BEGIN\n\
                  FROM one_row |> AGGREGATE mark_text(text => color) AS chart;\n\
                  END;\n";
    let at = |call: &str| {
        let help = help(&format!("{create}FROM one_row |> SELECT {call} AS chart")).unwrap();
        let signature = &help.signatures[help.active_signature];
        assert!(
            signature.label.starts_with("tally([&n"),
            "{}",
            signature.label
        );
        active(signature).map(str::to_string)
    };
    assert!(at("tally($0)").unwrap().starts_with("&n"));
    assert!(at("tally(&cl$0)").unwrap().starts_with("&n"));
    assert!(at("tally(&clicks, $0)").unwrap().starts_with("color"));
    assert_eq!(
        at("tally(&clicks, 'red', CLASSES => $0)").as_deref(),
        Some("classes => ARRAY<STRING>")
    );
    assert!(at("tally(&clicks, 'red', $0)").is_none());
}

#[test]
fn tool_signatures_offer_classes_without_a_guide_side() {
    let help = help(
        "CREATE TOOL dot() BEGIN FROM one_row |> AGGREGATE mark_symbol(x => 1) AS chart; END;
        FROM one_row |> AGGREGATE mark_symbol(x => 1, tools => [dot(classes => $0)]) AS chart",
    )
    .unwrap();
    let signature = &help.signatures[help.active_signature];
    assert_eq!(active(signature), Some("classes => ARRAY<STRING>"));
    assert!(!signature.label.contains("orient"));
}

#[test]
fn replace_fields_shows_the_target_syntax() {
    let help = help("FROM penguins |> SELECT REPLACE_FIELDS(STRUCT(1 AS x), $02 AS x)").unwrap();
    assert_eq!(active(&help.signatures[0]), Some("value AS field.path"));
}

#[test]
fn a_column_parameter_keeps_its_modifier_in_signature_help() {
    let text = "CREATE COMPONENT strip(v FLOAT64 COLUMN) BEGIN
        FROM GROUP ROWS |> AGGREGATE mark_tick(x => v) AS chart;
        END;
        FROM penguins |> AGGREGATE strip($0) AS chart";
    let help = help(text).unwrap();
    assert_eq!(
        active(&help.signatures[help.active_signature]),
        Some("v: FLOAT64 COLUMN")
    );
}
#[test]
fn text_input_signature_marks_both_writable_arguments() {
    let mut project = avenger_sql_language::Project::new(
        std::sync::Arc::new(common::catalog()),
        std::sync::Arc::new(avenger_sql::library::Library::new()),
        avenger_sql::analysis::Options::default(),
    );
    let text = "DECLARE q STRING DEFAULT '' WITH STREAM; IMPORT MODULE avenger.controls.*; FROM penguins |> SELECT text_input(q, on_submit => $0) AS chart";
    let pos = text.find("$0").unwrap();
    let clean = text.replacen("$0", "", 1);
    project.add(
        "chart.av.sql",
        avenger_sql_language::FileRole::Chart,
        &clean,
    );
    let help = project
        .signature_help(
            "chart.av.sql",
            avenger_sql_language::Offset::from(pos as u32),
        )
        .unwrap();
    let signature = &help.signatures[help.active_signature];
    assert!(
        signature.label.contains("value: STRING NOT AGGREGATE")
            && signature
                .label
                .contains("&on_input: STREAM (value STRING) DEFAULT NULL")
            && signature
                .label
                .contains("&on_submit: STREAM (value STRING) DEFAULT NULL")
            && signature.label.contains("initial_text")
            && signature.label.contains("autofocus"),
        "{}",
        signature.label
    );
    assert!(
        active(signature).unwrap().starts_with("&on_submit"),
        "{}",
        signature.label
    );
}

#[test]
fn by_functions_take_independent_value_and_key_types() {
    for name in ["MIN_BY", "MAX_BY"] {
        let help = help(&format!(
            "FROM penguins |> AGGREGATE {name}(species, $0body_mass_g)"
        ))
        .unwrap();
        let signature = &help.signatures[help.active_signature];
        assert_eq!(active(signature), Some("key: K"));
        assert!(signature.label.contains("value: T"));
    }
}

#[test]
fn lambda_signatures() {
    for (call, index) in [
        ("ARRAY_FIND([1],$01)", 0),
        ("ARRAY_OFFSETS([1], x -> $0)", 1),
        ("ARRAY_FIND_ALL([1], x -> x=$01)", 1),
        ("ARRAY_INCLUDES([1],$01)", 0),
        ("ARRAY_INCLUDES([1], x -> $0)", 1),
        ("ARRAY_TRANSFORM([2],(x,i) -> $0", 1),
        ("ARRAY_TRANSFORM([1], (x,$0 i) -> x+i)", 1),
        ("ARRAY_FILTER([1],(x,i) $0-> )", 1),
        ("ARRAY_FILTER([1],x->$0x=1)", 0),
    ] {
        let help = help(&format!("FROM penguins |> SELECT {call}")).unwrap();
        assert_eq!(help.signatures.len(), 2);
        assert_eq!(help.active_signature, index, "{call}");
        assert_eq!(help.signatures[index].active_parameter, Some(1));
    }
}

#[test]
fn find_mode_follows_a_value_or_a_predicate() {
    for (arg, expected) in [("1", 0), ("x -> x=1", 1)] {
        let help = help(&format!(
            "FROM penguins |> SELECT ARRAY_OFFSET([1], {arg}, $0'LAST')"
        ))
        .unwrap();
        assert_eq!(help.active_signature, expected);
        assert!(active(&help.signatures[expected])
            .unwrap()
            .starts_with("find_mode"));
    }
}

#[test]
fn zip_with_named_transformation() {
    for (args, active) in [
        ("mode=>'PAD', $0", 2),
        ("transformation=>(a,b)->a, $0", 3),
        ("(a,b)->a, $0", 3),
        ("transformation=>(a)->$0", 2),
        ("mode=>'PAD', transformation=>(a,b)->$0b", 2),
        ("transformation=>(a,b)->a+b, mode=>$0'PAD'", 3),
    ] {
        let h = help(&format!(
            "FROM penguins |> SELECT ARRAY_ZIP([1],[2],{args})"
        ))
        .unwrap();
        assert_eq!(h.active_signature, 3);
        assert_eq!(h.signatures[3].active_parameter, Some(active));
    }
}

#[test]
fn zip_after_mode_uses_the_input_count() {
    let h = help("FROM penguins |> SELECT ARRAY_ZIP([1],[2],[3],mode=>'PAD',$0)").unwrap();
    assert_eq!(h.active_signature, 4);
    assert_eq!(h.signatures[4].active_parameter, Some(3));
}

#[test]
fn reduction_signatures_keep_both_lambda_arities() {
    for (args, form, param) in [
        ("[1],(s,x)->$0", 4, 1),
        ("[1],0,(s,x,i)->$0", 1, 2),
        ("[1],0,(s)->$0", 0, 2),
        ("[1],0,s->$0", 0, 2),
        ("[1],(s,x,i)->s+x+i,s->$0", 7, 2),
        ("[1],0,(s,x,i)->s+$0x+i,s->s*2", 3, 2),
        ("[1],(s,x)->s+x,$0", 6, 2),
        ("[1],0,(s,x)->s+x,s->s,$0", 2, 4),
        ("[1],(s,x,i)->s+x+i,s->s,ignore_nulls=>$0TRUE", 7, 3),
    ] {
        let h = help(&format!("FROM penguins |> SELECT ARRAY_REDUCE({args})")).unwrap();
        assert_eq!(h.signatures.len(), 8);
        assert_eq!(h.active_signature, form, "{args}");
        assert_eq!(h.signatures[form].active_parameter, Some(param), "{args}");
    }
}

#[test]
fn chained_calls_bind_the_input_before_the_written_arguments() {
    for (sql, expected) in [
        (
            "FROM penguins |> SELECT (species).SUBSTR($0)",
            Some("position: INT64"),
        ),
        (
            "FROM penguins |> SELECT (species).SUBSTR(1,$0)",
            Some("length: INT64"),
        ),
        ("FROM penguins |> SELECT (species).UPPER($0)", None),
    ] {
        let help = help(sql).unwrap();
        assert_eq!(
            active(&help.signatures[help.active_signature]),
            expected,
            "{sql}"
        );
    }
}

#[test]
fn apply_lambda_is_active_after_the_receiver() {
    for sql in [
        "FROM one_row |> SELECT APPLY(1,$0)",
        "FROM one_row |> SELECT (1).APPLY(x->$0)",
    ] {
        let help = help(sql).unwrap();
        assert!(
            active(&help.signatures[0])
                .unwrap()
                .starts_with("transform:"),
            "{sql}"
        );
    }
}

#[test]
fn array_sort_flags_and_receiver() {
    let (doc, _) = at_cursor("FROM penguins |> SELECT ARRAY_SORT([1] AS p ORDER BY $0)");
    let diagnostics = doc.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("expected an expression")),
        "{diagnostics:?}"
    );
    assert!(
        diagnostics
            .iter()
            .all(|d| !d.message.contains("Invalid ARRAY_SORT options")),
        "{diagnostics:?}"
    );
    for (call, form, pos) in [
        ("ARRAY_SORT([1],'NULLS_$0LAST')", 2, 1),
        ("([1]).ARRAY_SORT('DESC',$0)", 3, 2),
        ("([1]).ARRAY_SORT(ORDER BY $0)", 0, 0),
    ] {
        let h = help(&format!("FROM penguins |> SELECT {call}")).unwrap();
        assert_eq!(h.active_signature, form, "{call}");
        assert_eq!(h.signatures[form].active_parameter, Some(pos), "{call}");
    }
}

#[test]
fn byte_mask_option_is_named() {
    for expr in ["BIT_OR(b'a',$0)", "(b'a').BIT_XOR($0)"] {
        let h = help(&format!("FROM penguins |> AGGREGATE {expr} AS x")).unwrap();
        assert_eq!(h.active_signature, 1, "{expr}");
        assert!(active(&h.signatures[1]).unwrap().contains("mode"));
    }
}

#[test]
fn byte_column_in_an_incomplete_aggregate() {
    let sql = "FROM UNNEST([b'a']) AS b |> AGGREGATE BIT_OR(b, m$0) AS x";
    let h = help(sql).unwrap();
    assert_eq!(h.active_signature, 1);
    assert!(active(&h.signatures[1]).unwrap().contains("mode"));
}

#[test]
fn a_pipe_supplies_the_relation_before_the_selector() {
    let s = help("CREATE TABLE FUNCTION f(src ANY TABLE, measure COLUMN OF src) AS (FROM src); FROM penguins |> CALL f($0body_mass_g)").unwrap();
    assert_eq!(s.signatures[0].active_parameter, Some(1));
}

#[test]
fn generic_prefix_preserves_the_active_parameter() {
    let help=help("CREATE FUNCTION choose<T>(x T, y T) RETURNS T AS (x); FROM penguins |> SELECT choose(species, $0island)").unwrap();
    let sig = &help.signatures[0];
    assert!(
        sig.label == "choose(x: T, y: T) -> T where T: ANY",
        "{}",
        sig.label
    );
    assert_eq!(active(sig), Some("y: T"));
}

#[test]
fn inline_group_by_keeps_signature_without_active_parameter() {
    let agg = help("FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY $0) AS a GROUP BY species")
        .unwrap();
    let sig = &agg.signatures[agg.active_signature];
    assert!(sig.label.starts_with("AVG("), "{}", sig.label);
    assert_eq!(sig.active_parameter, None);

    let mark = help(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*) GROUP BY $0) AS chart GROUP BY island",
    )
    .unwrap();
    let sig = &mark.signatures[mark.active_signature];
    assert!(sig.label.starts_with("mark_bar("), "{}", sig.label);
    assert_eq!(sig.active_parameter, None);
}
