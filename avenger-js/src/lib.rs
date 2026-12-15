//! JavaScript function definitions and their engine-independent DataFusion expressions.
mod aggregate;
mod codec;
mod columnar;
mod execution;
mod packet;
use datafusion::{
    arrow::datatypes::{DataType, Field, FieldRef},
    common::{
        exec_err,
        tree_node::{TreeNode, TreeNodeRecursion},
        Result,
    },
    logical_expr::{
        expr::{AggregateFunction, WindowFunction, WindowFunctionDefinition},
        function::{AccumulatorArgs, PartitionEvaluatorArgs, WindowUDFFieldArgs},
        Accumulator, AggregateUDF, AggregateUDFImpl, ColumnarValue, Expr, LogicalPlan,
        PartitionEvaluator, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, SortExpr,
        Volatility, WindowUDF, WindowUDFImpl,
    },
};
pub use execution::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, sync::Arc};

pub const SOURCE_LIMIT: usize = 256 * 1024;
pub const PROJECT_LIMIT: usize = 4 * 1024 * 1024;
pub const EXPORTS: [&str; 4] = ["initialState", "update", "merge", "finalize"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Scalar,
    Aggregate,
    Window,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Parameter {
    pub name: String,
    pub ty: ValueType,
    pub constant: bool,
    pub allowed: Option<Vec<Vec<u8>>>,
}

/// SQL types as seen by guest functions. Physical Arrow layouts are resolved at invocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ValueType {
    Boolean,
    Int64,
    Float64,
    String,
}

impl ValueType {
    pub fn arrow(&self) -> DataType {
        match self {
            Self::Boolean => DataType::Boolean,
            Self::Int64 => DataType::Int64,
            Self::Float64 => DataType::Float64,
            Self::String => DataType::Utf8View,
        }
    }

    pub(crate) fn accepts(&self, physical: &DataType) -> bool {
        match self {
            Self::String => matches!(
                physical,
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
            ),
            _ => self.arrow() == *physical,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Definition {
    pub name: String,
    pub module: Option<String>,
    pub kind: Kind,
    pub params: Vec<Parameter>,
    pub output: ValueType,
    pub file: Option<String>,
    pub source: String,
    pub order_required: Option<bool>,
}

impl fmt::Debug for Definition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Definition")
            .field("name", &self.name)
            .field("id", &self.id())
            .finish()
    }
}

impl Definition {
    pub fn validate(&self) -> Result<()> {
        let mut names = std::collections::HashSet::new();
        if self.params.len() >= 1024
            || (self.kind != Kind::Scalar && self.params.iter().all(|p| p.constant))
            || (self.kind != Kind::Window && self.order_required.is_some())
        {
            return exec_err!("Invalid JavaScript function signature");
        }
        for (i, p) in self.params.iter().enumerate() {
            if !binding_name(&p.name)
                || !names.insert(p.name.to_ascii_lowercase())
                || (p.constant
                    && (self.kind == Kind::Scalar
                        || (self.kind == Kind::Aggregate && i + 1 != self.params.len())))
            {
                return exec_err!("Invalid JavaScript parameter");
            }
            if let Some(allowed) = &p.allowed {
                let mut seen = std::collections::HashSet::new();
                if allowed.is_empty() {
                    return exec_err!("Empty JavaScript option list");
                }
                for bytes in allowed {
                    let mut rest = bytes.as_slice();
                    let value = codec::decode(&mut rest, &p.ty)?;
                    if value.is_null()
                        || !rest.is_empty()
                        || !seen.insert(bytes)
                        || option_bytes(&value)? != *bytes
                    {
                        return exec_err!("Invalid JavaScript option");
                    }
                }
            }
        }
        Ok(())
    }

    /// Only the checked signature is captured by the bridge. No source or package data.
    pub fn descriptor(&self) -> String {
        serde_json::to_string(&(
            self.kind,
            self.params
                .iter()
                .map(|p| (&p.ty, p.constant))
                .collect::<Vec<_>>(),
            &self.output,
        ))
        .expect("serializable JavaScript signature")
    }

    pub fn id(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(b"avenger-js-arrow");
        // Struct fields have a fixed order. Include only the digest of the source.
        let descriptor = serde_json::to_vec(&(
            &self.module,
            &self.name,
            self.kind,
            &self.params,
            &self.output,
            &self.file,
            self.order_required,
        ))
        .expect("serializable JS descriptor");
        hash.update((descriptor.len() as u64).to_le_bytes());
        hash.update(descriptor);
        hash.update(Sha256::digest(self.source.as_bytes()));
        format!("{:x}", hash.finalize())
    }

    /// The same module text is checked and evaluated. The offset maps diagnostics back
    /// to the body of the SQL literal.
    pub fn module_source(&self) -> (String, usize) {
        if self.file.is_some() || self.kind == Kind::Aggregate {
            return (self.source.clone(), 0);
        }
        let args = self
            .params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let prefix = format!("export default function({args}){{\n");
        (format!("{prefix}{}\n}}", self.source), prefix.len())
    }
    pub fn call(self: &Arc<Self>, respect_nulls: bool) -> Call {
        Call {
            lease: Default::default(),
            options: Vec::new(),
            definition: self.clone(),
            respect_nulls,
            signature: if self.params.is_empty() {
                Signature::nullary(Volatility::Volatile)
            } else {
                Signature::any(self.params.len(), Volatility::Volatile)
            },
        }
    }
    pub fn expression(
        self: &Arc<Self>,
        args: Vec<Expr>,
        partition: Vec<Expr>,
        order: Vec<SortExpr>,
        respect_nulls: bool,
    ) -> Expr {
        let call = self.call(respect_nulls);
        match self.kind {
            Kind::Scalar => ScalarUDF::from(call).call(args),
            Kind::Window => {
                let mut window = WindowFunction::new(
                    WindowFunctionDefinition::WindowUDF(Arc::new(WindowUDF::from(call))),
                    args,
                );
                window.params.window_frame = datafusion::logical_expr::WindowFrame::new(None);
                window.params.partition_by = partition;
                window.params.order_by = order;
                Expr::WindowFunction(Box::new(window))
            }
            Kind::Aggregate => Expr::AggregateFunction(AggregateFunction::new_udf(
                Arc::new(AggregateUDF::from(call)),
                args,
                false,
                None,
                vec![],
                respect_nulls
                    .then_some(datafusion::logical_expr::expr::NullTreatment::RespectNulls),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Call {
    lease: execution::Lease,
    options: Vec<Vec<u8>>,
    pub definition: Arc<Definition>,
    pub respect_nulls: bool,
    signature: Signature,
}

impl Call {
    pub fn of(expr: &Expr) -> Option<&Self> {
        match expr {
            Expr::ScalarFunction(f) => f.func.inner().downcast_ref(),
            Expr::AggregateFunction(f) => f.func.inner().downcast_ref(),
            Expr::WindowFunction(w) => match &w.fun {
                WindowFunctionDefinition::WindowUDF(f) => f.inner().downcast_ref(),
                WindowFunctionDefinition::AggregateUDF(f) => f.inner().downcast_ref(),
            },
            _ => None,
        }
    }
    fn denied<T>(&self) -> Result<T> {
        exec_err!(
            "JavaScript execution is disabled for {}",
            self.definition.name
        )
    }
}

pub fn contains_js(plan: &LogicalPlan) -> Result<bool> {
    let mut found = false;
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            if let Ok(provider) = datafusion::datasource::source_as_provider(&scan.source) {
                use avenger_datafusion_shared::materialized::Materialized;
                let inner = provider
                    .downcast_ref::<Materialized>()
                    .map(|t| &t.plan)
                    .or_else(|| {
                        provider
                            .downcast_ref::<datafusion::datasource::ViewTable>()
                            .map(|v| v.logical_plan())
                    });
                if let Some(plan) = inner {
                    if contains_js(plan)? {
                        found = true;
                        return Ok(TreeNodeRecursion::Stop);
                    }
                }
            }
        }
        node.apply_expressions(|expr| {
            expr.apply(|e| {
                if Call::of(e).is_some() {
                    found = true;
                    Ok(TreeNodeRecursion::Stop)
                } else {
                    Ok(TreeNodeRecursion::Continue)
                }
            })
        })
    })?;
    Ok(found)
}

macro_rules! identity {
    () => {
        fn name(&self) -> &str {
            &self.definition.name
        }
        fn signature(&self) -> &Signature {
            &self.signature
        }
    };
}
impl ScalarUDFImpl for Call {
    identity!();
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(self.definition.output.arrow())
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        self.evaluate(&args.args, args.number_rows)
            .map(ColumnarValue::Array)
    }
}
impl AggregateUDFImpl for Call {
    identity!();
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(self.definition.output.arrow())
    }
    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        if args.is_distinct || !args.order_bys.is_empty() {
            return exec_err!("Unsupported JavaScript aggregate modifier");
        }
        Ok(Box::new(aggregate::Acc::new(self.clone())?))
    }
    fn state_fields(
        &self,
        args: datafusion::logical_expr::function::StateFieldsArgs,
    ) -> Result<Vec<FieldRef>> {
        Ok(vec![Arc::new(Field::new(
            format!("{}[javascript]", args.name),
            DataType::Binary,
            false,
        ))])
    }
    fn groups_accumulator_supported(&self, args: AccumulatorArgs) -> bool {
        !args.is_distinct && args.order_bys.is_empty()
    }
    fn create_groups_accumulator(
        &self,
        args: AccumulatorArgs,
    ) -> Result<Box<dyn datafusion::logical_expr::GroupsAccumulator>> {
        if !self.groups_accumulator_supported(args) {
            return exec_err!("Unsupported JavaScript aggregate modifier");
        }
        Ok(Box::new(aggregate::Groups::new(self.clone())?))
    }
}
impl WindowUDFImpl for Call {
    identity!();
    fn field(&self, args: WindowUDFFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(Field::new(
            args.name(),
            self.definition.output.arrow(),
            true,
        )))
    }
    fn partition_evaluator(
        &self,
        _: PartitionEvaluatorArgs,
    ) -> Result<Box<dyn PartitionEvaluator>> {
        if self.lease.0.is_none() {
            return self.denied();
        }
        Ok(Box::new(self.clone()))
    }
}

pub fn binding_name(name: &str) -> bool {
    let reserved="arguments eval await break case catch class const continue debugger default delete do else enum export extends false finally for function if implements import in instanceof interface let new null package private protected public return static super switch this throw true try typeof var void while with yield";
    !name.is_empty()
        && !reserved.split_whitespace().any(|s| s == name)
        && name.chars().enumerate().all(|(i, c)| {
            matches!(c, '_' | '$') || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
        })
}

impl PartitionEvaluator for Call {
    fn evaluate_all(
        &mut self,
        values: &[datafusion::arrow::array::ArrayRef],
        n: usize,
    ) -> Result<datafusion::arrow::array::ArrayRef> {
        if n > 1_000_000 {
            return exec_err!("JavaScript partition exceeds one million rows");
        }
        let columns = values
            .iter()
            .cloned()
            .map(ColumnarValue::Array)
            .collect::<Vec<_>>();
        Call::evaluate(self, &columns, n)
    }
}
