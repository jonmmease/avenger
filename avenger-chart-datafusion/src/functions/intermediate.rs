//! A bounded handoff between chart constructors in one query. Arrow still
//! carries complete, portable bytes. Take the owned chart on an exact match
//! once, otherwise use the ordinary validated reader.
use arrow::array::{Array, AsArray};
use avenger_chart::{Chart, ChartError, Decode};
use prost::bytes::Bytes;
use std::{cell::RefCell, collections::HashMap, future::Future};

const MAX_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHARTS: usize = 64;

#[derive(Default)]
struct Pending {
    charts: HashMap<Bytes, (Chart, usize)>,
    size: usize,
}

tokio::task_local! {
    static PENDING: RefCell<Pending>;
}

/// Share intermediates only during this evaluation. Other tasks (including
/// worker partitions) can always read normal chart bytes.
pub async fn with_intermediates<F: Future>(work: F) -> F::Output {
    PENDING.scope(RefCell::default(), work).await
}

/// Encode a chart and offer it to the next constructor in the current query.
pub fn encode(mut chart: Chart) -> Result<Bytes, ChartError> {
    if !PENDING
        .try_with(|slot| slot.borrow().charts.len() < MAX_CHARTS)
        .unwrap_or(false)
    {
        return chart.to_bytes();
    }
    let streams = chart.retain_table_streams()?;
    let bytes = chart.to_bytes()?;
    // Tiny slices can keep large input buffers alive. Limit retained data
    // independently of the serialized size.
    let retained = chart
        .tables()
        .iter()
        .map(|t| t.get_array_memory_size())
        .chain(chart.values().iter().map(|v| v.get_array_memory_size()))
        .fold(bytes.len().saturating_add(streams), usize::saturating_add);
    if retained > MAX_BYTES {
        return Ok(bytes);
    }
    let _ = PENDING.try_with(|slot| {
        let mut pending = slot.borrow_mut();
        if pending.size + retained > MAX_BYTES {
            return;
        }
        if let Some((_, old)) = pending.charts.insert(bytes.clone(), (chart, retained)) {
            pending.size -= old;
        }
        pending.size += retained;
    });
    Ok(bytes)
}

/// Read chart children, consuming a matching scalar intermediate at most once.
pub fn children(array: &dyn Array) -> Result<Vec<Option<Chart>>, ChartError> {
    if array.len() == 1 && array.is_valid(0) {
        if let Some(column) = array.as_binary_view_opt() {
            let bytes = column.value(0);
            if let Ok(Some(chart)) = PENDING.try_with(|slot| {
                let mut pending = slot.borrow_mut();
                let (chart, retained) = pending.charts.remove(bytes)?;
                pending.size -= retained;
                Some(chart)
            }) {
                return Ok(vec![Some(chart)]);
            }
        }
    }
    avenger_chart::charts_from_arrow(array, Decode::Auto)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use arrow::array::BinaryViewArray;
    use avenger_chart::proto::Layout;

    #[tokio::test]
    async fn handoff_is_single_use_and_scoped_to_one_execution() {
        let chart = Chart::builder(Layout::builder().id("child"))
            .build()
            .unwrap();
        let bytes = chart.to_bytes().unwrap();
        let array = BinaryViewArray::from(vec![bytes.as_ref()]);
        let pending = || PENDING.with(|slot| slot.borrow().charts.len());
        with_intermediates(async {
            assert_eq!(encode(chart.clone()).unwrap(), bytes);
            assert_eq!(pending(), 1);
            let invalid = BinaryViewArray::from(vec![b"invalid".as_slice()]);
            assert!(children(&invalid).is_err());
            with_intermediates(async {
                assert_eq!(pending(), 0);
                assert_eq!(children(&array).unwrap()[0].as_ref(), Some(&chart));
            })
            .await;
            assert_eq!(pending(), 1);
            for _ in 0..2 {
                assert_eq!(children(&array).unwrap()[0].as_ref(), Some(&chart));
                assert_eq!(pending(), 0);
            }
        })
        .await;
        assert!(PENDING.try_with(|_| ()).is_err());
    }
}
