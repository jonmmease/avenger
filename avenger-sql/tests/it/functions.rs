//! The forms and the docs of the library's functions: every function is documented, its examples
//! return their results and GoogleSQL's, its forms are forms of GoogleSQL, resolution picks
//! GoogleSQL's form, and the reference of every function matches its baseline.

use crate::pass;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use avenger_sql::library::{reference, Accept, Arity, Form, FunctionKind, Library, Ty};

/// The functions of avenger, whose forms GoogleSQL doesn't have.
fn is_avenger(name: &str) -> bool {
    // The geometry functions are avenger's: GoogleSQL's functions of their names take GEOGRAPHY.
    name.chars().any(|c| c.is_ascii_lowercase())
        || name.starts_with("ST_")
        || name.starts_with("STREAM_")
        || matches!(
            name,
            "AGG" | "ARGUMENT_TITLE" | "COLOR_HEX" | "COLOR_TO_HSV" | "COLOR_FROM_HSV"
        )
}

#[test]
fn every_function_is_documented() {
    let library = Library::new();
    let mut missing = Vec::new();
    for function in library.functions() {
        let name = &function.name;
        if function.summary.trim().is_empty() {
            missing.push(format!("{name}: no summary"));
        }
        if function.forms.is_empty() {
            missing.push(format!("{name}: no form"));
        }
        let used: BTreeSet<String> = function
            .forms
            .iter()
            .flat_map(|form| {
                form.signature
                    .args
                    .iter()
                    .map(|arg| arg.param.to_ascii_lowercase())
            })
            .collect();
        for param in &function.params {
            if param.doc.trim().is_empty() {
                missing.push(format!("{name}({}): no doc", param.name));
            }
            if !used.contains(&param.name.to_ascii_lowercase()) {
                missing.push(format!("{name}({}): in no form", param.name));
            }
        }
        for form in &function.forms {
            for arg in &form.signature.args {
                if function.param_named(&arg.param).is_none() {
                    missing.push(format!(
                        "{name}({}): a form's argument without a parameter",
                        arg.param
                    ));
                }
            }
        }
    }
    assert!(missing.is_empty(), "\n{}", missing.join("\n"));
}

#[tokio::test]
async fn examples_return_their_results_and_googlesqls() {
    // Each example of a scalar function, as `FROM one |> SELECT <example> AS v`, returns the
    // result that its docs give, and a function of GoogleSQL returns GoogleSQL's value too. The
    // examples of avenger's constructors build fragments of messages, which the tests of the
    // constructors check, and the examples of `MATCH_RECOGNIZE`'s functions are queries, which
    // `query_examples_return_their_rows` runs.
    let library = Library::new();
    let googlesql: BTreeMap<String, String> = include_str!("../data/googlesql_examples.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(expr, value)| (expr.to_string(), value.to_string()))
        .collect();
    let mut failures = Vec::new();
    let mut checked = 0;
    for function in library.functions() {
        if function.kind != FunctionKind::Scalar {
            continue;
        }
        for example in &function.examples {
            if example.query.contains("|>") || example.result.contains('\n') {
                continue;
            }
            let array = match pass::value(&example.query).await {
                Ok(array) => array,
                Err(errors) => {
                    failures.push(format!("{}: {errors:?}", example.query));
                    continue;
                }
            };
            let found = pass::values::literal(&array, 0);
            if found != example.result {
                failures.push(format!(
                    "{}: the docs say {}, avenger-sql {found}",
                    example.query, example.result
                ));
            }
            checked += 1;
            if is_avenger(&function.name) {
                continue;
            }
            match googlesql.get(&example.query) {
                Some(value) if *value != pass::values::json(&array, 0) => failures.push(format!(
                    "{}: GoogleSQL {value}, avenger-sql {}",
                    example.query,
                    pass::values::json(&array, 0)
                )),
                Some(_) => {}
                None => failures.push(format!("{}: no recorded value of GoogleSQL", example.query)),
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    assert!(checked > 100, "{checked} examples");
}

#[tokio::test]
async fn query_examples_return_their_rows() {
    // An example that is a query, of an aggregate, a window function, or a function of
    // `MATCH_RECOGNIZE`, is the query it is, whose rows the docs write as lines of values
    // separated by ` | `, after a line of the column names.
    let library = Library::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    for function in library.functions() {
        for example in &function.examples {
            if !example.query.starts_with("FROM UNNEST") {
                continue;
            }
            let batches = match pass::run(&example.query).await {
                Ok(batches) => batches,
                Err(errors) => {
                    failures.push(format!("{}: {errors:?}", example.query));
                    continue;
                }
            };
            let mut lines = example.result.lines();
            let header = lines.next().unwrap_or_default();
            let mut want: Vec<String> = lines.map(String::from).collect();
            want.sort();
            let schema = batches[0].schema();
            let names: Vec<&str> = schema.fields().iter().map(|f| f.name().as_str()).collect();
            let mut found = Vec::new();
            for batch in &batches {
                for row in 0..batch.num_rows() {
                    let cells: Vec<String> = (batch.columns().iter())
                        .map(|column| pass::values::literal(column, row))
                        .collect();
                    found.push(cells.join(" | "));
                }
            }
            found.sort();
            if names.join(" | ") != header || found != want {
                failures.push(format!(
                    "{}: the docs say {header} {want:?}, the pass {} {found:?}",
                    example.query,
                    names.join(" | ")
                ));
            }
            checked += 1;
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    assert!(checked > 20, "{checked} examples");
}

#[tokio::test]
async fn chart_examples_build_their_charts() {
    // An example that builds a chart, as `datum` and `value` show their channels, is a query of
    // `penguins` that names its chart `chart`, which runs without diagnostics.
    let library = Library::new();
    let mut failures = Vec::new();
    let mut checked = 0;
    for function in library.functions() {
        for example in &function.examples {
            if !example.query.contains("AS chart") {
                continue;
            }
            match pass::run(&example.query).await {
                Ok(batches) if batches.iter().any(|b| b.column_by_name("chart").is_some()) => {}
                Ok(_) => failures.push(format!("{}: no column `chart`", example.query)),
                Err(errors) => failures.push(format!("{}: {errors:?}", example.query)),
            }
            checked += 1;
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    assert!(checked >= 2, "{checked} examples");
}

/// The concrete argument lists of a form of GoogleSQL's listing, as `[STRING, INT64]`, with an
/// optional argument present and absent, a repeated argument as `X...`, and `DOUBLE` as
/// `FLOAT64`, or none for a form of a type or an argument that avenger-sql doesn't have.
fn listed(form: &str) -> Option<Vec<Vec<String>>> {
    let form = form.replace("[mode => BITWISE_AGG_MODE]", "[BITWISE_AGG_MODE]");
    // Lambda arguments are outside the value overloads. The arrow in
    // FUNCTION<T1->BOOL> is not the end of the generic argument list.
    if form.contains("FUNCTION<") {
        return None;
    }
    let open = form.find('(')?;
    let inner = &form[open + 1..form.rfind(')')?];
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (i, c) in inner.char_indices() {
        match c {
            '[' | '<' => depth += 1,
            ']' | '>' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(inner[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    if !inner.trim().is_empty() {
        parts.push(inner[start..].trim().to_string());
    }
    let unsupported = ["INT32", "UINT32", "UINT64", "FLOAT", "ROUNDING_MODE", "=>"];
    let mut required = Vec::new();
    let mut optional = Vec::new();
    for part in parts {
        let tokens: Vec<&str> = part
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '=')
            .collect();
        if tokens.iter().any(|token| unsupported.contains(token)) || part.contains("=>") {
            return None;
        }
        let part = part.replace("DOUBLE", "FLOAT64");
        if let Some(repeated) = part
            .strip_prefix('[')
            .and_then(|p| p.strip_suffix(", ...]"))
        {
            // `X, [X, ...]` and `[X, ...]` are one repeated argument.
            if required.last() == Some(&repeated.to_string()) {
                required.pop();
            }
            required.push(format!("{repeated}..."));
        } else if let Some(inner) = part.strip_prefix('[').and_then(|p| p.strip_suffix(']')) {
            optional.push(inner.to_string());
        } else {
            required.push(part);
        }
    }
    Some(
        (0..=optional.len())
            .map(|count| {
                required
                    .iter()
                    .cloned()
                    .chain(optional[..count].iter().cloned())
                    .collect()
            })
            .collect(),
    )
}

/// The concrete argument lists of a form of the library, in the terms of GoogleSQL's listing.
fn ours(name: &str, form: &Form) -> Vec<Vec<String>> {
    let signature = &form.signature;
    let mut assignments: Vec<BTreeMap<String, String>> = vec![BTreeMap::new()];
    for (var, set) in &signature.vars {
        let types: Vec<String> = match set.is_empty() {
            true => vec!["T1".to_string()],
            false => set.iter().map(Ty::to_string).collect(),
        };
        assignments = assignments
            .into_iter()
            .flat_map(|assignment| {
                types.iter().map(move |ty| {
                    let mut next = assignment.clone();
                    next.insert(var.clone(), ty.clone());
                    next
                })
            })
            .collect();
    }
    let shift = name.ends_with("_ADD")
        || name.ends_with("_SUB")
        || matches!(name, "GENERATE_DATE_ARRAY" | "GENERATE_TIMESTAMP_ARRAY");
    let mut lists = Vec::new();
    for vars in assignments {
        let show = |ty: &Ty| {
            let mut text = ty.to_string();
            for (var, value) in &vars {
                text = text.replace(&format!("<{var}>"), &format!("<{value}>"));
                if text == *var {
                    text = value.clone();
                }
            }
            match (shift, text.as_str()) {
                (true, "INTERVAL") => "INTERVAL INT64 DATE_TIME_PART".to_string(),
                _ => text,
            }
        };
        let mut required = Vec::new();
        let mut optional = Vec::new();
        for arg in &signature.args {
            if EXTENSIONS
                .iter()
                .any(|(f, param, _)| *f == name && *param == arg.param)
            {
                continue;
            }
            let text = match &arg.accept {
                _ if matches!(name, "BIT_AND" | "BIT_OR" | "BIT_XOR") && arg.param == "mode" => {
                    "BITWISE_AGG_MODE".into()
                }
                Accept::Measure(ty) => format!("MEASURE<{}>", show(ty)),
                Accept::Columns(None) => "COLUMNS".to_string(),
                Accept::Columns(Some(ty)) => format!("COLUMNS<{}>", show(ty)),
                Accept::Value(ty) | Accept::Const(ty)
                    if ty.is_narrow_string()
                        && matches!(name, "ARRAY_FIND" | "ARRAY_OFFSET")
                        && arg.param == "find_mode" =>
                {
                    "ARRAY_FIND_MODE".to_string()
                }
                Accept::Value(ty) | Accept::Const(ty)
                    if ty.is_narrow_string() && name == "ARRAY_SORT" =>
                {
                    arg.param.to_ascii_uppercase()
                }
                Accept::Value(ty) | Accept::Const(ty) if ty.is_narrow_string() => {
                    "STRING".to_string()
                }
                Accept::Value(ty) | Accept::Const(ty) => show(ty),
                Accept::Lambda { .. } => return vec![], // Compared with the full result signature below.
                Accept::Part(_) => "DATE_TIME_PART".to_string(),
            };
            match arg.arity {
                Arity::Required => required.push(text),
                Arity::Optional => optional.push(text),
                Arity::Repeated => required.push(format!("{text}...")),
            }
        }
        for count in 0..=optional.len() {
            lists.push(
                required
                    .iter()
                    .cloned()
                    .chain(optional[..count].iter().cloned())
                    .collect(),
            );
        }
    }
    lists
}

/// The parameters that avenger adds to functions of GoogleSQL, which their forms leave out of the
/// comparison with GoogleSQL's, and why.
const EXTENSIONS: &[(&str, &str, &str)] = &[
    ("FORMAT_DATE", "locale", "the names of another language"),
    ("FORMAT_TIME", "locale", "the names of another language"),
    ("FORMAT_DATETIME", "locale", "the names of another language"),
    (
        "FORMAT_TIMESTAMP",
        "locale",
        "the names of another language",
    ),
    ("PARSE_DATE", "locale", "the names of another language"),
    ("PARSE_TIME", "locale", "the names of another language"),
    ("PARSE_DATETIME", "locale", "the names of another language"),
    ("PARSE_TIMESTAMP", "locale", "the names of another language"),
];

/// The forms of GoogleSQL that the library doesn't map, by function, and why.
#[rustfmt::skip]
const OMITTED: &[(&str, &str, &str)] = &[
    ("REPEAT", "BYTES", "DataFusion's repeat takes strings only"),
    ("LPAD", "BYTES", "DataFusion's lpad takes strings only"),
    ("RPAD", "BYTES", "DataFusion's rpad takes strings only"),
    (
        "REVERSE",
        "BYTES",
        "DataFusion's reverse takes strings only",
    ),
    ("LEFT", "BYTES", "DataFusion's left takes strings only"),
    ("RIGHT", "BYTES", "DataFusion's right takes strings only"),
    (
        "ARRAY_TO_STRING",
        "BYTES",
        "DataFusion's array_to_string takes strings only",
    ),
    ("SUM", "INTERVAL", "DataFusion's sum doesn't add intervals"),
    ("AVG", "INTERVAL", "DataFusion's avg doesn't average intervals"),
    ("STRING_AGG", "BYTES", "DataFusion's string_agg joins strings"),
    ("GENERATE_ARRAY", "NUMERIC", "DataFusion's range generates integers"),
    ("GENERATE_ARRAY", "FLOAT64", "DataFusion's range generates integers"),
    ("LENGTH", "BYTES", "DataFusion's octet_length takes strings"),
    ("LOWER", "BYTES", "the string functions of DataFusion take strings"),
    ("UPPER", "BYTES", "the string functions of DataFusion take strings"),
    ("SUBSTR", "BYTES", "the string functions of DataFusion take strings"),
    ("SUBSTRING", "BYTES", "the string functions of DataFusion take strings"),
    ("TRIM", "BYTES", "the string functions of DataFusion take strings"),
    ("LTRIM", "BYTES", "the string functions of DataFusion take strings"),
    ("RTRIM", "BYTES", "the string functions of DataFusion take strings"),
    ("REPLACE", "BYTES", "the string functions of DataFusion take strings"),
    ("STARTS_WITH", "BYTES", "the string functions of DataFusion take strings"),
    ("ENDS_WITH", "BYTES", "the string functions of DataFusion take strings"),
    ("STRPOS", "BYTES", "the string functions of DataFusion take strings"),
    ("SPLIT", "BYTES", "the string functions of DataFusion take strings"),
    ("REGEXP_CONTAINS", "BYTES", "the regular expressions of DataFusion take strings"),
    ("REGEXP_EXTRACT", "BYTES", "the regular expressions of DataFusion take strings"),
    ("REGEXP_REPLACE", "BYTES", "the regular expressions of DataFusion take strings"),
    ("REGEXP_EXTRACT", "INT64", "the position and the occurrence of a match have no mapping"),
    ("PERCENTILE_CONT", "NUMERIC", "the exact percentiles take FLOAT64 percentiles"),
    ("PERCENTILE_DISC", "NUMERIC", "the exact percentiles take FLOAT64 percentiles"),
];

#[test]
fn the_forms_are_googlesqls() {
    let library = Library::new();
    let mut listing: BTreeMap<String, BTreeSet<Vec<String>>> = BTreeMap::new();
    for line in include_str!("../data/googlesql_forms.txt").lines() {
        let Some((name, form)) = line.split_once('\t') else {
            continue;
        };
        for list in listed(form).into_iter().flatten() {
            listing.entry(name.to_string()).or_default().insert(list);
        }
    }
    let mut failures = Vec::new();
    let mut excused = BTreeSet::new();
    for function in library.functions() {
        if is_avenger(&function.name) {
            continue;
        }
        // BigQuery exposes these aliases. The GoogleSQL evaluator lists only ANY_VALUE.
        if matches!(function.name.as_str(), "MIN_BY" | "MAX_BY") {
            assert_eq!(function.forms.len(), 1);
            let signature = &function.forms[0].signature;
            assert_eq!(signature.args.len(), 2);
            assert_eq!(signature.args[0].accept, Accept::Value(Ty::Var("T".into())));
            assert_eq!(signature.args[1].accept, Accept::Value(Ty::Var("K".into())));
            assert_eq!(signature.result, Ty::Var("T".into()));
            continue;
        }
        // REPLACE_FIELDS has a grammar production for AS paths and no
        // ordinary function signature in Google's function catalog.
        if function.name == "REPLACE_FIELDS" {
            assert_eq!(
                function.signatures()[0].text,
                "REPLACE_FIELDS(input: STRUCT, value AS field.path, ...) -> STRUCT"
            );
            continue;
        }
        // Check full signatures with independent type variables and
        // named arguments in lambda_forms_match_google_sql.
        if matches!(
            function.name.as_str(),
            "ARRAY_ZIP" | "ARRAY_REDUCE" | "APPLY"
        ) {
            continue;
        }
        let theirs = listing.remove(&function.name).unwrap_or_default();
        let mut mine = BTreeSet::new();
        for form in &function.forms {
            for list in ours(&function.name, form) {
                if !theirs.contains(&list) {
                    failures.push(format!(
                        "{}({}): not a form of GoogleSQL",
                        function.name,
                        list.join(", ")
                    ));
                }
                mine.insert(list);
            }
        }
        // The generic form also covers Google's DOUBLE specialization.
        if function.name == "ARRAY_MAX" && mine.contains(&vec!["ARRAY<T1>".to_string()]) {
            mine.insert(vec!["ARRAY<FLOAT64>".to_string()]);
        }
        for list in theirs.difference(&mine) {
            let omitted = OMITTED.iter().position(|(name, ty, _)| {
                *name == function.name && list.iter().any(|arg| arg.contains(ty))
            });
            if let Some(index) = omitted {
                excused.insert(index);
            } else {
                failures.push(format!(
                    "{}({}): a form of GoogleSQL without a mapping or an omission",
                    function.name,
                    list.join(", ")
                ));
            }
        }
    }
    // An extension of a parameter that no form takes is stale.
    for (name, param, _) in EXTENSIONS {
        let takes = (library.get(name).into_iter())
            .flat_map(|function| &function.forms)
            .any(|form| form.signature.args.iter().any(|arg| arg.param == *param));
        if !takes {
            failures.push(format!("{name}({param}): an extension that no form takes"));
        }
    }
    // An omission that excuses no form is stale: the library maps the form now.
    for (index, (name, ty, _)) in OMITTED.iter().enumerate() {
        if !excused.contains(&index) {
            failures.push(format!(
                "{name}({ty}): an omission of a form that the library maps"
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn resolution_picks_googlesqls_form() {
    // GoogleSQL's types of these calls, from `execute_query --mode=analyze`.
    let cases = [
        ("ARRAY_MAX([1.0])", "FLOAT64"),
        ("SQRT(4)", "FLOAT64"),
        ("ROUND(4)", "FLOAT64"),
        ("ROUND(NUMERIC '4.5', 1)", "NUMERIC"),
        ("MOD(NUMERIC '4', 2)", "NUMERIC"),
        ("DATE_TRUNC('2024-05-17', MONTH)", "DATE"),
        ("DATETIME_TRUNC(DATE '2024-01-01', DAY)", "DATETIME"),
        (
            "DATE_DIFF(DATE '2024-01-02', DATETIME '2024-01-01 00:00:00', DAY)",
            "INT64",
        ),
        ("IF(TRUE, 1, 2.5)", "FLOAT64"),
        ("GREATEST(1, NUMERIC '2')", "NUMERIC"),
        ("FORMAT_DATE('%Y', '2024-01-01')", "STRING"),
        ("IF(TRUE, NULL, NULL)", "INT64"),
    ];
    let mut failures = Vec::new();
    for (text, expected) in cases {
        let array = (pass::value(text).await).unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
        let found = avenger_sql::types::googlesql_name(array.data_type());
        if found != expected {
            failures.push(format!("{text}: GoogleSQL {expected}, avenger-sql {found}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn the_reference_renders_each_part_of_an_entry() {
    // The entries of a sample of functions that show each part of an entry: `SAFE.` and notes
    // (SUBSTR), clauses (COUNT), `OVER` (LAG), a date part (DATE_TRUNC), and named, constant
    // and one-of arguments (bin). The docs of each function are in its declaration, and
    // `every_function_is_documented` checks them all.
    let text = reference(&Library::new());
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = manifest.join("tests/output");
    std::fs::create_dir_all(&output).unwrap();
    // The whole reference, for reading.
    std::fs::write(output.join("reference.md"), &text).unwrap();
    let sample: String = ["COUNT", "LAG", "DATE_TRUNC", "SUBSTR", "bin"]
        .iter()
        .map(|name| {
            let header = format!("## `{name}`\n");
            let start = text.find(&header).unwrap_or_else(|| panic!("{name}"));
            let end = (text[start + header.len()..].find("\n## "))
                .map_or(text.len(), |end| start + header.len() + end + 1);
            &text[start..end]
        })
        .collect();
    let baseline = manifest.join("tests/baselines/functions.md");
    let expected = std::fs::read_to_string(&baseline).unwrap_or_default();
    if expected != sample {
        let written = output.join("functions.md");
        std::fs::write(&written, &sample).unwrap();
        panic!(
            "the sample of the reference differs from {}; the new sample is in {}",
            baseline.display(),
            written.display()
        );
    }
}

#[test]
fn lambda_forms_match_google_sql() {
    let library = Library::new();
    let mut actual = vec![];
    for name in [
        "ARRAY_FILTER",
        "ARRAY_TRANSFORM",
        "ARRAY_INCLUDES",
        "ARRAY_FIND",
        "ARRAY_OFFSET",
        "ARRAY_FIND_ALL",
        "ARRAY_OFFSETS",
    ] {
        let f = library.get(name).unwrap();
        for form in &f.forms {
            let [array, body, tail @ ..] = form.signature.args.as_slice() else {
                panic!()
            };
            let Accept::Lambda { params, result } = &body.accept else {
                continue;
            };
            assert_eq!(
                array.accept,
                Accept::Value(Ty::Array(Box::new(Ty::Var("T".into()))))
            );
            let params = if params.len() == 2 {
                "(T1, INT64)"
            } else {
                "T1"
            };
            let mode = match tail {
                [] => "",
                [arg] => {
                    assert_eq!(arg.arity, Arity::Optional);
                    assert_eq!(
                        arg.accept,
                        Accept::Const(Ty::string_enum(["FIRST", "LAST"]))
                    );
                    ", [ARRAY_FIND_MODE]"
                }
                _ => panic!("Unexpected arguments to {name}"),
            };
            let signature = format!(
                "{name}(ARRAY<T1>, FUNCTION<{params}->{result}>{mode}) -> {}",
                form.signature.result
            );
            actual.push(
                signature
                    .replace("<T>", "<T1>")
                    .replace("<U>", "<T2>")
                    .replace("->U>", "->T2>")
                    .replace(" -> T", " -> T1"),
            );
        }
    }
    for form in &library.get("ARRAY_ZIP").unwrap().forms {
        let s = &form.signature;
        let (mode, args) = s.args.split_last().unwrap();
        assert!(mode.named_only && mode.arity == Arity::Optional);
        assert_eq!(mode.param, "mode");
        assert_eq!(
            mode.accept,
            Accept::Const(Ty::string_enum(["STRICT", "TRUNCATE", "PAD"]))
        );
        let mut parts = Vec::new();
        let mut elements = vec![];
        for arg in args {
            assert!(!arg.named_only && arg.arity == Arity::Required);
            match &arg.accept {
                Accept::Value(Ty::Array(t)) => {
                    elements.push(t.to_string());
                    parts.push(format!("ARRAY<{t}>"));
                }
                Accept::Lambda { params, result } => {
                    assert_eq!(arg.param, "transformation");
                    assert_eq!(
                        params.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        elements
                    );
                    parts.push(format!(
                        "[transformation=>]FUNCTION<({})->{result}>",
                        elements.join(", ")
                    ));
                }
                _ => panic!("Unexpected zip argument"),
            }
        }
        actual.push(
            format!(
                "ARRAY_ZIP({}, [mode => ARRAY_ZIP_MODE]) -> {}",
                parts.join(", "),
                s.result
            )
            .replace("->R>", &format!("->T{}>", elements.len() + 1))
            .replace("<R>", &format!("<T{}>", elements.len() + 1)),
        );
    }
    for form in &library.get("ARRAY_REDUCE").unwrap().forms {
        let s = &form.signature;
        let (flag, params) = s.args.split_last().unwrap();
        assert_eq!(flag.param, "ignore_nulls");
        assert_eq!(flag.accept, Accept::Value(Ty::Bool));
        assert!(flag.named_only && flag.arity == Arity::Optional);
        let parts = params
            .iter()
            .map(|arg| {
                assert!(!arg.named_only && arg.arity == Arity::Required);
                match &arg.accept {
                    Accept::Value(ty) => ty.to_string(),
                    Accept::Lambda { params, result } => {
                        let mut names = params
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ");
                        if params.len() != 1 {
                            names = format!("({names})");
                        }
                        format!("FUNCTION<{names}->{result}>")
                    }
                    _ => panic!("Unexpected reduce argument"),
                }
            })
            .collect::<Vec<_>>();
        actual.push(format!(
            "ARRAY_REDUCE({}, [ignore_nulls => BOOL]) -> {}",
            parts.join(", "),
            s.result
        ));
    }
    for form in &library.get("APPLY").unwrap().forms {
        let s = &form.signature;
        let [input, lambda] = s.args.as_slice() else {
            panic!()
        };
        assert!(s
            .args
            .iter()
            .all(|a| !a.named_only && a.arity == Arity::Required));
        let Accept::Value(t) = &input.accept else {
            panic!()
        };
        let Accept::Lambda { params, result } = &lambda.accept else {
            panic!()
        };
        assert_eq!(params.as_slice(), std::slice::from_ref(t));
        actual.push(format!(
            "APPLY({t}, FUNCTION<{t}->{result}>) -> {}",
            s.result
        ));
    }
    let expected = include_str!("../data/googlesql_lambda_forms.txt")
        .lines()
        .collect::<Vec<_>>();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn open_struct_bounds_in_scalar_window_and_aggregate_functions() {
    let query = "
        CREATE TYPE Vec2 AS STRUCT<x FLOAT64, y FLOAT64>;
        CREATE TYPE CircleBody AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64>;
        CREATE TYPE RockBody AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64, angle FLOAT64>;

        CREATE FUNCTION dist_sq(
            a STRUCT<x FLOAT64, y FLOAT64, ...>,
            b STRUCT<x FLOAT64, y FLOAT64, ...>
        ) RETURNS FLOAT64 AS (
            (b.x - a.x) * (b.x - a.x) + (b.y - a.y) * (b.y - a.y)
        );

        CREATE FUNCTION nudge_x<T: INT64 | FLOAT64>(
            p STRUCT<x T, ...>,
            dx T
        ) AS (
            REPLACE_FIELDS(p, p.x + dx AS x)
        );

        CREATE FUNCTION x_or_zero(p STRUCT<x FLOAT64, ...> DEFAULT NULL) RETURNS FLOAT64 AS (
            IF(p IS NULL, 0.0, p.x)
        );

        CREATE FUNCTION forward_nudge(
            b STRUCT<x FLOAT64, y FLOAT64, ...>,
            dx FLOAT64
        ) AS (
            nudge_x(b, dx)
        );

        CREATE FUNCTION delta_x(p STRUCT<x FLOAT64, ...>) OVER w RETURNS FLOAT64 AS (
            p.x - IFNULL(LAG(p.x) OVER w, 0.0)
        );

        CREATE AGGREGATE FUNCTION sum_x(p STRUCT<x FLOAT64, ...>) RETURNS FLOAT64 AS (
            SUM(p.x)
        );

        CREATE AGGREGATE FUNCTION max_x_via_rows(p STRUCT<x FLOAT64, ...>) RETURNS FLOAT64 AS (
            (FROM GROUP ROWS |> AGGREGATE MAX(p.x))
        );

        FROM UNNEST([
            STRUCT(
                1 AS id,
                NEW CircleBody { x: 1.0, y: 2.0, r: 4.0 } AS c,
                NEW RockBody { x: 4.0, y: 6.0, r: 10.0, angle: 0.5 } AS rock
            ),
            STRUCT(
                2 AS id,
                NEW CircleBody { x: 5.0, y: 2.0, r: 4.0 } AS c,
                NEW RockBody { x: 8.0, y: 6.0, r: 10.0, angle: 1.5 } AS rock
            )
        ]) AS row
        |> SELECT row.*
        |> EXTEND
            dist_sq(c, rock) AS d2,
            forward_nudge(rock, 2.0) AS moved,
            x_or_zero() AS z0,
            x_or_zero(c) AS zc,
            delta_x(c) OVER (ORDER BY id) AS dx
        |> AGGREGATE
            MIN(d2) AS d2,
            MAX(moved.x) AS mx,
            MAX(moved.angle) AS ma,
            MIN(z0) AS z0,
            MAX(zc) AS zc,
            MAX(dx) AS dx,
            sum_x(c) AS sx,
            max_x_via_rows(rock) AS mr
    ";
    let text = pass::table_text(query).await;
    assert!(
        text.contains("| 25.0 | 10.0 | 1.5 | 0.0 | 5.0 | 4.0 | 6.0 | 8.0 |"),
        "{text}"
    );
}

#[test]
fn open_struct_function_errors() {
    for (query, expected) in [
        (
            "CREATE FUNCTION bad_read(p STRUCT<x FLOAT64, ...>) AS (p.r);
            FROM one |> SELECT bad_read(STRUCT(1.0 AS x, 5.0 AS r))",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE FUNCTION bad_paren(p STRUCT<x FLOAT64, ...>) AS ((p).r);
            FROM one |> SELECT bad_paren(STRUCT(1.0 AS x, 5.0 AS r))",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE FUNCTION bad_replace(p STRUCT<x FLOAT64, ...>) AS (REPLACE_FIELDS(p, 0.0 AS r));
            FROM one |> SELECT bad_replace(STRUCT(1.0 AS x, 5.0 AS r))",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE FUNCTION bad_after_replace(p STRUCT<x FLOAT64, ...>) AS (REPLACE_FIELDS(p, p.x + 1.0 AS x).r);
            FROM one |> SELECT bad_after_replace(STRUCT(1.0 AS x, 5.0 AS r))",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE FUNCTION need_r(p STRUCT<x FLOAT64, r FLOAT64, ...>) AS (p.r);
            CREATE FUNCTION only_x(p STRUCT<x FLOAT64, ...>) AS (need_r(p));
            FROM one |> SELECT only_x(STRUCT(1.0 AS x, 5.0 AS r))",
            "unable to coerce type STRUCT<x FLOAT64, ...> to expected type STRUCT<x FLOAT64, r FLOAT64, ...>",
        ),
        (
            "CREATE FUNCTION closed_xr(p STRUCT<x FLOAT64, r FLOAT64>) AS (p.r);
            CREATE FUNCTION only_x(p STRUCT<x FLOAT64, ...>) AS (closed_xr(p));
            FROM one |> SELECT only_x(STRUCT(1.0 AS x, 5.0 AS r))",
            "unable to coerce type STRUCT<x FLOAT64, ...> to expected type STRUCT<x FLOAT64, r FLOAT64>",
        ),
        (
            "CREATE AGGREGATE FUNCTION bad_group_rows(p STRUCT<x FLOAT64, ...>) AS (
                (FROM GROUP ROWS |> AGGREGATE MAX(p.r))
            );
            FROM one |> SELECT STRUCT(1.0 AS x, 5.0 AS r) AS s |> AGGREGATE bad_group_rows(s)",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE FUNCTION bad_default(p STRUCT<x FLOAT64, ...> DEFAULT STRUCT(1.0 AS x)) AS (p.x);",
            "Open STRUCT<..., ...> parameters only accept DEFAULT NULL",
        ),
        (
            "CREATE FUNCTION bad_returns(p STRUCT<x FLOAT64, ...>) RETURNS STRUCT<x FLOAT64, ...> AS (p);",
            "Open STRUCT<..., ...> bounds are only valid in SQL input parameters",
        ),
        (
            "CREATE FUNCTION bad_js(p STRUCT<x FLOAT64, ...>) RETURNS FLOAT64 LANGUAGE js AS 'return p.x;';",
            "Open STRUCT<..., ...> bounds are only valid in SQL input parameters",
        ),
    ] {
        let errors = pass::errors(query);
        assert!(
            errors.iter().any(|e| e.0.contains(expected)),
            "expected `{expected}` in {errors:?} for:\n{query}"
        );
    }
}
