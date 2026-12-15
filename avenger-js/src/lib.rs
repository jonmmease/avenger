//! JavaScript function definitions and their engine-independent DataFusion expressions.
mod aggregate;
mod codec;
mod columnar;
mod decimal;
mod execution;
mod nested;
mod packet;
mod time;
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
    Numeric,
    BigNumeric,
    Bytes,
    Date,
    Timestamp,
    Array(Box<ValueType>),
    Struct(#[serde(deserialize_with = "read_fields")] Vec<(String, ValueType)>),
}

// Limit wide signatures while serde_json is decoding the publication. Its
// recursion limit also applies before the complete definition is validated.
fn read_fields<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<(String, ValueType)>, D::Error> {
    struct Fields;
    impl<'de> serde::de::Visitor<'de> for Fields {
        type Value = Vec<(String, ValueType)>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("named JavaScript struct fields")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut fields = Vec::new();
            let mut left = 1023;
            while let Some((name, ty)) = seq.next_element::<(String, ValueType)>()? {
                ty.validate(2, &mut left)
                    .map_err(serde::de::Error::custom)?;
                fields.push((name, ty));
            }
            Ok(fields)
        }
    }
    d.deserialize_seq(Fields)
}

impl ValueType {
    pub fn arrow(&self) -> DataType {
        match self {
            Self::Boolean => DataType::Boolean,
            Self::Int64 => DataType::Int64,
            Self::Float64 => DataType::Float64,
            Self::Numeric => DataType::Decimal128(38, 9),
            Self::BigNumeric => DataType::Decimal256(76, 38),
            Self::Bytes => DataType::Binary,
            Self::Date => DataType::Date32,
            Self::Timestamp => DataType::Timestamp(
                datafusion::arrow::datatypes::TimeUnit::Microsecond,
                Some("UTC".into()),
            ),
            Self::Array(t) => DataType::List(Arc::new(Field::new("item", t.arrow(), true))),
            Self::Struct(fields) => DataType::Struct(
                fields
                    .iter()
                    .map(|(name, t)| Field::new(name, t.arrow(), true))
                    .collect(),
            ),
            Self::String => DataType::Utf8View,
        }
    }

    fn validate(&self, depth: usize, left: &mut usize) -> Result<()> {
        if depth > 32 || *left == 0 {
            return exec_err!("JavaScript signature exceeds nesting or field limit");
        }
        *left -= 1;
        match self {
            Self::Array(t) => {
                if matches!(**t, Self::Array(_)) {
                    return exec_err!("JavaScript SQL arrays cannot directly contain arrays");
                }
                t.validate(depth + 1, left)?;
            }
            Self::Struct(fields) => {
                let mut seen = std::collections::HashSet::new();
                if fields.is_empty() {
                    return exec_err!("Empty JavaScript struct");
                }
                for (name, t) in fields {
                    if name.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
                        return exec_err!("JavaScript structs require unique named fields");
                    }
                    t.validate(depth + 1, left)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub(crate) fn accepts(&self, physical: &DataType) -> bool {
        if let DataType::Dictionary(_, value) = physical {
            return self.accepts(value);
        }
        match self {
            Self::Array(element) => match physical {
                DataType::List(f)
                | DataType::LargeList(f)
                | DataType::ListView(f)
                | DataType::LargeListView(f)
                | DataType::FixedSizeList(f, _) => element.accepts(f.data_type()),
                _ => false,
            },
            Self::Struct(fields) => {
                matches!(physical,DataType::Struct(cols) if cols.len()==fields.len() && fields.iter().zip(cols).all(|((_,t),c)| t.accepts(c.data_type())))
            }
            Self::Int64 => physical.is_integer(),
            Self::Float64 => physical.is_floating(),
            Self::Numeric => matches!(
                physical,
                DataType::Decimal32(..) | DataType::Decimal64(..) | DataType::Decimal128(..)
            ),
            Self::BigNumeric => matches!(physical, DataType::Decimal256(..)),
            Self::Bytes => matches!(
                physical,
                DataType::Binary
                    | DataType::BinaryView
                    | DataType::LargeBinary
                    | DataType::FixedSizeBinary(_)
            ),
            Self::Date => matches!(physical, DataType::Date32 | DataType::Date64),
            Self::Timestamp => matches!(physical, DataType::Timestamp(_, Some(_))),
            Self::String => matches!(
                physical,
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
            ),
            _ => self.arrow() == *physical,
        }
    }
}

/// Only a prepared module can carry npm code across the execution boundary.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    Inline,
    File(String),
    #[serde(skip)]
    Pending(Vec<String>),
    Bundle,
}

/// The publisher emits the executable factory once. The worker needs only
/// the original source's digest for identity and its length for size limits.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Body {
    Text(String),
    Published { sha256: [u8; 32], length: usize },
}

impl From<String> for Body {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<&str> for Body {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}

impl Body {
    pub fn byte_len(&self) -> usize {
        match self {
            Self::Text(text) => text.len(),
            Self::Published { length, .. } => *length,
        }
    }

    fn digest(&self) -> [u8; 32] {
        match self {
            Self::Text(text) => Sha256::digest(text.as_bytes()).into(),
            Self::Published { sha256, .. } => *sha256,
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
    pub origin: Source,
    pub source: Body,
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
        let mut left = 1024;
        self.output.validate(1, &mut left)?;
        for p in &self.params {
            p.ty.validate(1, &mut left)?;
        }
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
            &match &self.origin {
                Source::Inline => ("inline", &[][..]),
                Source::File(path) => ("file", std::slice::from_ref(path)),
                Source::Pending(requests) => ("pending", requests.as_slice()),
                Source::Bundle => ("bundle", &[][..]),
            },
            self.order_required,
        ))
        .expect("serializable JS descriptor");
        hash.update((descriptor.len() as u64).to_le_bytes());
        hash.update(descriptor);
        hash.update(self.source.digest());
        format!("{:x}", hash.finalize())
    }

    /// The same module text is checked and evaluated. The offset maps diagnostics back
    /// to the body of the SQL literal.
    pub fn module_source(&self) -> Option<(String, usize)> {
        let Body::Text(source) = &self.source else {
            return None;
        };
        if matches!(self.origin, Source::File(_) | Source::Bundle) || self.kind == Kind::Aggregate {
            return Some((source.clone(), 0));
        }
        let args = self
            .params
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let prefix = format!("export default function({args}){{\n");
        Some((format!("{prefix}{source}\n}}"), prefix.len()))
    }

    pub fn published(&self) -> Self {
        Self {
            source: Body::Published {
                sha256: self.source.digest(),
                length: self.source.byte_len(),
            },
            ..self.clone()
        }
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

mod preparation;
pub use preparation::*;
impl Call {
    fn install(self, expr: &mut Expr) {
        match expr {
            Expr::ScalarFunction(f) => f.func = Arc::new(ScalarUDF::from(self)),
            Expr::AggregateFunction(f) => f.func = Arc::new(AggregateUDF::from(self)),
            Expr::WindowFunction(w) => {
                w.fun = WindowFunctionDefinition::WindowUDF(Arc::new(WindowUDF::from(self)))
            }
            _ => unreachable!(),
        }
    }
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

#[cfg(test)]
mod signature_tests {
    use super::*;
    #[test]
    fn nested_signature_controls_identity_and_validation() {
        let mut def = Definition {
            name: "name".into(),
            module: None,
            kind: Kind::Scalar,
            params: vec![],
            output: ValueType::Struct(vec![
                ("a".into(), ValueType::Int64),
                ("b".into(), ValueType::String),
            ]),
            origin: Source::Inline,
            source: "return null".into(),
            order_required: None,
        };
        let before = def.id();
        let published = def.published();
        assert_eq!(published.id(), before);
        assert_eq!(published.source.byte_len(), def.source.byte_len());
        assert!(published.module_source().is_none());
        assert!(!serde_json::to_string(&published)
            .unwrap()
            .contains("return null"));
        let json = serde_json::to_string(&def).unwrap();
        let parsed: Definition = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id(), before);
        if let ValueType::Struct(fields) = &mut def.output {
            fields.reverse();
        }
        assert_ne!(before, def.id());
        if let ValueType::Struct(fields) = &mut def.output {
            fields[0].0 = "A".into();
        }
        assert!(def.validate().is_err());
        def.output = ValueType::Int64;
        for _ in 0..32 {
            def.output = ValueType::Struct(vec![("v".into(), def.output)]);
        }
        assert!(def.validate().is_err());
        assert!(serde_json::from_str::<Definition>(&serde_json::to_string(&def).unwrap()).is_err());
    }
}
