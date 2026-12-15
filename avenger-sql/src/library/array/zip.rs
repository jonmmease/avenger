//! Align list elements before applying an optional transformation.
use super::{
    super::{columnar, error::value_err, Accept, Arity, Form, FormArg, Function, Mapping, Ty},
    kernel::{range, slot},
};
use datafusion::{
    arrow::{
        array::{new_empty_array, Array, AsArray, ListArray, StructArray, UInt32Array},
        buffer::{NullBuffer, OffsetBuffer},
        compute::take,
        datatypes::{DataType, Field, FieldRef},
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};
use std::sync::Arc;

pub(super) fn function() -> Function {
    let mut f = Function::scalar("ARRAY_ZIP", "Combines elements at the same position in two to four arrays.")
        .description("Without a transformation, each output element is a struct. Use `AS` on an array to name its field. A path contributes its last name. Other expressions get names such as `_field_1`. A null array or null mode gives a null result.")
        .param("array1", "The first array.")
        .param("array2", "The second array. Each array can have a different element type.")
        .param("array3", "An optional third array.")
        .param("array4", "An optional fourth array.")
        .param("transformation", "A positional or named lambda with one parameter per array. Omit field aliases when using a lambda.")
        .param("mode", "Use `'STRICT'` (default) to require equal lengths, `'TRUNCATE'` to stop at the shortest array, or `'PAD'` to fill missing positions with nulls. The corresponding integer literals are 3, 2 and 1.")
        .note("`SAFE.` returns null for the affected row on a length mismatch or a transformation value error. Errors evaluating input arrays still propagate.")
        .safe()
        .example("ARRAY_ZIP([1], [2] AS y)[OFFSET(0)].y", "2")
        .example("ARRAY_ZIP([2, 4], [10], transformation => (x, y) -> x + COALESCE(y, 0), mode => 'PAD')", "[12, 4]");
    for transform in [false, true] {
        for n in 2..=4 {
            let params: Vec<_> = (1..=n).map(|i| Ty::Var(format!("T{i}"))).collect();
            let mut vars: Vec<_> = (1..=n).map(|i| (format!("T{i}"), vec![])).collect();
            let required = |param, accept| FormArg {
                param,
                accept,
                arity: Arity::Required,
                named_only: false,
                writes: false,
            };
            let mut args: Vec<_> = params
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    required(
                        format!("array{}", i + 1),
                        Accept::Value(Ty::Array(Box::new(t.clone()))),
                    )
                })
                .collect();
            let result = if transform {
                vars.push(("R".into(), vec![]));
                let result = Ty::Var("R".into());
                args.push(required(
                    "transformation".into(),
                    Accept::Lambda {
                        params,
                        result: result.clone(),
                    },
                ));
                Ty::Array(Box::new(result))
            } else {
                Ty::Any
            };
            args.push(FormArg {
                param: "mode".into(),
                accept: Accept::OneOf(vec!["STRICT".into(), "TRUNCATE".into(), "PAD".into()]),
                arity: Arity::Optional,
                named_only: true,
                writes: false,
            });
            f.forms.push(Form {
                signature: super::super::Signature { args, vars, result },
                mapping: Mapping::Zip,
            });
        }
    }
    f
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, prost::Enumeration)]
#[repr(i32)]
pub(crate) enum Mode {
    Null = 0,
    Pad = 1,
    Truncate = 2,
    Strict = 3,
}

#[derive(Clone, Eq, PartialEq, Hash, prost::Message)]
pub(crate) struct Options {
    #[prost(string, repeated, tag = "1")]
    pub names: Vec<String>,
    #[prost(enumeration = "Mode", tag = "2")]
    pub mode: i32,
    #[prost(bool, tag = "3")]
    pub safe: bool,
}

// Analysis needs the aligned element to bind the lambda, even while the
// user is still typing the mode. Execution needs the same fields for padding.
pub(crate) fn element(names: &[String], items: &[FieldRef]) -> FieldRef {
    let fields = items
        .iter()
        .zip(names)
        .map(|(item, name)| item.as_ref().clone().with_name(name).with_nullable(true))
        .collect();
    Arc::new(Field::new("item", DataType::Struct(fields), false))
}

impl Options {
    pub(crate) fn udf(self) -> Result<Arc<ScalarUDF>> {
        if !(2..=4).contains(&self.names.len()) || Mode::try_from(self.mode).is_err() {
            return exec_err!("Invalid ARRAY_ZIP options");
        }
        Ok(Arc::new(ScalarUDF::new_from_impl(Zip {
            signature: Signature::any(self.names.len(), Volatility::Immutable),
            options: self,
        })))
    }
}

#[derive(Debug, Eq, PartialEq, Hash)]
pub(in crate::library) struct Zip {
    pub options: Options,
    signature: Signature,
}

impl ScalarUDFImpl for Zip {
    fn name(&self) -> &str {
        "$array_zip"
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        if types.len() != self.options.names.len() {
            return exec_err!("Wrong number of ARRAY_ZIP arguments");
        }
        let mut items = vec![];
        for ty in types {
            let DataType::List(item) = ty else {
                return exec_err!("ARRAY_ZIP expects arrays");
            };
            items.push(item.clone());
        }
        Ok(DataType::List(element(&self.options.names, &items)))
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let ty = args.return_field.data_type();
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(ty)));
        }
        let DataType::List(item) = ty else {
            return exec_err!("Expected a list from ARRAY_ZIP");
        };
        let DataType::Struct(fields) = item.data_type() else {
            return exec_err!("Expected a struct element from ARRAY_ZIP");
        };
        let arrays = args
            .args
            .iter()
            .map(|v| v.to_array(1))
            .collect::<Result<Vec<_>>>()?;
        let lists: Vec<_> = arrays.iter().map(|a| a.as_list::<i32>()).collect();
        let rows = lists.iter().map(|a| a.len()).max().unwrap_or(0);
        let mode = self.options.mode();
        let mut indices = vec![Vec::<Option<u32>>::new(); lists.len()];
        let mut valid = Vec::with_capacity(rows);
        let mut offsets = Vec::with_capacity(rows + 1);
        offsets.push(0i32);
        for i in 0..rows {
            let ranges = || lists.iter().map(|&a| range(a, slot(a, i)));
            let null = mode == Mode::Null || lists.iter().any(|&a| a.is_null(slot(a, i)));
            if null {
                valid.push(false);
                offsets.push(indices[0].len() as i32);
                continue;
            }
            let (min, max) = ranges().fold((usize::MAX, 0), |(lo, hi), r| {
                (lo.min(r.len()), hi.max(r.len()))
            });
            let mismatch = mode == Mode::Strict && min != max;
            if mismatch && !self.options.safe {
                return value_err!("Unequal array lengths in ARRAY_ZIP using STRICT mode");
            }
            valid.push(!mismatch);
            if !mismatch {
                let len = if mode == Mode::Pad { max } else { min };
                if len > i32::MAX as usize - indices[0].len() {
                    return exec_err!("ARRAY_ZIP result exceeds the list offset limit");
                }
                for (out, r) in indices.iter_mut().zip(ranges()) {
                    out.extend(
                        r.map(|j| Some(j as u32))
                            .chain(std::iter::repeat(None))
                            .take(len),
                    );
                }
            }
            offsets.push(indices[0].len() as i32);
        }
        let columns = lists
            .iter()
            .zip(indices)
            .map(|(a, idx)| take(a.values(), &UInt32Array::from(idx), None))
            .collect::<Result<_, _>>()?;
        let values = StructArray::try_new(fields.clone(), columns, None)?;
        let out = ListArray::try_new(
            item.clone(),
            OffsetBuffer::new(offsets.into()),
            Arc::new(values),
            valid.contains(&false).then(|| NullBuffer::from(valid)),
        )?;
        columnar(Arc::new(out), &args.args)
    }
}
