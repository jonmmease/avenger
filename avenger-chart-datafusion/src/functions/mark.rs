//! The aggregate of one bound call of a mark: its layer without a table, and the columns of the
//! table, which its accumulator collects.

use std::sync::Arc;

use arrow::{
    array::{ArrayRef, RecordBatch, RecordBatchOptions},
    datatypes::{DataType, FieldRef, Schema},
};
use avenger_chart::{chart_field, functions::MarkTemplate};
use datafusion_common::{exec_datafusion_err, Result, ScalarValue};
use datafusion_expr::{
    function::{AccumulatorArgs, StateFieldsArgs},
    utils::AggregateOrderSensitivity,
    Accumulator, AggregateUDFImpl, Signature, SortExpr, Volatility,
};

use super::rows::{self, Rows};

/// Whether a row predicate can run without first folding guards on fallible expressions.
pub fn simple_filter(expr: &datafusion_expr::Expr, schema: &datafusion_common::DFSchema) -> bool {
    use datafusion_common::tree_node::TreeNode;
    use datafusion_expr::{Expr, ExprSchemable, Operator};
    // The analyzer inserts casts even for ordinary comparisons of integer
    // columns with FLOAT64 variables and UTF-8 columns with STRING variables.
    // Only admit conversions that succeed for every input of the source type.
    let unsafe_part = expr.exists(|part| {
        let allowed = match part {
            Expr::Column(_)
            | Expr::Literal(_, _)
            | Expr::Placeholder(_)
            | Expr::Not(_)
            | Expr::IsNull(_)
            | Expr::IsNotNull(_) => true,
            Expr::BinaryExpr(binary) => matches!(
                binary.op,
                Operator::And
                    | Operator::Or
                    | Operator::Eq
                    | Operator::NotEq
                    | Operator::Lt
                    | Operator::LtEq
                    | Operator::Gt
                    | Operator::GtEq
                    | Operator::IsDistinctFrom
                    | Operator::IsNotDistinctFrom
            ),
            Expr::Cast(cast) => matches!(
                (cast.expr.get_type(schema)?, cast.field.data_type()),
                (DataType::Utf8, DataType::Utf8View)
                    | (
                        DataType::Int8 | DataType::Int16 | DataType::Int32,
                        DataType::Int64
                    )
                    | (
                        DataType::Int8
                            | DataType::Int16
                            | DataType::Int32
                            | DataType::Int64
                            | DataType::Float32,
                        DataType::Float64
                    )
            ),
            Expr::ScalarFunction(f) if f.func == datafusion::functions::core::get_field() => {
                matches!(f.args.as_slice(), [base, Expr::Literal(key, _)]
                    if matches!(base.get_type(schema)?, DataType::Struct(fields)
                        if key.try_as_str().flatten().is_some_and(|name| fields.find(name).is_some())))
            }
            _ => false,
        };
        Ok(!allowed)
    });
    matches!(unsafe_part, Ok(false))
}

/// One bound call of a mark: its template, the fields of the columns of its table, and the sort
/// options of its draw order. It takes the data arguments of the call, then the keys of its
/// `ORDER BY`. A call whose table holds no column takes one argument, a constant, whose rows
/// count the instances of the mark.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MarkInstance {
    template: MarkTemplate,
    fields: Vec<FieldRef>,
    order: Vec<(bool, bool)>,
    signature: Signature,
}

impl MarkInstance {
    pub fn new(template: MarkTemplate, fields: Vec<FieldRef>, order_by: &[SortExpr]) -> Self {
        Self {
            template,
            fields,
            order: rows::order(order_by),
            signature: Signature::user_defined(Volatility::Immutable),
        }
    }
}

impl MarkInstance {
    /// The bound call of `template` whose table holds `fields`, with the sort options of its draw
    /// order.
    pub(crate) fn with_order(
        template: MarkTemplate,
        fields: Vec<FieldRef>,
        order: Vec<(bool, bool)>,
    ) -> Self {
        Self {
            template,
            fields,
            order,
            signature: Signature::user_defined(Volatility::Immutable),
        }
    }

    /// The types of the columns that the accumulator collects before the keys of the draw order:
    /// those of the table, or the one constant that counts the rows of a table without columns.
    fn row_types(&self) -> Vec<DataType> {
        match self.fields.is_empty() {
            true => vec![DataType::Boolean],
            false => (self.fields.iter())
                .map(|field| field.data_type().clone())
                .collect(),
        }
    }

    /// The template, the fields of the table, and the sort options of the draw order.
    pub(crate) fn parts(&self) -> (&MarkTemplate, &[FieldRef], &[(bool, bool)]) {
        (&self.template, &self.fields, &self.order)
    }
}

impl AggregateUDFImpl for MarkInstance {
    fn name(&self) -> &str {
        self.template.name()
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        Ok(arg_types.to_vec())
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }

    fn return_field(&self, _arg_fields: &[FieldRef]) -> Result<FieldRef> {
        Ok(Arc::new(chart_field(self.template.name(), true)))
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        Ok(rows::state_fields(&args, &self.row_types()))
    }

    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        let keys = args
            .order_bys
            .iter()
            .map(|sort| sort.expr.data_type(args.schema));
        let types = (self.row_types().into_iter().map(Ok))
            .chain(keys)
            .collect::<Result<Vec<_>>>()?;
        Ok(Box::new(MarkAccumulator {
            instance: self.clone(),
            rows: Rows::new(types),
        }))
    }

    fn order_sensitivity(&self) -> AggregateOrderSensitivity {
        AggregateOrderSensitivity::Beneficial
    }

    fn with_beneficial_ordering(
        self: Arc<Self>,
        _beneficial_ordering: bool,
    ) -> Result<Option<Arc<dyn AggregateUDFImpl>>> {
        // The accumulator sorts the rows by the keys of the draw order, so it needs no order of
        // its input.
        Ok(Some(self))
    }
}

/// The rows of one group: the data columns, then the keys of the draw order.
#[derive(Debug)]
struct MarkAccumulator {
    instance: MarkInstance,
    rows: Rows,
}

impl Accumulator for MarkAccumulator {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.rows.update(values);
        Ok(())
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        self.rows.merge(states);
        Ok(())
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        self.rows.state()
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let instance = &self.instance;
        let mut columns = (self.rows).sorted(instance.row_types().len(), &instance.order)?;
        let rows = columns.first().map_or(0, |column| column.len());
        if instance.fields.is_empty() {
            columns.clear();
        }
        let schema = Arc::new(Schema::new(instance.fields.clone()));
        let options = RecordBatchOptions::new().with_row_count(Some(rows));
        let table = RecordBatch::try_new_with_options(schema, columns, &options)?;
        let name = instance.template.name();
        let chart = (instance.template.chart(table, super::FORMAT_SYNTAXES))
            .map_err(|error| exec_datafusion_err!("{name}(): {error}"))?;
        let bytes = super::intermediate::encode(chart)
            .map_err(|error| exec_datafusion_err!("{name}(): {error}"))?;
        Ok(ScalarValue::BinaryView(Some(bytes.to_vec())))
    }

    fn size(&self) -> usize {
        self.rows.size()
    }
}
