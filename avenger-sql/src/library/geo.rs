//! The functions between a geometry and its well-known binary. A geometry is planar: it has no
//! coordinate reference system.

use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::{
        array::AsArray,
        datatypes::{DataType, FieldRef},
    },
    common::{Result, ScalarValue},
    logical_expr::{
        cast, ColumnarValue, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};

use super::{error::value_err, form::geometry_field, Function};

/// `$geometry_of_wkb(bytes)`: `bytes` as a geometry, with an error for bytes that are not
/// well-known binary.
#[derive(Debug, PartialEq, Eq, Hash)]
struct GeometryOfWkb {
    signature: Signature,
}

static GEOMETRY_OF_WKB: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(GeometryOfWkb {
        signature: Signature::exact(vec![DataType::BinaryView], Volatility::Immutable),
    }))
});

fn checked(bytes: &[u8]) -> Result<()> {
    match wkb::reader::read_wkb(bytes) {
        Ok(_) => Ok(()),
        Err(error) => value_err!("ST_GeomFromWKB takes well-known binary: {error}"),
    }
}

impl ScalarUDFImpl for GeometryOfWkb {
    fn name(&self) -> &str {
        "$geometry_of_wkb"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }

    fn return_field_from_args(&self, _: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(geometry_field(self.name())))
    }

    fn invoke_with_args(&self, mut args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let value = args.args.remove(0);
        match &value {
            ColumnarValue::Scalar(ScalarValue::BinaryView(Some(bytes))) => checked(bytes)?,
            ColumnarValue::Scalar(_) => {}
            ColumnarValue::Array(array) => {
                for bytes in array.as_binary_view().iter().flatten() {
                    checked(bytes)?;
                }
            }
        }
        Ok(value)
    }
}

const POINT: &str = "FROM_HEX('0101000000000000000000f03f0000000000000040')";

pub(super) fn functions() -> Vec<Function> {
    vec![
        Function::scalar(
            "ST_GeomFromWKB",
            "Returns the geometry that well-known binary describes.",
        )
        .description("Bytes that are not well-known binary are an error.")
        .param("wkb", "The well-known binary.")
        .form("(wkb: BYTES) -> GEOMETRY", |call| {
            Ok(GEOMETRY_OF_WKB.call(vec![cast(call.arg(0), DataType::BinaryView)]))
        })
        .example(
            &format!("TO_HEX(ST_AsBinary(ST_GeomFromWKB({POINT})))"),
            "'0101000000000000000000f03f0000000000000040'",
        ),
        Function::scalar(
            "ST_AsBinary",
            "Returns the well-known binary of a geometry.",
        )
        .param("geometry", "The geometry.")
        .form("(geometry: GEOMETRY) -> BYTES", |call| {
            Ok(cast(call.arg(0), DataType::Binary))
        })
        .example(
            &format!("ST_AsBinary(ST_GeomFromWKB({POINT})) = {POINT}"),
            "TRUE",
        ),
    ]
}
