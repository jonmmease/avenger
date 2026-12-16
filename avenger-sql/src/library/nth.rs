//! NTH_VALUE reads its one-based position from the current execution.
//! A position in a reusable plan can be a variable cell, not a literal.

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray},
        datatypes::{FieldRef, Int64Type},
    },
    common::{exec_err, Result, ScalarValue},
    logical_expr::{
        function::{PartitionEvaluatorArgs, WindowUDFFieldArgs},
        PartitionEvaluator, Signature, Volatility, WindowUDF, WindowUDFImpl,
    },
};
use std::{ops::Range, sync::Arc};

pub(crate) const NAME: &str = "$nth_value";

pub(crate) fn function() -> Arc<WindowUDF> {
    Arc::new(WindowUDF::new_from_impl(Nth(Signature::any(
        2,
        Volatility::Immutable,
    ))))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct Nth(Signature);
impl WindowUDFImpl for Nth {
    fn name(&self) -> &str {
        NAME
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn field(&self, args: WindowUDFFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(
            args.input_fields()[0]
                .as_ref()
                .clone()
                .with_name(args.name())
                .with_nullable(true),
        ))
    }
    fn partition_evaluator(
        &self,
        args: PartitionEvaluatorArgs,
    ) -> Result<Box<dyn PartitionEvaluator>> {
        Ok(Box::new(Reader {
            ignore_nulls: args.ignore_nulls(),
            valid: None,
        }))
    }
}

#[derive(Debug)]
struct Reader {
    ignore_nulls: bool,
    // Index valid rows once so ordered prefix frames do not repeatedly
    // scan all preceding rows for the same position.
    valid: Option<(ArrayRef, Option<Vec<usize>>)>,
}

impl PartitionEvaluator for Reader {
    fn uses_window_frame(&self) -> bool {
        true
    }
    fn evaluate(&mut self, values: &[ArrayRef], frame: &Range<usize>) -> Result<ScalarValue> {
        let position = values[1].as_primitive::<Int64Type>();
        if position.is_null(0) {
            return exec_err!("Argument 2 to NTH_VALUE must be non-NULL");
        }
        let n = position.value(0);
        if n <= 0 {
            return exec_err!("Argument 2 to NTH_VALUE must be at least 1");
        }
        let value = &values[0];
        // Check before narrowing on wasm32.
        if n as u64 <= frame.len() as u64 {
            let offset = n as usize - 1;
            let index = if self.ignore_nulls {
                if self
                    .valid
                    .as_ref()
                    .is_none_or(|(input, _)| !Arc::ptr_eq(input, value))
                {
                    let indices = value
                        .logical_nulls()
                        .filter(|n| n.null_count() > 0)
                        .map(|n| n.valid_indices().collect());
                    self.valid = Some((value.clone(), indices));
                }
                match self
                    .valid
                    .as_ref()
                    .and_then(|(_, indices)| indices.as_ref())
                {
                    Some(rows) => {
                        let start = rows.partition_point(|&i| i < frame.start);
                        rows.get(start.saturating_add(offset))
                            .copied()
                            .filter(|&i| i < frame.end)
                    }
                    None => Some(frame.start + offset),
                }
            } else {
                Some(frame.start + offset)
            };
            if let Some(i) = index {
                return ScalarValue::try_from_array(value, i);
            }
        }
        ScalarValue::try_from(value.data_type())
    }
}
