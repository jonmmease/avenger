//! Hit parameter encoding for deferred custom tooltip requests.

use std::sync::Arc;

use arrow::{
    array::ArrayRef,
    datatypes::{Field, Schema},
    error::ArrowError,
    ipc::writer::StreamWriter,
    record_batch::RecordBatch,
};

/// Encodes one-row captured tooltip parameters as an Arrow IPC stream.
/// Returns `Ok(None)` when `params` is empty.
pub fn params_bytes(params: &[(String, ArrayRef)]) -> Result<Option<Vec<u8>>, ArrowError> {
    if params.is_empty() {
        return Ok(None);
    }
    let fields: Vec<Field> = params
        .iter()
        .map(|(name, col)| Field::new(name, col.data_type().clone(), true))
        .collect();
    let columns: Vec<ArrayRef> = params.iter().map(|(_, col)| col.clone()).collect();
    let schema = Arc::new(Schema::new(fields));
    let batch = RecordBatch::try_new(schema.clone(), columns)?;
    let mut writer = StreamWriter::try_new(Vec::new(), &schema)?;
    writer.write(&batch)?;
    writer.finish()?;
    Ok(Some(writer.into_inner()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::{
        array::{AsArray, Float64Array, Int64Array, StringArray},
        ipc::reader::StreamReader,
    };

    #[test]
    fn params_bytes_handles_empty_and_round_trips_typed_nulls() {
        assert_eq!(params_bytes(&[]).unwrap(), None);

        let params: Vec<(String, ArrayRef)> = vec![
            (
                "__tooltip_0_0".to_string(),
                Arc::new(StringArray::from(vec![Some("Atlas")])),
            ),
            (
                "__tooltip_0_1".to_string(),
                Arc::new(Int64Array::from(vec![Some(42)])),
            ),
            (
                "__tooltip_0_2".to_string(),
                Arc::new(Float64Array::from(vec![None::<f64>])),
            ),
        ];

        let bytes = params_bytes(&params).unwrap().expect("expected IPC bytes");
        let mut reader = StreamReader::try_new(bytes.as_slice(), None).unwrap();
        let batch = reader.next().unwrap().unwrap();
        assert!(reader.next().is_none());
        assert_eq!(batch.num_rows(), 1);
        assert_eq!(batch.num_columns(), 3);
        assert_eq!(batch.schema().field(0).name(), "__tooltip_0_0");
        assert_eq!(batch.column(0).as_string::<i32>().value(0), "Atlas");
        assert_eq!(
            batch
                .column(1)
                .as_primitive::<arrow::datatypes::Int64Type>()
                .value(0),
            42
        );
        assert!(batch.column(2).is_null(0));
    }
}
