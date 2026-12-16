//! The array functions, and the subscripts of arrays.

use datafusion::{
    arrow::datatypes::DataType,
    functions_nested::expr_fn as nested,
    logical_expr::{expr::ScalarFunction, Expr},
};

use super::{cast, lit_i64, Function};
pub(crate) mod concat;
mod distinct;
pub(crate) mod fold;
mod kernel;
pub(crate) mod lambda;
mod reduce;
pub(crate) mod sort;
pub(crate) mod zip;
pub(super) use kernel::Kernel;
pub(crate) use kernel::{decoded_field, element_field, Op};

pub(crate) fn contains_chart(field: &datafusion::arrow::datatypes::Field) -> bool {
    if crate::functions::composition::is_chart(field) {
        return true;
    }
    match field.data_type() {
        DataType::Struct(fields) => fields.iter().any(|child| contains_chart(child)),
        ty => element_field(ty).is_some_and(|child| contains_chart(child)),
    }
}

impl Function {
    fn predicate_search(self, op: lambda::Operation) -> Self {
        self.array_lambda(op, false)
            .param("predicate", "Write `x -> condition`. The predicate sees every element, including nulls. Only `TRUE` matches.")
            .note("The predicate runs across the whole array, including elements after a match. Use a scalar expression without subqueries, aggregates or window functions. `SAFE.` returns `NULL` for the affected array on a predicate value error. Errors in the input array still propagate.")
    }

    fn array_lambda(mut self, op: lambda::Operation, indexed: bool) -> Self {
        use super::{Accept, Arity, Form, FormArg, Mapping, Signature, Ty};
        use lambda::Operation::*;
        let array = Ty::Array(Box::new(Ty::Var("T".into())));
        let mut vars = vec![("T".into(), vec![])];
        let (name, body, result) = match op {
            Filter => ("predicate", Ty::Bool, array.clone()),
            Includes => ("predicate", Ty::Bool, Ty::Bool),
            Find => ("predicate", Ty::Bool, Ty::Var("T".into())),
            Offset => ("predicate", Ty::Bool, Ty::Int64),
            Offsets => ("predicate", Ty::Bool, Ty::Array(Box::new(Ty::Int64))),
            Transform => {
                vars.push(("U".into(), vec![]));
                let u = Ty::Var("U".into());
                ("transform", u.clone(), Ty::Array(Box::new(u)))
            }
        };
        let required = |param: &str, accept| FormArg {
            param: param.into(),
            accept,
            arity: Arity::Required,
            named_only: false,
            writes: false,
        };
        let mut args = vec![
            required("array", Accept::Value(array)),
            required(
                name,
                Accept::Lambda {
                    params: if indexed {
                        vec![Ty::Var("T".into()), Ty::Int64]
                    } else {
                        vec![Ty::Var("T".into())]
                    },
                    result: body,
                },
            ),
        ];
        if op.has_mode() {
            // Both forms take the value overload's optional find_mode.
            args.push(self.forms[0].signature.args[2].clone());
        }
        self.forms.push(Form {
            signature: Signature { args, vars, result },
            mapping: Mapping::Lambda(op),
        });
        self
    }
}

pub(super) fn functions() -> Vec<Function> {
    vec![
        fold::function(),
        sort::function(),
        zip::function(),
        Function::scalar("ARRAY_DISTINCT", "Keeps the first occurrence of each value in the original order.")
            .description("Null elements form one group, as do NaNs and the two signs of zero. A null array gives null. Interval keys must belong to one interval family.")
            .param("array", "The array to deduplicate.")
            .form("(array: ARRAY<T>) -> ARRAY<T> where T: ANY", |call| Op::Distinct.plan(call))
            .safe()
            .example("ARRAY_DISTINCT([3, NULL, 1, 3, NULL])", "[3, NULL, 1]"),
        Function::scalar("ARRAY_IS_DISTINCT", "Returns true if each value occurs at most once.")
            .description("Uses the same groups as `ARRAY_DISTINCT`. An empty array gives true. A null array gives null.")
            .param("array", "The array to check.")
            .form("(array: ARRAY<T>) -> BOOL where T: ANY", |call| Op::IsDistinct.plan(call))
            .safe()
            .example("ARRAY_IS_DISTINCT([NULL, 1, NULL])", "FALSE"),
        Function::scalar("ARRAY_LENGTH", "Returns the number of elements of an array.")
            .description("Returns `NULL` for a `NULL` array.")
            .param("value", "The array.")
            .form("(value: ARRAY<T>) -> INT64 where T: ANY", |call| {
                Ok(cast(nested::cardinality(call.arg(0)), DataType::Int64))
            })
            .safe()
            .example("ARRAY_LENGTH([1, 2, 3])", "3"),
        Function::scalar("ARRAY_CONCAT", "Joins arrays into one.")
            .description("A null array gives `NULL`. Empty arrays contribute no elements. Null elements keep their positions.")
            .param("arrays", "The arrays, of one element type, in order.")
            .form("(arrays: ARRAY<T>...) -> ARRAY<T> where T: ANY", |call| {
                let arrays = call.rest();
                if arrays.is_empty() {
                    return Err(super::CallError::call("ARRAY_CONCAT requires at least one array"));
                }
                Ok(concat::ARRAY_CONCAT.call(arrays))
            })
            .safe()
            .example("ARRAY_CONCAT([1, 2], [3])", "[1, 2, 3]"),
        Function::scalar("ARRAY_REVERSE", "Returns the elements of an array in reverse order.")
            .param("value", "The array.")
            .form("(value: ARRAY<T>) -> ARRAY<T> where T: ANY", |call| {
                Ok(nested::array_reverse(call.arg(0)))
            })
            .safe()
            .example("ARRAY_REVERSE([1, 2, 3])", "[3, 2, 1]"),
        Function::scalar("ARRAY_FIRST", "Returns the first element.")
            .description("An empty array raises an error. Use `SAFE.` to get `NULL` for an empty array. A null array or endpoint gives `NULL`.")
            .param("array", "The input array.")
            .form("(array: ARRAY<T>) -> T where T: ANY", |call| Op::First.plan(call))
            .safe()
            .example("ARRAY_FIRST([4, 8])", "4"),
        Function::scalar("ARRAY_LAST", "Returns the last element.")
            .description("An empty array raises an error. Use `SAFE.` to get `NULL` for an empty array. A null array or endpoint gives `NULL`.")
            .param("array", "The input array.")
            .form("(array: ARRAY<T>) -> T where T: ANY", |call| Op::Last.plan(call))
            .safe()
            .example("ARRAY_LAST([4, 8])", "8"),
        Function::scalar("ARRAY_SLICE", "Returns the elements between two zero-based offsets, including both ends.")
            .description("Negative offsets count from the end. Only elements inside the array are returned. A null argument gives `NULL`.")
            .param("array", "The input array.")
            .param("start_offset", "The first offset to include.").param("end_offset", "The last offset to include.")
            .form("(array: ARRAY<T>, start_offset: INT64, end_offset: INT64) -> ARRAY<T> where T: ANY", |call| Op::Slice.plan(call))
            .safe()
            .example("ARRAY_SLICE([4, 8, 3], 1, -1)", "[8, 3]"),
        Function::scalar("ARRAY_FIRST_N", "Keeps the first `n` elements.")
            .description("A count above the length uses the whole array. A negative count raises an error. A null argument gives `NULL`.")
            .param("array", "The input array.")
            .param("n", "The number of elements.")
            .form("(array: ARRAY<T>, n: INT64) -> ARRAY<T> where T: ANY", |call| Op::FirstN.plan(call))
            .safe()
            .example("ARRAY_FIRST_N([4, 8, 3], 2)", "[4, 8]"),
        Function::scalar("ARRAY_LAST_N", "Keeps the last `n` elements.")
            .description("A count above the length uses the whole array. A negative count raises an error. A null argument gives `NULL`.")
            .param("array", "The input array.")
            .param("n", "The number of elements.")
            .form("(array: ARRAY<T>, n: INT64) -> ARRAY<T> where T: ANY", |call| Op::LastN.plan(call))
            .safe()
            .example("ARRAY_LAST_N([4, 8, 3], 2)", "[8, 3]"),
        Function::scalar("ARRAY_REMOVE_FIRST_N", "Removes the first `n` elements.")
            .description("A count above the length uses the whole array. A negative count raises an error. A null argument gives `NULL`.")
            .param("array", "The input array.")
            .param("n", "The number of elements.")
            .form("(array: ARRAY<T>, n: INT64) -> ARRAY<T> where T: ANY", |call| Op::RemoveFirstN.plan(call))
            .safe()
            .example("ARRAY_REMOVE_FIRST_N([4, 8, 3], 2)", "[3]"),
        Function::scalar("ARRAY_REMOVE_LAST_N", "Removes the last `n` elements.")
            .description("A count above the length uses the whole array. A negative count raises an error. A null argument gives `NULL`.")
            .param("array", "The input array.")
            .param("n", "The number of elements.")
            .form("(array: ARRAY<T>, n: INT64) -> ARRAY<T> where T: ANY", |call| Op::RemoveLastN.plan(call))
            .safe()
            .example("ARRAY_REMOVE_LAST_N([4, 8, 3], 2)", "[4]"),
        Function::scalar("ARRAY_FILTER", "Keeps the elements for which a predicate returns true.")
            .description("The result preserves order and duplicates. A null predicate result drops the element. A null array gives `NULL`.")
            .param("array", "The input array.")
            .param("predicate", "Write `x -> condition` or `(x, i) -> condition`. The predicate sees null elements and the optional zero-based index in the original array.")
            .note("`SAFE.` returns `NULL` for the affected array if the lambda raises a value error. It does not catch errors in the array argument. The body must be a scalar expression without subqueries, aggregates or window functions.")
            .array_lambda(lambda::Operation::Filter, false)
            .array_lambda(lambda::Operation::Filter, true)
            .safe()
            .example("ARRAY_FILTER([4, NULL, 8], x -> x > 4)", "[8]"),
        Function::scalar("ARRAY_TRANSFORM", "Applies an expression to each element in order.")
            .description("The result has one element per input element, including nulls. A null array gives `NULL`. The expression can return a struct but cannot return an array directly.")
            .param("array", "The input array.")
            .param("transform", "Write `x -> expression` or `(x, i) -> expression`. The optional index starts at zero.")
            .note("`SAFE.` returns `NULL` for the affected array if the lambda raises a value error. It does not catch errors in the array argument. The body must be a scalar expression without subqueries, aggregates or window functions.")
            .array_lambda(lambda::Operation::Transform, false)
            .array_lambda(lambda::Operation::Transform, true)
            .safe()
            .example("ARRAY_TRANSFORM([4, 8], (x, i) -> x + i)", "[4, 9]"),
        Function::scalar("ARRAY_INCLUDES", "Tests for an equal element or a true predicate.")
            .description("A null array gives `NULL`. An empty array gives `FALSE`. A null search value gives `NULL` and null elements never equal a value. A predicate sees null elements and stops at the first true result.")
            .param("array", "The input array.")
            .param("value", "The value to find.")
            .param("predicate", "Write `x -> condition`. A null result does not match.")
            .form("(array: ARRAY<T>, value: T) -> BOOL where T: ANY", |call| Op::Includes.plan(call))
            .note("`SAFE.` returns `NULL` for the affected array if the lambda raises a value error. It does not catch errors in the array argument. The body must be a scalar expression without subqueries, aggregates or window functions.")
            .array_lambda(lambda::Operation::Includes, false)
            .example("ARRAY_INCLUDES([4, NULL], x -> x IS NULL)", "TRUE")
            .safe()
            .example("ARRAY_INCLUDES([4, NULL], 3)", "FALSE"),
        Function::scalar("ARRAY_INCLUDES_ANY", "Tests whether the arrays have a matching pair of elements.")
            .description("A null argument gives `NULL`. Null elements never match. An empty array gives `FALSE`.")
            .param("array", "The input array.")
            .param("search_values","The values to look for.")
            .form("(array: ARRAY<T>, search_values: ARRAY<T>) -> BOOL where T: ANY", |call| Op::Any.plan(call))
            .safe()
            .example("ARRAY_INCLUDES_ANY([4, 8], [8, 3])", "TRUE"),
        Function::scalar("ARRAY_INCLUDES_ALL", "Tests whether each search value equals an element of the first array.")
            .description("A null argument gives `NULL`. Null elements never match. An empty search array gives `TRUE`. Repeated values can use the same match.")
            .param("array", "The input array.")
            .param("search_values","The values to look for.")
            .form("(array: ARRAY<T>, search_values: ARRAY<T>) -> BOOL where T: ANY", |call| Op::All.plan(call))
            .safe()
            .example("ARRAY_INCLUDES_ALL([4, 8], [8, 8])", "TRUE"),
        Function::scalar("ARRAY_FIND", "Returns the first or last matching element.")
            .description("A null array or search value gives `NULL`. A value search skips null elements. A missing match gives `NULL`.")
            .param("array", "The input array.")
            .param("value", "The value to find.").param("find_mode", "Use `'FIRST'` (the default) or `'LAST'`. The integer literals 1 and 2 have the same meanings. An explicit `NULL` returns `NULL` without running the predicate.")
            .form("(array: ARRAY<T>, value: T[, find_mode: ONEOF('FIRST', 'LAST')]) -> T where T: ANY", |call| Op::Find.plan(call))
            .predicate_search(lambda::Operation::Find)
            .example("ARRAY_FIND([STRUCT(1 AS k), STRUCT(2 AS k)], s -> s.k > 1).k", "2")
            .safe()
            .example("ARRAY_FIND([4, 8, 4], 4)", "4"),
        Function::scalar("ARRAY_OFFSET", "Returns the zero-based offset of the first or last match.")
            .description("A null array or search value gives `NULL`. A value search skips null elements. A missing match gives `NULL`.")
            .param("array", "The input array.")
            .param("value", "The value to find.").param("find_mode", "Use `'FIRST'` (the default) or `'LAST'`. The integer literals 1 and 2 have the same meanings. An explicit `NULL` returns `NULL` without running the predicate.")
            .form("(array: ARRAY<T>, value: T[, find_mode: ONEOF('FIRST', 'LAST')]) -> INT64 where T: ANY", |call| Op::Offset.plan(call))
            .predicate_search(lambda::Operation::Offset)
            .example("ARRAY_OFFSET([4, NULL, 8], x -> x IS NULL)", "1")
            .safe()
            .example("ARRAY_OFFSET([4, 8, 4], 4, 'LAST')", "2"),
        Function::scalar("ARRAY_FIND_ALL", "Returns every matching element in input order.")
            .description("A null array or search value gives `NULL`. A value search skips null elements. A missing match gives an empty array.")
            .param("array", "The input array.")
            .param("value", "The value to find.")
            .form("(array: ARRAY<T>, value: T) -> ARRAY<T> where T: ANY", |call| Op::FindAll.plan(call))
            .predicate_search(lambda::Operation::Filter)
            .example("ARRAY_FIND_ALL([4, NULL, 8, 4], x -> x > 3)", "[4, 8, 4]")
            .safe()
            .example("ARRAY_FIND_ALL([4, 8, 4], 4)", "[4, 4]"),
        Function::scalar("ARRAY_OFFSETS", "Returns the zero-based offsets of all matches in input order.")
            .description("A null array or search value gives `NULL`. A value search skips null elements. A missing match gives an empty array.")
            .param("array", "The input array.")
            .param("value", "The value to find.")
            .form("(array: ARRAY<T>, value: T) -> ARRAY<INT64> where T: ANY", |call| Op::Offsets.plan(call))
            .predicate_search(lambda::Operation::Offsets)
            .example("ARRAY_OFFSETS([4, NULL, 8, 4], x -> x > 3)", "[0, 2, 3]")
            .safe()
            .example("ARRAY_OFFSETS([4, 8, 4], 4)", "[0, 2]"),
        Function::scalar("ARRAY_MIN", "Returns the least element.")
            .description("Ignores nulls. A null, empty or all-null array gives `NULL`. A NaN gives NaN. Ties keep the first value.")
            .param("array", "The input array.")
            .form("(array: ARRAY<T>) -> T where T: ANY", |call| Op::Min.plan(call))
            .safe()
            .example("ARRAY_MIN([4, NULL, 8])", "4"),
        Function::scalar("ARRAY_MAX", "Returns the greatest element.")
            .description("Ignores nulls. A null, empty or all-null array gives `NULL`. A NaN gives NaN. Ties keep the first value.")
            .param("array", "The input array.")
            .form("(array: ARRAY<T>) -> T where T: ANY", |call| Op::Max.plan(call))
            .safe()
            .example("ARRAY_MAX([4, NULL, 8])", "8"),
        Function::scalar("ARRAY_SUM", "Returns the sum of the elements.")
            .description("Ignores nulls. A null, empty or all-null array gives `NULL`. Overflow raises an error. Use `SAFE.` to get `NULL` on overflow.")
            .param("array", "The input array.")
            .form("(array: ARRAY<T>) -> T where T: INT64 | FLOAT64 | NUMERIC | BIGNUMERIC | INTERVAL", |call| Op::Sum.plan(call))
            .safe()
            .example("ARRAY_SUM([4, NULL, 8])", "12"),
        Function::scalar("ARRAY_AVG", "Returns the arithmetic mean of the elements.")
            .description("Ignores nulls. A null, empty or all-null array gives `NULL`. Overflow raises an error. Use `SAFE.` to get `NULL` on overflow.")
            .param("array", "The input array.")
            .form("(array: ARRAY<INT64>) -> FLOAT64", |call| Op::Avg.plan(call))
            .form("(array: ARRAY<T>) -> T where T: FLOAT64 | NUMERIC | BIGNUMERIC", |call| Op::Avg.plan(call))
            .form("(array: ARRAY<INTERVAL>) -> INTERVAL", |call| Op::Avg.plan(call))
            .safe()
            .example("ARRAY_AVG([4, NULL, 9])", "6.5"),
        Function::scalar("ARRAY_TO_STRING", "Joins the strings of an array into one, with a delimiter between them.")
            .param("array_expression", "The array of strings.")
            .param("delimiter", "The string between two elements.")
            .param("null_text", "The string in the place of a `NULL` element. When omitted, a `NULL` element is left out.")
            .form("(array_expression: ARRAY<STRING>, delimiter: STRING[, null_text: STRING]) -> STRING", |call| {
                let mut args = vec![call.arg(0), call.arg(1)];
                args.extend(call.value(2).cloned());
                Ok(Expr::ScalarFunction(ScalarFunction::new_udf(
                    datafusion::functions_nested::string::array_to_string_udf(),
                    args,
                )))
            })
            .safe()
            .example("ARRAY_TO_STRING(['a', NULL, 'c'], ',')", "'a,c'")
            .example("ARRAY_TO_STRING(['a', NULL, 'c'], ',', 'N')", "'a,N,c'"),
        Function::scalar("GENERATE_ARRAY", "Returns an array of the numbers from a start to an end in steps.")
            .description("The array holds the end when a whole number of steps reaches it, and is empty when the steps lead away from the end.")
            .param("start_value", "The first number.")
            .param("end_value", "The last number that the array can hold.")
            .param("step", "The difference between two numbers, which is not 0. When omitted, 1.")
            .form("(start_value: INT64, end_value: INT64[, step: INT64]) -> ARRAY<INT64>", |call| {
                let step = call.value(2).cloned().unwrap_or_else(|| lit_i64(1));
                Ok(nested::gen_series(call.arg(0), call.arg(1), step))
            })
            .safe()
            .example("GENERATE_ARRAY(1, 5)", "[1, 2, 3, 4, 5]")
            .example("GENERATE_ARRAY(1, 10, 3)", "[1, 4, 7, 10]")
            .example("GENERATE_ARRAY(5, 1)", "[]"),
    ]
}

/// How a subscript counts the elements of an array: `array[OFFSET(i)]` from 0, and
/// `array[ORDINAL(i)]` from 1. An index out of the array is `NULL` for the `SAFE_` forms, and an
/// error for the others, as in GoogleSQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Subscript {
    Offset,
    Ordinal,
    SafeOffset,
    SafeOrdinal,
}

impl Subscript {
    /// The subscript of the function named `name` in `array[name(i)]`, without regard to case.
    pub fn parse(name: &str) -> Option<Self> {
        let subscript = match name.to_ascii_uppercase().as_str() {
            "OFFSET" => Self::Offset,
            "ORDINAL" => Self::Ordinal,
            "SAFE_OFFSET" => Self::SafeOffset,
            "SAFE_ORDINAL" => Self::SafeOrdinal,
            _ => return None,
        };
        Some(subscript)
    }

    /// The element of `array` at `index`. `array[i]` is `array[OFFSET(i)]`.
    pub fn element(self, array: Expr, index: Expr) -> Expr {
        let ordinal = match self {
            Self::Offset | Self::SafeOffset => cast(index.clone(), DataType::Int64) + lit_i64(1),
            Self::Ordinal | Self::SafeOrdinal => cast(index.clone(), DataType::Int64),
        };
        let element = nested::array_element(array.clone(), ordinal.clone());
        if matches!(self, Self::SafeOffset | Self::SafeOrdinal) {
            return element;
        }
        let length = cast(nested::cardinality(array), DataType::Int64);
        let outside = ordinal.clone().lt(lit_i64(1)).or(ordinal.gt(length));
        super::error::error_when(
            outside,
            element,
            "Array index {} is out of bounds",
            vec![index],
        )
    }
}
