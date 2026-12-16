//! A stable permutation within each list. Key expressions run in the
//! registered array transform, leaving this kernel only the ordering.
use super::{
    super::{columnar, Function, Ty},
    distinct,
    kernel::{range, Lists},
};
use datafusion::{
    arrow::{
        array::{new_empty_array, new_null_array, Array, ArrayRef, AsArray},
        compute::SortOptions,
        datatypes::DataType,
        row::{RowConverter, SortField},
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use std::sync::Arc;

pub(super) fn function() -> Function {
    Function::scalar("ARRAY_SORT", "Sorts each array by value or by expressions on its elements.")
        .description("Ascending order puts nulls first. Descending order puts them last. Use ARRAY_SORT(players AS p ORDER BY p.score DESC, p.id) for one or more keys. A path supplies its last name as the element alias. Struct fields are also visible without a qualifier. Equal keys keep their input order.")
        .note("Experimental in GoogleSQL. Flags are positional uppercase string literals. Use scalar keys without subqueries, aggregates or windows. SAFE. returns a null array if a key expression fails.")
        .param("array","The array to sort.")
        .param("sort_order","The direction, 'ASC' or 'DESC'.")
        .param("null_order","The placement of nulls, 'NULLS_FIRST' or 'NULLS_LAST'.")
        .syntax_form("(array: ARRAY<T>) -> ARRAY<T> where T: ANY")
        .syntax_form("(array: ARRAY<T>, sort_order: ONEOF('ASC', 'DESC')) -> ARRAY<T> where T: ANY")
        .syntax_form("(array: ARRAY<T>, null_order: ONEOF('NULLS_FIRST', 'NULLS_LAST')) -> ARRAY<T> where T: ANY")
        .syntax_form("(array: ARRAY<T>, sort_order: ONEOF('ASC', 'DESC'), null_order: ONEOF('NULLS_FIRST', 'NULLS_LAST')) -> ARRAY<T> where T: ANY")
        .order_by().safe()
        .example("FROM UNNEST([1]) AS n |> SELECT ARRAY_SORT([3, NULL, 1], 'DESC') AS ranked", "ranked\n[3, 1, NULL]")
        .example("FROM UNNEST([1]) AS n |> SELECT ARRAY_SORT([2, -1, 3] AS x ORDER BY ABS(x)) AS ranked", "ranked\n[-1, 2, 3]")
}

#[derive(Clone, Eq, PartialEq, Hash, prost::Message)]
pub(crate) struct Key {
    #[prost(bool, tag = "1")]
    pub descending: bool,
    #[prost(bool, tag = "2")]
    pub nulls_first: bool,
}

// named_struct preserves the element's data type but drops its field
// annotations. Restore them on the gathered list, including after baking.
#[derive(Clone, Eq, PartialEq, Hash, prost::Message)]
pub(crate) struct Payload {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(bool, tag = "2")]
    pub nullable: bool,
    #[prost(btree_map = "string, string", tag = "3")]
    pub metadata: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Eq, PartialEq, Hash, prost::Message)]
pub(crate) struct Options {
    #[prost(message, repeated, tag = "1")]
    pub keys: Vec<Key>,
    #[prost(message, optional, tag = "2")]
    pub payload: Option<Payload>,
    #[prost(bool, tag = "3")]
    pub null_flag: bool,
}
impl Options {
    pub(crate) fn udf(self) -> Result<Arc<ScalarUDF>> {
        if self.keys.is_empty()
            || (self.payload.is_none() && self.keys.len() != 1)
            || (self.payload.is_some() && self.null_flag)
        {
            return exec_err!("Invalid ARRAY_SORT options");
        }
        Ok(Arc::new(ScalarUDF::new_from_impl(Sort {
            options: self,
            signature: Signature::any(1, Volatility::Immutable),
        })))
    }
}

#[derive(Debug, Hash, PartialEq, Eq)]
pub(crate) struct Sort {
    pub(crate) options: Options,
    signature: Signature,
}

pub(crate) fn orderable(ty: &DataType) -> bool {
    Ty::of_arrow(ty).is_some_and(|ty| {
        !matches!(ty, Ty::Array(_) | Ty::Struct(_) | Ty::Chart) && !ty.has_general()
    })
}

impl ScalarUDFImpl for Sort {
    fn name(&self) -> &str {
        "$array_sort"
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        let [DataType::List(item)] = types else {
            return exec_err!("ARRAY_SORT requires an array");
        };
        if self.options.payload.is_none() && orderable(item.data_type()) {
            return Ok(types[0].clone());
        }
        if let Some(payload) = &self.options.payload {
            if let DataType::Struct(fields) = item.data_type() {
                if fields.len() == self.options.keys.len() + 1
                    && fields.iter().skip(1).all(|f| orderable(f.data_type()))
                {
                    return Ok(DataType::List(Arc::new(
                        fields[0]
                            .as_ref()
                            .clone()
                            .with_name(&payload.name)
                            .with_nullable(payload.nullable)
                            .with_metadata(payload.metadata.clone().into_iter().collect()),
                    )));
                }
            }
        }
        exec_err!("Invalid ARRAY_SORT element or keys")
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(args.return_type())));
        }
        let input = args.args[0].to_array(1)?;
        let list = input.as_list::<i32>();
        let ty = args.return_field.data_type();
        if self.options.null_flag {
            return columnar(new_null_array(ty, list.len()), &args.args);
        }
        let (payload, keys) = if self.options.payload.is_some() {
            let columns = list.values().as_struct().columns();
            (&columns[0], &columns[1..])
        } else {
            (list.values(), std::slice::from_ref(list.values()))
        };
        let base = list.value_offsets()[0] as usize;
        let columns: Vec<ArrayRef> = keys
            .iter()
            .map(|a| distinct::list_keys(list, a))
            .collect::<Result<_>>()?;
        let fields = columns
            .iter()
            .zip(&self.options.keys)
            .map(|(column, key)| {
                SortField::new_with_options(
                    column.data_type().clone(),
                    SortOptions {
                        descending: key.descending,
                        nulls_first: key.nulls_first,
                    },
                )
            })
            .collect();
        let rows = RowConverter::new(fields)?.convert_columns(&columns)?;
        let mut output = Lists::new(list.len());
        let mut indices = Vec::new();
        for i in 0..list.len() {
            if list.is_null(i) {
                output.null();
                continue;
            }
            indices.clear();
            indices.extend(range(list, i));
            indices.sort_by(|&a, &b| rows.row(a - base).cmp(&rows.row(b - base)));
            output.extend(indices.iter().map(|&x| x as u32))?;
        }
        columnar(output.finish(ty, Some(payload))?, &args.args)
    }
}

#[test]
fn empty_batch_skips_a_scalar_list() {
    use datafusion::common::ScalarValue;
    let udf = Options {
        keys: vec![Key::default()],
        ..Default::default()
    }
    .udf()
    .unwrap();
    let list = ScalarValue::new_list(&[2i64.into(), 1i64.into()], &DataType::Int64, true);
    crate::library::check_empty_batch(&udf, vec![ScalarValue::List(list)]);
}
