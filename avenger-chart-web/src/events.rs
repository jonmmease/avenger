//! The frames of the events of a view, as a page passes them: the rows of the events that a
//! chart captured, which a graph of the page's queries appends to the log of its document.

use arrow::{error::ArrowError, ipc::writer::StreamWriter};
use avenger_chart::events::{frame, Event};

/// The frame of the events `rows`, in their order, as the bytes of an Arrow IPC stream of one
/// batch with the columns of `avenger_chart::events`. A view gives these bytes to its
/// `onEvents`.
pub fn frame_bytes(rows: &[Event]) -> Result<Vec<u8>, ArrowError> {
    let batch = frame(rows);
    let mut writer = StreamWriter::try_new(Vec::new(), &batch.schema())?;
    writer.write(&batch)?;
    writer.into_inner()
}
