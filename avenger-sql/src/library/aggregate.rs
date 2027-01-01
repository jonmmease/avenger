//! The aggregate functions and the window functions.

use std::sync::Arc;

use datafusion::{
    arrow::datatypes::DataType,
    common::ScalarValue,
    functions_aggregate::{
        any_value::any_value_udaf,
        array_agg::array_agg_udaf,
        average::avg_udaf,
        bool_and_or::{bool_and_udaf, bool_or_udaf},
        count::count_udaf,
        min_max::{max_udaf, min_udaf},
        stddev::{stddev_pop_udaf, stddev_udaf},
        string_agg::string_agg_udaf,
        sum::sum_udaf,
        variance::{var_pop_udaf, var_samp_udaf},
    },
    functions_window::{
        cume_dist::cume_dist_udwf,
        lead_lag::{lag_udwf, lead_udwf},
        nth_value::{first_value_udwf, last_value_udwf},
        ntile::ntile_udwf,
        rank::{dense_rank_udwf, percent_rank_udwf, rank_udwf},
        row_number::row_number_udwf,
    },
    logical_expr::{
        expr::NullTreatment, AggregateUDF, Expr, ExprSchemable, WindowFunctionDefinition, WindowUDF,
    },
};

use super::{
    cast, lit_i64, lit_str,
    percentile::{self, Kind},
    Call, CallError, Function, Need, Planned, WindowOrder, Wording,
};

/// The example table of the aggregates, `x` of `[1, 2, 2, 3, NULL]`.
const NUMBERS: &str = "FROM UNNEST([1, 2, 2, 3, NULL]) AS x";

/// The rows of the examples of the spreads of values.
const SPREAD: &str = "FROM UNNEST([1, 3, 5, NULL]) AS x";

/// The rows of the examples of the percentiles.
const SKEWED: &str = "FROM UNNEST([1, 2, 3, 40]) AS x";

/// What the `NULL`s of a percentile do, for the descriptions of `PERCENTILE_CONT` and
/// `PERCENTILE_DISC`.
const PERCENTILE_NULLS: &str = "`IGNORE NULLS`, the default, leaves out the `NULL` values, and `RESPECT NULLS` sorts them before the other values. `NaN` sorts before the numbers.";

/// Where `PERCENTILE_CONT` and `PERCENTILE_DISC` differ from GoogleSQL's.
const PERCENTILE_NOTE: &str = "Takes a `FLOAT64` percentile, but not a `NUMERIC` or `BIGNUMERIC` percentile, which GoogleSQL computes exactly as a decimal.";

/// The parameter of the percentile of `PERCENTILE_CONT` and `PERCENTILE_DISC`.
const PERCENTILE: &str = "The percentile, from 0 to 1, which is one value for the call: a literal, a variable, or a query parameter.";

pub(super) fn functions() -> Vec<Function> {
    vec![
        Function::aggregate("COUNT", "Returns the number of rows, or of the rows whose value is not `NULL`.")
            .worded(Wording::Words("Count of"))
            .description("`COUNT(*)` counts every row of the group, and `COUNT(value)` the rows whose value is not `NULL`. With `DISTINCT`, it counts the distinct values.")
            .param("value", "The value whose rows to count.")
            .form("(value: T) -> INT64 where T: ANY", |call| {
                let arg = match call.star {
                    true => lit_i64(1),
                    false => call.arg(0),
                };
                Ok(aggregate(count_udaf(), vec![arg]))
            })
            .star()
            .distinct()
            .example(&format!("{NUMBERS} |> AGGREGATE COUNT(*) AS row_count, COUNT(x) AS value_count, COUNT(DISTINCT x) AS distinct_count"), "row_count | value_count | distinct_count\n5 | 4 | 3"),
        Function::aggregate("COUNTIF", "Returns the number of rows whose condition is `TRUE`.")
            .param("condition", "The condition of each row. `FALSE` and `NULL` don't count.")
            .form("(condition: BOOL) -> INT64", |call| {
                Ok(Planned::Aggregate {
                    having: None,
                    func: count_udaf(),
                    args: vec![lit_i64(1)],
                    filter: Some(call.arg(0)),
                    result: None,
                })
            })
            .distinct()
            .example(&format!("{NUMBERS} |> AGGREGATE COUNTIF(x > 1) AS n"), "n\n3"),
        unary("SUM", "Returns the sum of the values that are not `NULL`.", "(value: T) -> T where T: INT64 | NUMERIC | BIGNUMERIC | FLOAT64", sum_udaf)
            .worded(Wording::Words("Sum of"))
            .description("Returns `NULL` when the group has no value that isn't `NULL`.")
            .distinct()
            .example(&format!("{NUMBERS} |> AGGREGATE SUM(x) AS total"), "total\n8"),
        unary("AVG", "Returns the mean of the values that are not `NULL`.", "(value: INT64) -> FLOAT64", avg_udaf)
            .worded(Wording::Words("Average of"))
            .keeps_scale()
            .form("(value: T) -> T where T: FLOAT64 | NUMERIC | BIGNUMERIC", |call| {
                Ok(aggregate(avg_udaf(), vec![call.arg(0)]))
            })
            .description("The mean of `INT64` values is a `FLOAT64`. Returns `NULL` when the group has no value that isn't `NULL`.")
            .distinct()
            .example(&format!("{NUMBERS} |> AGGREGATE AVG(x) AS mean"), "mean\n2.0"),
        unary("MIN", "Returns the least of the values that are not `NULL`.", "(value: T) -> T where T: ANY", min_udaf)
            .worded(Wording::Words("Minimum of"))
            .keeps_scale()
            .distinct()
            .example(&format!("{NUMBERS} |> AGGREGATE MIN(x) AS least"), "least\n1"),
        unary("MAX", "Returns the greatest of the values that are not `NULL`.", "(value: T) -> T where T: ANY", max_udaf)
            .worded(Wording::Words("Maximum of"))
            .keeps_scale()
            .distinct()
            .example(&format!("{NUMBERS} |> AGGREGATE MAX(x) AS greatest"), "greatest\n3"),
        masks("BIT_AND","Returns the bits set in every non-null mask.",super::bitwise::Op::And)
            .example(&format!("{NUMBERS} |> AGGREGATE BIT_AND(x) AS common"), "common\n0"),
        masks("BIT_OR","Returns the bits set in any non-null mask.",super::bitwise::Op::Or)
            .example(&format!("{NUMBERS} |> AGGREGATE BIT_OR(x) AS seen"), "seen\n3"),
        masks("BIT_XOR","Returns the bits set in an odd number of non-null masks.",super::bitwise::Op::Xor)
            .example(&format!("{NUMBERS} |> AGGREGATE BIT_XOR(x) AS parity, BIT_XOR(DISTINCT x) AS unique_parity"), "parity | unique_parity\n2 | 0"),
        paired("CORR", "Returns the Pearson correlation of two values.", super::statistics::Statistic::Correlation)
            .description("Ignores a row if either value is `NULL`. Returns `NULL` for fewer than two pairs and NaN for a constant input or a nonfinite pair among two or more pairs.")
            .example("FROM UNNEST([1, 2]) AS x |> AGGREGATE CORR(x, -x) AS r", "r\n-1.0"),
        paired("COVAR_POP", "Returns the population covariance of two values.", super::statistics::Statistic::Population)
            .description("Skips pairs with a `NULL`. Returns `NULL` for no pairs, zero for one finite pair and NaN for a nonfinite pair.")
            .example("FROM UNNEST([1, 3]) AS x |> AGGREGATE COVAR_POP(x, x) AS c", "c\n1.0"),
        paired("COVAR_SAMP", "Returns the sample covariance of two values.", super::statistics::Statistic::Sample)
            .description("Skips pairs with a `NULL`. Returns `NULL` for fewer than two pairs and NaN for a nonfinite pair among two or more pairs.")
            .example("FROM UNNEST([1, 3]) AS x |> AGGREGATE COVAR_SAMP(x, x) AS c", "c\n2.0"),
        spread("STDDEV_SAMP", "Returns the sample standard deviation of the values that are not `NULL`.", stddev_udaf)
            .worded(Wording::Words("Standard deviation of"))
            .example(&format!("{SPREAD} |> AGGREGATE STDDEV_SAMP(x) AS deviation"), "deviation\n2.0"),
        spread("STDDEV", "Returns the sample standard deviation of the values that are not `NULL`, as `STDDEV_SAMP` does.", stddev_udaf)
            .worded(Wording::Words("Standard deviation of"))
            .example(&format!("{SPREAD} |> AGGREGATE STDDEV(x) AS deviation"), "deviation\n2.0"),
        spread("STDDEV_POP", "Returns the population standard deviation of the values that are not `NULL`.", stddev_pop_udaf)
            .worded(Wording::Words("Standard deviation of"))
            .example(&format!("{SPREAD} |> AGGREGATE STDDEV_POP(x) AS deviation"), "deviation\n1.632993161855452"),
        spread("VAR_SAMP", "Returns the sample variance of the values that are not `NULL`.", var_samp_udaf)
            .worded(Wording::Words("Variance of"))
            .example(&format!("{SPREAD} |> AGGREGATE VAR_SAMP(x) AS variance"), "variance\n4.0"),
        spread("VARIANCE", "Returns the sample variance of the values that are not `NULL`, as `VAR_SAMP` does.", var_samp_udaf)
            .worded(Wording::Words("Variance of"))
            .example(&format!("{SPREAD} |> AGGREGATE VARIANCE(x) AS variance"), "variance\n4.0"),
        spread("VAR_POP", "Returns the population variance of the values that are not `NULL`.", var_pop_udaf)
            .worded(Wording::Words("Variance of"))
            .example(&format!("{SPREAD} |> AGGREGATE VAR_POP(x) AS variance"), "variance\n2.6666666666666665"),
        by("MIN_BY", false),
        by("MAX_BY", true),
        unary("ANY_VALUE", "Returns a value of the group, which can be any of them.", "(value: T) -> T where T: ANY", any_value_udaf)
            .keeps_scale()
            .example("FROM UNNEST([7, 7]) AS x |> AGGREGATE ANY_VALUE(x) AS one", "one\n7"),
        Function::aggregate("ARRAY_CONCAT_AGG", "Concatenates arrays across a group or window.")
            .description("Null arrays are skipped. Null elements are kept. With no contributing arrays the result is null. `ORDER BY` orders the arrays. `DISTINCT` removes repeated whole arrays. `LIMIT` counts arrays, including empty ones.")
            .param("array", "The array from each row.")
            .form("(array: ARRAY<T>) -> ARRAY<T> where T: ANY", |call| {
                let mut array = call.arg(0);
                let ty = call.type_of(&array)?;
                let item = super::array::element_field(&ty)
                    .ok_or_else(|| call.error_at(0, "Expected an array"))?;
                if super::array::contains_chart(item) {
                    return Err(call.error_at(0, "ARRAY_CONCAT_AGG cannot concatenate chart values"));
                }
                let target = DataType::List(super::array::decoded_field(item));
                if ty != target {
                    array = cast(array, target);
                }
                Ok(aggregate(array_agg_udaf(), vec![array]))
            })
            .distinct().order_by().limit().safe()
            .note("The implementation collects the group or window frame before applying the limit.")
            .example("FROM UNNEST([1, 2, 3]) AS x |> AGGREGATE ARRAY_CONCAT_AGG([x, x] ORDER BY x LIMIT 2) AS items", "items\n[1, 1, 2, 2]"),
        unary("ARRAY_AGG", "Returns an array of the values of the group.", "(value: T) -> ARRAY<T> where T: ANY", array_agg_udaf)
            .description("`ORDER BY` orders the elements, and `IGNORE NULLS` leaves out the `NULL` values.")
            .distinct()
            .null_treatment()
            .order_by()
            .limit()
            .example(&format!("{NUMBERS} |> AGGREGATE ARRAY_AGG(x IGNORE NULLS ORDER BY x DESC) AS values"), "values\n[3, 2, 2, 1]"),
        Function::aggregate("PERCENTILE_CONT", "Returns the value at a percentile of the values, interpolated between the two values nearest to it.")
            .worded(Wording::Percentile)
            .keeps_scale()
            .description(&format!("The percentile 0.5 gives the median. The percentile falls at the position `percentile * (count - 1)` of the sorted values, from 0, and between two values, the result weighs each by the nearness of the position to it. {PERCENTILE_NULLS} With `RESPECT NULLS`, a position on a `NULL` gives `NULL`, and a position between a `NULL` and a value gives the value. Returns `NULL` when the group has no value. Its `OVER` takes only a `PARTITION BY`."))
            .note(PERCENTILE_NOTE)
            .param("value", "The value of each row.")
            .param("percentile", PERCENTILE)
            .form("(value: FLOAT64, percentile: FLOAT64) -> FLOAT64", |call| {
                let percentile = percentile_arg(call, "PERCENTILE_CONT")?;
                let udaf = percentile::udaf(Kind::Cont, respects_nulls(call));
                Ok(aggregate(udaf, vec![call.arg(0), percentile]))
            })
            .null_treatment()
            .whole_window()
            .example(&format!("{SKEWED} |> AGGREGATE PERCENTILE_CONT(x, 0.5) AS median, PERCENTILE_CONT(x, 0.25) AS lower_quartile"), "median | lower_quartile\n2.5 | 1.75")
            .example("FROM UNNEST([1, 2, NULL, 40]) AS x |> AGGREGATE PERCENTILE_CONT(x, 0.5) AS ignoring, PERCENTILE_CONT(x, 0.5 RESPECT NULLS) AS respecting", "ignoring | respecting\n2.0 | 1.5")
            .example(&format!("{SKEWED} |> EXTEND PERCENTILE_CONT(x, 0.5) OVER () AS median"), "x | median\n1 | 2.5\n2 | 2.5\n3 | 2.5\n40 | 2.5"),
        Function::aggregate("PERCENTILE_DISC", "Returns the first of the sorted values at which the fraction of the values up to it reaches a percentile.")
            .worded(Wording::Percentile)
            .keeps_scale()
            .description(&format!("The result is a value of the group, the one at the position `ceil(percentile * count) - 1` of the sorted values, from 0, and the least value for the percentile 0. It takes values of any type that sorts, and returns a value of their type. {PERCENTILE_NULLS} With `RESPECT NULLS`, a position on a `NULL` gives `NULL`. Returns `NULL` when the group has no value. Its `OVER` takes only a `PARTITION BY`."))
            .note(PERCENTILE_NOTE)
            .param("value", "The value of each row.")
            .param("percentile", PERCENTILE)
            .form("(value: T, percentile: FLOAT64) -> T where T: ANY", |call| {
                call.key("T")?;
                let percentile = percentile_arg(call, "PERCENTILE_DISC")?;
                let udaf = percentile::udaf(Kind::Disc, respects_nulls(call));
                Ok(aggregate(udaf, vec![call.arg(0), percentile]))
            })
            .null_treatment()
            .whole_window()
            .example(&format!("{SKEWED} |> AGGREGATE PERCENTILE_DISC(x, 0.5) AS median, PERCENTILE_DISC(x, 0.25) AS lower_quartile"), "median | lower_quartile\n2 | 1")
            .example("FROM UNNEST(['b', 'a', 'c']) AS s |> AGGREGATE PERCENTILE_DISC(s, 0.5) AS median", "median\n'b'")
            .example(&format!("{SKEWED} |> EXTEND PERCENTILE_DISC(x, 0.5) OVER () AS median"), "x | median\n1 | 2\n2 | 2\n3 | 2\n40 | 2"),
        Function::aggregate("GROUPING", "Returns whether a group expression is aggregated over in a row of grouping sets.")
            .description("In an aggregate with `ROLLUP`, `CUBE` or `GROUPING SETS`, returns 1 for a row whose grouping set leaves the expression out, so its value is `NULL` for all its values, and 0 for a row grouped by it.")
            .param("groupby_expression", "An expression of the `GROUP BY`.")
            .form("(groupby_expression: T) -> INT64 where T: ANY", |call| {
                Ok(aggregate(
                    datafusion::functions_aggregate::grouping::grouping_udaf(),
                    vec![call.arg(0)],
                ))
            })
            .example(&format!("{NUMBERS} |> AGGREGATE COUNT(*) AS n, GROUPING(x) AS g GROUP BY ROLLUP(x) |> WHERE g = 1"), "x | n | g\nNULL | 5 | 1")
            .without_window()
            .without_group_by(),
        unary("LOGICAL_AND", "Returns whether every value that is not `NULL` is `TRUE`.", "(value: BOOL) -> BOOL", bool_and_udaf)
            .example(&format!("{NUMBERS} |> AGGREGATE LOGICAL_AND(x > 0) AS all_positive"), "all_positive\nTRUE"),
        unary("LOGICAL_OR", "Returns whether any value is `TRUE`.", "(value: BOOL) -> BOOL", bool_or_udaf)
            .example(&format!("{NUMBERS} |> AGGREGATE LOGICAL_OR(x > 2) AS any_above_2"), "any_above_2\nTRUE"),
        Function::aggregate("STRING_AGG", "Joins the strings of the group into one, with a delimiter between them.")
            .description("`ORDER BY` orders the strings. Returns `NULL` when the group has no string that isn't `NULL`.")
            .param("value", "The string of each row. A `NULL` value is left out.")
            .param("delimiter", "The string between two values, a constant. When omitted, `','`.")
            .form("(value: STRING[, delimiter: CONST STRING]) -> STRING", |call| {
                let delimiter = call.value(1).cloned().unwrap_or_else(|| lit_str(","));
                Ok(aggregate(string_agg_udaf(), vec![call.arg(0), delimiter]))
            })
            .distinct()
            .order_by()
            .limit()
            .example("FROM UNNEST(['b', 'a', 'c']) AS s |> AGGREGATE STRING_AGG(s, '-' ORDER BY s) AS joined", "joined\n'a-b-c'"),
    ]
}

/// The example of the window functions, `x` of `[1, 2, 2, 3]`, in the order of `x`.
const TIES: &str = "FROM UNNEST([1, 2, 2, 3]) AS x";
const DISTINCT: &str = "FROM UNNEST([1, 2, 3, 4]) AS x";

pub(super) fn window_functions() -> Vec<Function> {
    let functions = vec![
        nullary("ROW_NUMBER", "Returns the number of each row in its window, from 1.", Need::Allowed, "INT64", row_number_udwf)
            .description("Rows that tie in the window's order take distinct numbers, in an order that isn't fixed.")
            .example(&format!("{TIES} |> EXTEND ROW_NUMBER() OVER (ORDER BY x) AS n"), "x | n\n1 | 1\n2 | 2\n2 | 3\n3 | 4"),
        nullary("RANK", "Returns the rank of each row in its window, from 1, with gaps after ties.", Need::Required, "INT64", rank_udwf)
            .description("Rows that tie take one rank, and the next rank skips the tied rows.")
            .example(&format!("{TIES} |> EXTEND RANK() OVER (ORDER BY x) AS rank"), "x | rank\n1 | 1\n2 | 2\n2 | 2\n3 | 4"),
        nullary("DENSE_RANK", "Returns the rank of each row in its window, from 1, without gaps after ties.", Need::Required, "INT64", dense_rank_udwf)
            .example(&format!("{TIES} |> EXTEND DENSE_RANK() OVER (ORDER BY x) AS rank"), "x | rank\n1 | 1\n2 | 2\n2 | 2\n3 | 3"),
        nullary("PERCENT_RANK", "Returns the rank of each row as a fraction of its window, from 0 to 1.", Need::Required, "FLOAT64", percent_rank_udwf)
            .description("The fraction is `(rank - 1) / (rows - 1)`, and 0 for a window of one row.")
            .example(&format!("{TIES} |> EXTEND PERCENT_RANK() OVER (ORDER BY x) AS fraction"), "x | fraction\n1 | 0.0\n2 | 0.3333333333333333\n2 | 0.3333333333333333\n3 | 1.0"),
        nullary("CUME_DIST", "Returns the fraction of the rows of its window that come before each row or tie with it.", Need::Required, "FLOAT64", cume_dist_udwf)
            .example(&format!("{TIES} |> EXTEND CUME_DIST() OVER (ORDER BY x) AS fraction"), "x | fraction\n1 | 0.25\n2 | 0.75\n2 | 0.75\n3 | 1.0"),
        Function::window("NTILE", "Divides the rows of each window into buckets, and returns the bucket of each row, from 1.", Need::Required, false)
            .description("The buckets differ in size by at most one row, and the first buckets take the extra rows.")
            .param("buckets", "The number of buckets, which is positive.")
            .form("(buckets: INT64) -> INT64", |call| Ok(window(ntile_udwf(), vec![one_value(call, 0, "NTILE")?])))
            .example(&format!("{TIES} |> EXTEND NTILE(2) OVER (ORDER BY x) AS bucket"), "x | bucket\n1 | 1\n2 | 1\n2 | 2\n3 | 2"),
        lag_lead("LAG", "Returns the value of a row before each row in its window.", "before", lag_udwf)
            .keeps_scale()
            .example(&format!("{DISTINCT} |> EXTEND LAG(x) OVER (ORDER BY x) AS previous"), "x | previous\n1 | NULL\n2 | 1\n3 | 2\n4 | 3")
            .example(&format!("{DISTINCT} |> EXTEND LAG(x, 2, 0) OVER (ORDER BY x) AS two_before"), "x | two_before\n1 | 0\n2 | 0\n3 | 1\n4 | 2"),
        lag_lead("LEAD", "Returns the value of a row after each row in its window.", "after", lead_udwf)
            .keeps_scale()
            .example(&format!("{DISTINCT} |> EXTEND LEAD(x, 1, 0) OVER (ORDER BY x) AS next"), "x | next\n1 | 2\n2 | 3\n3 | 4\n4 | 0"),
        Function::window("FIRST_VALUE", "Returns the value of the first row of each row's window frame.", Need::Required, true)
            .keeps_scale()
            .description("`IGNORE NULLS` returns the first value that isn't `NULL`.")
            .param("value", "The value of each row.")
            .form("(value: T) -> T where T: ANY", |call| Ok(window(first_value_udwf(), vec![call.arg(0)])))
            .null_treatment()
            .example(&format!("{DISTINCT} |> EXTEND FIRST_VALUE(x) OVER (ORDER BY x) AS first"), "x | first\n1 | 1\n2 | 1\n3 | 1\n4 | 1"),
        Function::window("NTH_VALUE", "Returns the value at a given position in the ordered frame.", Need::Required, true)
            .keeps_scale()
            .description("Positions start at 1. Counts `NULL` values unless you write `IGNORE NULLS`. A frame with too few values gives `NULL`.")
            .param("value", "The value of each row.")
            .param("position", "A positive integer literal or a bound value shared by all rows.")
            .form("(value: T, position: INT64) -> T where T: ANY", |call| {
                let position=call.arg(1);
                match &position{
                    Expr::Literal(ScalarValue::Int64(None),_)=>return Err(call.error_at(1,"Argument 2 to NTH_VALUE must be non-NULL")),
                    Expr::Literal(ScalarValue::Int64(Some(n)),_) if *n<=0=>return Err(call.error_at(1,"Argument 2 to NTH_VALUE must be at least 1")),
                    _=>{}
                }
                Ok(window(super::nth::function(), vec![call.arg(0),position]))
            })
            .safe().null_treatment()
            .example(&format!("{DISTINCT} |> EXTEND NTH_VALUE(x, 2) OVER (ORDER BY x) AS second"), "x | second\n1 | NULL\n2 | 2\n3 | 2\n4 | 2"),
        Function::window("LAST_VALUE", "Returns the value of the last row of each row's window frame.", Need::Required, true)
            .keeps_scale()
            .description("With an `ORDER BY` and no frame, the frame ends at the row and its ties, so the last value is the row's own. `IGNORE NULLS` returns the last value that isn't `NULL`.")
            .param("value", "The value of each row.")
            .form("(value: T) -> T where T: ANY", |call| Ok(window(last_value_udwf(), vec![call.arg(0)])))
            .null_treatment()
            .example(&format!("{DISTINCT} |> EXTEND LAST_VALUE(x) OVER (ORDER BY x) AS last"), "x | last\n1 | 1\n2 | 2\n3 | 3\n4 | 4"),
    ];
    // The order that each reads, for the default orders of a mark call's windows.
    (functions.into_iter())
        .map(|function| {
            let order = match function.name.as_str() {
                "ROW_NUMBER" | "NTILE" | "LAG" | "LEAD" | "FIRST_VALUE" | "LAST_VALUE"
                | "NTH_VALUE" => WindowOrder::Rows,
                "RANK" | "DENSE_RANK" | "PERCENT_RANK" | "CUME_DIST" => WindowOrder::Peers,
                _ => WindowOrder::None,
            };
            function.reads_order(order)
        })
        .collect()
}

/// The argument at `index` of a call of `function`, which takes one value for the whole call, as
/// GoogleSQL's `LAG` takes its offset: a literal, a variable, or a query parameter.
fn one_value(call: &Call, index: usize, function: &str) -> Result<Expr, CallError> {
    fn fixed(expr: &Expr) -> bool {
        match expr {
            Expr::Literal(..) | Expr::Placeholder(_) => true,
            Expr::Cast(cast) => fixed(&cast.expr),
            Expr::TryCast(cast) => fixed(&cast.expr),
            Expr::Negative(expr) => fixed(expr),
            // An array or a struct literal, which the analysis plans as a constructor.
            Expr::ScalarFunction(function) => {
                matches!(function.name(), "make_array" | "struct" | "named_struct")
                    && function.args.iter().all(fixed)
            }
            _ => false,
        }
    }
    let value = call.arg(index);
    if !fixed(&value) {
        return Err(call.error_at(
            index,
            format!(
                "Argument {} to {function} takes one value for the call: a literal, a variable, a query parameter, or a NOT AGGREGATE parameter of a window function",
                index + 1
            ),
        ));
    }
    Ok(value)
}

/// The percentile of a call of `function`, its second argument: one value for the call, which is
/// not `NULL` and is from 0 to 1 when it is a literal. A variable or a query parameter takes the
/// same checks when the plan runs.
fn percentile_arg(call: &Call, function: &str) -> Result<Expr, CallError> {
    /// The value of a literal, through its casts.
    fn literal(expr: &Expr) -> Option<Option<f64>> {
        match expr {
            Expr::Literal(value, _) => match value.cast_to(&DataType::Float64).ok()? {
                ScalarValue::Float64(value) => Some(value),
                _ => None,
            },
            Expr::Cast(cast) => literal(&cast.expr),
            Expr::TryCast(cast) => literal(&cast.expr),
            Expr::Negative(expr) => literal(expr).map(|value| value.map(|value| -value)),
            _ => None,
        }
    }
    let value = one_value(call, 1, function)?;
    // A decimal percentile, which the form casts to a float.
    if let Expr::Cast(cast) = &value {
        // decimal::to_float goes through text to avoid double rounding.
        let source = match cast.expr.as_ref() {
            Expr::Cast(inner) if inner.field.data_type() == &DataType::Utf8 => &inner.expr,
            _ => &cast.expr,
        };
        if call.type_of(source)?.is_decimal() {
            return Err(call.error_at(
                1,
                format!("{function} takes a FLOAT64 percentile, not a NUMERIC or BIGNUMERIC percentile: write it as a FLOAT64"),
            ));
        }
    }
    match literal(&value) {
        Some(None) => Err(call.error_at(1, format!("Argument 2 to {function} must be non-NULL"))),
        Some(Some(percentile)) if !(0.0..=1.0).contains(&percentile) => Err(call.error_at(
            1,
            format!("Argument 2 to {function} must be between 0 and 1"),
        )),
        _ => Ok(value),
    }
}

/// Whether a call writes `RESPECT NULLS`, where a percentile leaves the `NULL`s out by default.
fn respects_nulls(call: &Call) -> bool {
    call.nulls == Some(NullTreatment::RespectNulls)
}

/// `LAG(value [, offset [, default_value]])` or `LEAD`.
fn lag_lead(
    name: &'static str,
    summary: &str,
    side: &str,
    udwf: fn() -> Arc<WindowUDF>,
) -> Function {
    Function::window(name, summary, Need::Required, false)
        .param("value", "The value of the row.")
        .param(
            "offset",
            &format!(
                "How many rows {side} the row to read, which is not negative. When omitted, 1."
            ),
        )
        .param(
            "default_value",
            "The result when no row is that far from the row. When omitted, `NULL`.",
        )
        .form(
            "(value: T[, offset: INT64][, default_value: T]) -> T where T: ANY",
            move |call| {
                let mut args = vec![call.arg(0)];
                for index in [1, 2] {
                    if call.value(index).is_some() {
                        one_value(call, index, name)?;
                    }
                }
                match (call.value(1), call.value(2)) {
                    (Some(offset), Some(default)) => args.extend([offset.clone(), default.clone()]),
                    (Some(offset), None) => args.push(offset.clone()),
                    (None, Some(default)) => args.extend([lit_i64(1), default.clone()]),
                    (None, None) => {}
                }
                Ok(window(udwf(), args))
            },
        )
}

fn by(name: &str, max: bool) -> Function {
    let (direction, extreme, example) = if max {
        ("largest", "MAX", "last")
    } else {
        ("smallest", "MIN", "first")
    };
    Function::aggregate(name, &format!("Returns a value from a row with the {direction} key."))
        .param("value", "The value to return from the selected row.")
        .param("key", "An orderable value that selects the row.")
        .form("(value: T, key: K) -> T where T: ANY, K: ANY", move |call| {
            call.key("K")?;
            let key = call.arg(1);
            let (_, field) = key.to_field(call.context.schema)?;
            if crate::functions::composition::is_chart(&field)
                || matches!(super::Ty::of_arrow(field.data_type()), Some(super::Ty::Struct(_) | super::Ty::Array(_)))
            {
                return Err(call.error_at(1, "The key must be an orderable scalar"));
            }
            Ok(Planned::Aggregate {
                func: any_value_udaf(),
                args: vec![call.arg(0)],
                having: Some(super::Having { max, key }),
                filter: None,
                result: None,
            })
        })
        .without_window()
        .keeps_scale()
        .description(&format!("Equivalent to `ANY_VALUE(value HAVING {extreme} key)`. Avenger applies an optional `WHERE` condition before comparing keys. Null keys do not participate. An empty group, all-null keys or a NaN key gives `NULL`. Ties can return any non-null value among the winning rows, or `NULL` if all their values are null."))
        .example(&format!("FROM UNNEST([STRUCT('first' AS k, 1 AS seq), STRUCT('last', 2)]) AS cmd |> AGGREGATE {name}(cmd.k, cmd.seq) AS event"), &format!("event\n'{example}'"))
}

fn aggregate(func: Arc<AggregateUDF>, args: Vec<Expr>) -> Planned {
    Planned::Aggregate {
        having: None,
        func,
        args,
        filter: None,
        result: None,
    }
}

fn window(func: Arc<WindowUDF>, args: Vec<Expr>) -> Planned {
    Planned::Window {
        func: WindowFunctionDefinition::WindowUDF(func),
        args,
        result: None,
    }
}

fn masks(name: &str, summary: &str, op: super::bitwise::Op) -> Function {
    Function::aggregate(name, summary)
        .description(
            "Returns `NULL` for no non-null values. `DISTINCT` counts each input mask once.",
        )
        .param("value", "A signed 64-bit mask or a byte string.")
        .param("mode", "For byte strings, 'STRICT' (the default) requires equal lengths. 'PAD' pads shorter inputs on the right with zeros.")
        .form("(value: INT64) -> INT64", move |call| {
            Ok(aggregate(op.integer(), vec![call.arg(0)]))
        })
        .form("(value: BYTES[, mode => CONST 'STRICT' | 'PAD']) -> BYTES",move |call| {
            Ok(aggregate(super::bitwise::bytes::udaf(op),vec![call.arg(0)]))
        })
        .distinct()
        .safe()
}

fn paired(name: &str, summary: &str, kind: super::statistics::Statistic) -> Function {
    Function::aggregate(name, summary)
        .param("x", "The first number of each pair.")
        .param("y", "The second number of each pair.")
        .form(
            "(x: T, y: T) -> FLOAT64 where T: FLOAT64 | NUMERIC | BIGNUMERIC",
            move |call| {
                Ok(aggregate(
                    kind.udaf(call.safe),
                    vec![call.arg(0), call.arg(1)],
                ))
            },
        )
        .safe()
}

/// An aggregate of the spread of the values of a group, a `FLOAT64` of numbers of any type, which
/// takes `DISTINCT` and `OVER`.
fn spread(name: &str, summary: &str, udaf: fn() -> Arc<AggregateUDF>) -> Function {
    Function::aggregate(name, summary)
        .param("value", "The value of each row.")
        .form(
            "(value: T) -> FLOAT64 where T: FLOAT64 | NUMERIC | BIGNUMERIC",
            move |call| {
                Ok(aggregate(
                    udaf(),
                    vec![cast(call.arg(0), DataType::Float64)],
                ))
            },
        )
        .description("The sample statistics are `NULL` for a group of fewer than two values, and the population statistics for a group without values.")
        .distinct()
}

/// An aggregate of one value, of the form `declaration`.
fn unary(
    name: &str,
    summary: &str,
    declaration: &str,
    udaf: fn() -> Arc<AggregateUDF>,
) -> Function {
    let extreme = matches!(name, "MIN" | "MAX");
    Function::aggregate(name, summary)
        .param("value", "The value of each row.")
        .form(declaration, move |call| {
            if extreme {
                call.key("T")?;
            }
            Ok(aggregate(udaf(), vec![call.arg(0)]))
        })
}

/// A window function of no arguments and the result type `result`, whose `OVER` takes an
/// `ORDER BY` as `order_by` says. The ranks are `INT64` values in GoogleSQL, where DataFusion's
/// are `UInt64`, and the type of the form's result gives the cast.
fn nullary(
    name: &str,
    summary: &str,
    order_by: Need,
    result: &str,
    udwf: fn() -> Arc<WindowUDF>,
) -> Function {
    Function::window(name, summary, order_by, false).form(&format!("() -> {result}"), move |_| {
        Ok(window(udwf(), vec![]))
    })
}
