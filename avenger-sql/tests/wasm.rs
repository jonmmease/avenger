#![cfg(not(target_arch = "wasm32"))]
use avenger_sql_wasm_functions::{Definition, Kind, Module, Parameter, Policy};
use avenger_wasmtime::Runtime;
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, Float64Array, Int64Array, ListArray},
        datatypes::Float64Type,
        record_batch::RecordBatch,
    },
    common::Result,
    prelude::*,
};
use std::sync::Arc;

fn guest(name: &str) -> Arc<Definition> {
    let module = Module::parse(
        std::fs::read(format!("../avenger-wasm-guest/fixtures/{name}/{name}.wasm"))
            .unwrap()
            .into(),
    )
    .unwrap();
    let m = &module.metadata().functions[0];
    Arc::new(Definition {
        name: name.into(),
        module: None,
        entry_point: "default".into(),
        path: format!("wasm/{name}.wasm"),
        digest: module.digest(),
        kind: m.kind,
        order_required: (m.kind == Kind::Window).then_some(true),
        params: m
            .inputs
            .iter()
            .enumerate()
            .map(|(i, p)| Parameter {
                name: format!("x{i}"),
                ty: p.ty.clone(),
                allowed: None,
                constant: p.constant,
            })
            .collect(),
        output: m.output.clone(),
        artifact: Some(Arc::new(module)),
    })
}
fn context(enabled: bool) -> (SessionContext, Arc<Runtime>) {
    let mut config = SessionConfig::new()
        .with_target_partitions(2)
        .with_batch_size(1024);
    let runtime = Arc::new(Runtime::new().unwrap());
    if enabled {
        config.set_extension(Arc::new(Policy(runtime.clone())))
    }
    let ctx = SessionContext::new_with_config(config);
    avenger_sql::register(&ctx).unwrap();
    (ctx, runtime)
}
fn frame(ctx: &SessionContext, n: usize) -> DataFrame {
    let a = Arc::new(Float64Array::from_iter_values(
        (0..n).map(|i| (i % 3) as f64),
    )) as ArrayRef;
    let k = Arc::new(Int64Array::from_iter_values(0..n as i64)) as ArrayRef;
    ctx.read_batch(RecordBatch::try_from_iter([("x", a), ("k", k)]).unwrap())
        .unwrap()
}

#[tokio::test]
async fn scalar_and_grouped_states() -> Result<()> {
    let (ctx, runtime) = context(true);
    let f = guest("square");
    let sq = f.expression(vec![col("x")], vec![], vec![], false);
    let rows = frame(&ctx, 3).select(vec![sq.clone()])?.collect().await?;
    assert_eq!(
        rows[0]
            .column(0)
            .as_primitive::<Float64Type>()
            .values()
            .as_ref(),
        &[0., 1., 4.]
    );
    let agg = guest("squares").expression(vec![col("x")], vec![], vec![], false);
    let grouped = frame(&ctx, 10_000)
        .aggregate(vec![col("k")], vec![agg.clone()])?
        .collect()
        .await?;
    assert_eq!(
        grouped.iter().map(RecordBatch::num_rows).sum::<usize>(),
        10_000
    );
    for batch in grouped {
        for i in 0..batch.num_rows() {
            let x = batch
                .column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(i)
                % 3;
            assert_eq!(
                batch.column(1).as_primitive::<Float64Type>().value(i),
                (x * x) as f64
            );
        }
    }
    let empty = frame(&ctx, 0)
        .aggregate(vec![], vec![agg])?
        .collect()
        .await?;
    assert!(empty[0].column(0).is_null(0));
    assert_eq!(runtime.stats().idle, 0);
    let (off, _) = context(false);
    assert!(frame(&off, 2).select(vec![sq])?.collect().await.is_err());
    Ok(())
}

#[tokio::test]
async fn ordered_partition_with_constant() -> Result<()> {
    let (ctx, _) = context(true);
    let list = ListArray::from_iter_primitive::<Float64Type, _, _>([
        Some([Some(2.)]),
        None,
        Some([Some(1.)]),
    ]);
    let keys = Int64Array::from(vec![2, 3, 1]);
    let df = ctx.read_batch(RecordBatch::try_from_iter([
        ("a", Arc::new(list) as ArrayRef),
        ("k", Arc::new(keys) as ArrayRef),
    ])?)?;
    let f = guest("partition");
    let expr = f.expression(
        vec![col("a"), lit(2i64)],
        vec![],
        vec![col("k").sort(true, false)],
        false,
    );
    let batches = df.window(vec![expr])?.collect().await?;
    let result = batches[0].column(2).as_struct();
    assert_eq!(result.column(0).as_primitive::<Float64Type>().value(0), 1.);
    assert_eq!(result.column(1).as_primitive::<Float64Type>().value(1), 6.);
    assert!(result.is_null(2));
    Ok(())
}
#[tokio::test]
async fn dropping_stream_cancels_call() -> Result<()> {
    let (ctx, runtime) = context(true);
    let call = guest("borrow").expression(vec![lit(-3.0f64)], vec![], vec![], false);
    let stream = frame(&ctx, 1).select(vec![call])?.execute_stream().await?;
    let start = std::time::Instant::now();
    while runtime.stats().active == 0 && start.elapsed().as_secs() < 5 {
        tokio::task::yield_now().await;
    }
    assert_eq!(runtime.stats().active, 1);
    drop(stream);
    while runtime.stats().active != 0 && start.elapsed().as_secs() < 6 {
        tokio::task::yield_now().await;
    }
    assert_eq!(runtime.stats().active, 0);
    assert_eq!(runtime.stats().idle, 0);
    Ok(())
}
