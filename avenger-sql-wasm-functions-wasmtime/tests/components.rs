#![cfg(not(target_arch = "wasm32"))]
use avenger_sql_wasm_functions::{
    transfer::{Output, Prepared, Request, Rows},
    Budget, Definition, Instance, Kind, Op, Owner, Parameter, ValueType,
};
use avenger_sql_wasm_functions_interface::inspect;
use avenger_sql_wasm_functions_wasmtime::Runtime;
use datafusion::{
    arrow::array::{ArrayRef, Float64Array},
    common::Result,
};
use std::sync::Arc;

const RUST: &[u8] =
    include_bytes!("../../avenger-sql-wasm-functions-interface/tests/fixtures/demo.wasm");
const CPP: &[u8] =
    include_bytes!("../../avenger-sql-wasm-functions-interface/tests/fixtures/closed.wasm");
fn square(instance: Instance) -> Arc<Definition> {
    let m = inspect(RUST).unwrap();
    let entry = "avenger:demo/functions#square";
    Arc::new(Definition {
        name: "square".into(),
        module: None,
        path: "demo.wasm".into(),
        kind: Kind::Scalar,
        params: vec![Parameter {
            name: "x".into(),
            ty: ValueType::Float64,
            allowed: None,
            constant: false,
        }],
        output: ValueType::Float64,
        table: None,
        order_required: None,
        instance,
        entry_point: entry.into(),
        digest: m.interface().digest,
        functions: Definition::signatures(m.interface(), Kind::Scalar, entry).unwrap(),
        artifact: Some(Arc::new(m)),
    })
}
fn run(owner: &Owner, d: &Arc<Definition>, a: ArrayRef) -> Result<ArrayRef> {
    let plan = d.bind()?;
    let r = Request {
        op: Op::Scalar,
        rows: a.len(),
        groups: 0,
        columns: &[a],
        states: &[],
        ranges: &[],
    };
    let call = Prepared::new(&plan, r, Rows::Exact)?;
    let Output::Column(out) = owner.lease().execute(&Budget::default(), &call)? else {
        panic!()
    };
    Ok(out)
}
#[test]
fn reusable_and_fresh_instances_share_only_compilation() -> Result<()> {
    let runtime = Arc::new(Runtime::new()?);
    let owner = Owner::new(runtime.clone());
    let a = Arc::new(Float64Array::from(vec![Some(9.), None, Some(-3.)]).slice(1, 2));
    for mode in [Instance::Reuse, Instance::Fresh] {
        let d = square(mode);
        for _ in 0..2 {
            let out = run(&owner, &d, a.clone())?;
            assert_eq!(
                out.as_any().downcast_ref::<Float64Array>().unwrap(),
                &Float64Array::from(vec![None, Some(9.)])
            );
        }
    }
    let stats = runtime.stats();
    assert_eq!((stats.compilations, stats.created, stats.idle), (1, 3, 1));
    owner.close();
    assert_eq!(runtime.stats().idle, 0);
    let mut config = SessionConfig::new();
    config.set_extension(Arc::new(Policy(runtime.clone())));
    config.set_extension(Arc::new(owner.lease()));
    assert!(Scope::start(&config).is_err());
    assert!(run(&owner, &square(Instance::Reuse), a).is_err());
    Ok(())
}

#[test]
fn simultaneous_graphs_share_code() -> Result<()> {
    let runtime = Arc::new(Runtime::new()?);
    std::thread::scope(|scope| {
        let barrier = std::sync::Barrier::new(2);
        let barrier = Arc::new(barrier);
        for _ in 0..2 {
            let barrier = barrier.clone();
            let runtime = runtime.clone();
            scope.spawn(move || {
                let d = square(Instance::Reuse);
                let owner = Owner::new(runtime);
                barrier.wait();
                run(&owner, &d, Arc::new(Float64Array::from(vec![4.]))).unwrap();
            });
        }
    });
    let stats = runtime.stats();
    assert_eq!((stats.compilations, stats.created, stats.idle), (1, 2, 0));
    Ok(())
}

/// Calls of one function from several threads each get an instance, and the instances stay for
/// the calls that follow.
#[test]
fn calls_at_once_keep_an_instance_each_for_later_calls() -> Result<()> {
    let runtime = Arc::new(Runtime::new()?);
    let owner = Owner::new(runtime.clone());
    let d = square(Instance::Reuse);
    let threads = 4;
    let barrier = std::sync::Barrier::new(threads);
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                barrier.wait();
                for _ in 0..50 {
                    let out = run(&owner, &d, Arc::new(Float64Array::from(vec![4.]))).unwrap();
                    let out = out.as_any().downcast_ref::<Float64Array>().unwrap();
                    assert_eq!(out.value(0), 16.);
                }
            });
        }
    });
    let stats = runtime.stats();
    assert!((1..=threads).contains(&stats.created), "{}", stats.created);
    assert_eq!((stats.idle, stats.active), (stats.created, 0));
    run(&owner, &d, Arc::new(Float64Array::from(vec![4.])))?;
    assert_eq!(runtime.stats().created, stats.created);
    Ok(())
}

/// The functions of one component share its instances. A function that takes a fresh instance
/// for each call takes none of them and leaves none.
#[test]
fn functions_of_one_component_share_its_instances() -> Result<()> {
    use datafusion::arrow::array::Int64Array;
    let runtime = Arc::new(Runtime::new()?);
    let owner = Owner::new(runtime.clone());
    let floats = reverses("reverse-maybe-f64s", ValueType::Float64);
    let ints = reverses("reverse-maybe-s64s", ValueType::Int64);
    let float = || Arc::new(Float64Array::from(vec![1., 2.]));
    run(&owner, &floats, float())?;
    run(&owner, &ints, Arc::new(Int64Array::from(vec![1, 2])))?;
    run(&owner, &floats, float())?;
    let stats = runtime.stats();
    assert_eq!((stats.created, stats.idle), (1, 1));
    let mut fresh = floats.clone();
    Arc::make_mut(&mut fresh).instance = Instance::Fresh;
    for _ in 0..2 {
        run(&owner, &fresh, float())?;
    }
    let stats = runtime.stats();
    assert_eq!((stats.created, stats.idle), (3, 1));
    Ok(())
}

#[test]
fn composed_cpp_errors_discard_instances_and_allow_recovery() -> Result<()> {
    let checked = inspect(CPP).unwrap();
    let runtime = Arc::new(Runtime::new()?);
    let owner = Owner::new(runtime.clone());
    let mut d = square(Instance::Reuse);
    let def = Arc::make_mut(&mut d);
    def.entry_point = "avenger:fixture/math#square".into();
    def.functions = Definition::signatures(checked.interface(), Kind::Scalar, &def.entry_point)?;
    def.digest = checked.interface().digest;
    def.artifact = Some(Arc::new(checked));
    let input = |v| Arc::new(Float64Array::from(vec![v]));
    let err = run(&owner, &d, input(-1.)).unwrap_err();
    assert!(err.to_string().contains("negative input"), "{err}");
    assert_eq!(runtime.stats().idle, 0);
    assert_eq!(
        run(&owner, &d, input(3.))?
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap()
            .value(0),
        9.
    );
    assert_eq!(runtime.stats().created, 2);
    Ok(())
}
use avenger_sql_wasm_functions::{bind, Policy, Scope};
use datafusion::{
    arrow::{
        array::{AsArray, Int64Array, ListArray},
        datatypes::Float64Type,
        record_batch::RecordBatch,
    },
    prelude::*,
};

fn context() -> Result<(SessionContext, Scope, Arc<Runtime>)> {
    let runtime = Arc::new(Runtime::new()?);
    let mut config = SessionConfig::new().with_target_partitions(2);
    config.set_extension(Arc::new(Policy(runtime.clone())));
    let scope = Scope::start(&config)?;
    scope.install(&mut config);
    Ok((SessionContext::new_with_config(config), scope, runtime))
}
async fn collect(ctx: &SessionContext, df: DataFrame) -> Result<Vec<RecordBatch>> {
    let plan = bind(df.into_unoptimized_plan(), ctx.state().config())?;
    ctx.execute_logical_plan(plan).await?.collect().await
}

#[tokio::test]
async fn scalar_requires_authority_and_preserves_row_count() -> Result<()> {
    let (ctx, _guard, runtime) = context()?;
    let values = Float64Array::from_iter_values((0..18_000).map(|x| x as f64));
    let input = ctx.read_batch(RecordBatch::try_from_iter([(
        "x",
        Arc::new(values) as ArrayRef,
    )])?)?;
    let sq = square(Instance::Reuse);
    let expr = |x| sq.expression(vec![x], vec![], vec![], false);
    let df = input.select(vec![expr(col("x")), expr(lit(-4_f64))])?;
    assert!(df.clone().collect().await.is_err());
    assert_eq!(runtime.stats().created, 0);
    let batches = collect(&ctx, df).await?;
    let mut i = 0;
    for b in batches {
        for row in 0..b.num_rows() {
            assert_eq!(
                b.column(0).as_primitive::<Float64Type>().value(row),
                (i as f64).powi(2)
            );
            assert_eq!(b.column(1).as_primitive::<Float64Type>().value(row), 16.);
            i += 1;
        }
    }
    assert_eq!(i, 18000);
    Ok(())
}
#[tokio::test]
async fn ordered_fixed_size_list_window() -> Result<()> {
    let (ctx, _guard, _) = context()?;
    let features = ListArray::from_iter_primitive::<Float64Type, _, _>([
        Some([Some(5.), Some(9.)]),
        Some([Some(1.), Some(2.)]),
    ]);
    let df = ctx.read_batch(RecordBatch::try_from_iter([
        ("x", Arc::new(features) as ArrayRef),
        ("k", Arc::new(Int64Array::from(vec![2, 1])) as ArrayRef),
    ])?)?;
    let mut d = square(Instance::Reuse);
    let m = Arc::make_mut(&mut d);
    m.entry_point = "avenger:demo/functions#project".into();
    m.kind = Kind::Window;
    m.functions = Definition::signatures(
        m.artifact.as_ref().unwrap().interface(),
        m.kind,
        &m.entry_point,
    )?;
    m.params[0].ty = ValueType::Array(Box::new(ValueType::Float64));
    m.params.push(Parameter {
        name: "bias".into(),
        ty: ValueType::Int64,
        constant: true,
        allowed: None,
    });
    m.output = ValueType::Struct(vec![
        ("x".into(), ValueType::Float64),
        ("y".into(), ValueType::Float64),
    ]);
    m.order_required = Some(true);
    let window = d.expression(
        vec![col("x"), lit(2_i64)],
        vec![],
        vec![col("k").sort(true, false)],
        false,
    );
    let rows = collect(
        &ctx,
        df.select(vec![col("k"), window])?
            .sort(vec![col("k").sort(true, false)])?,
    )
    .await?;
    let results = rows
        .iter()
        .flat_map(|b| {
            b.column(1)
                .as_struct()
                .column(0)
                .as_primitive::<Float64Type>()
                .values()
                .iter()
                .copied()
        })
        .collect::<Vec<_>>();
    assert_eq!(results, [3., 7.]);
    Ok(())
}
#[tokio::test]
async fn grouped_sum_merges_interleaved_partials_and_initializes_empty_input() -> Result<()> {
    let (ctx, _guard, _) = context()?;
    let mut d = square(Instance::Reuse);
    let m = Arc::make_mut(&mut d);
    m.entry_point = "avenger:demo/grouped-sum".into();
    m.kind = Kind::Aggregate;
    m.functions = Definition::signatures(
        m.artifact.as_ref().unwrap().interface(),
        m.kind,
        &m.entry_point,
    )?;
    let values = Float64Array::from(
        (0..24000)
            .map(|i| {
                if i % 3 == 0 {
                    None
                } else {
                    Some((i % 3) as f64)
                }
            })
            .collect::<Vec<_>>(),
    );
    let keys = Int64Array::from_iter_values((0..24000).map(|x| x % 3));
    let df = ctx.read_batch(RecordBatch::try_from_iter([
        ("x", Arc::new(values) as ArrayRef),
        ("k", Arc::new(keys) as ArrayRef),
    ])?)?;
    let agg = d.expression(vec![col("x")], vec![], vec![], false);
    let grouped = df
        .clone()
        .repartition(Partitioning::RoundRobinBatch(2))?
        .aggregate(vec![col("k")], vec![agg.clone()])?
        .sort(vec![col("k").sort(true, false)])?;
    let out = collect(&ctx, grouped).await?;
    assert_eq!(
        out.iter()
            .flat_map(|b| b.column(1).as_primitive::<Float64Type>().iter())
            .collect::<Vec<_>>(),
        [None, Some(8000.), Some(16000.)]
    );
    let empty = df.filter(lit(false))?.aggregate(vec![], vec![agg])?;
    let empty = collect(&ctx, empty).await?;
    assert!(empty[0].column(0).is_null(0));
    Ok(())
}

const LISTS: &[u8] =
    include_bytes!("../../avenger-sql-wasm-functions-interface/tests/fixtures/lists.wasm");

/// The scalar function of the export `entry` of the lists fixture, over one column of `ty`.
fn reverses(entry: &str, ty: ValueType) -> Arc<Definition> {
    let m = inspect(LISTS).unwrap();
    Arc::new(Definition {
        name: "reverse".into(),
        module: None,
        path: "lists.wasm".into(),
        kind: Kind::Scalar,
        params: vec![Parameter {
            name: "x".into(),
            ty: ty.clone(),
            allowed: None,
            constant: false,
        }],
        output: ty,
        table: None,
        order_required: None,
        instance: Instance::Reuse,
        entry_point: entry.into(),
        digest: m.interface().digest,
        functions: Definition::signatures(m.interface(), Kind::Scalar, entry).unwrap(),
        artifact: Some(Arc::new(m)),
    })
}

#[test]
fn list_columns_pass_through_typed_calls() -> Result<()> {
    use datafusion::arrow::array::{BinaryArray, BooleanArray, Int64Array, StringViewArray};
    let owner = Owner::new(Arc::new(Runtime::new()?));
    let big = (0..=255).collect::<Vec<u8>>();
    let cases: Vec<(&str, ValueType, ArrayRef, ArrayRef)> = vec![
        (
            "reverse-maybe-rows",
            ValueType::Bytes,
            Arc::new(BinaryArray::from(vec![Some(&big[..]), None, Some(&[][..])])),
            Arc::new(BinaryArray::from(vec![Some(&[][..]), None, Some(&big[..])])),
        ),
        (
            "reverse-maybe-f64s",
            ValueType::Float64,
            Arc::new(Float64Array::from(vec![Some(1.5), None, Some(-2.)])),
            Arc::new(Float64Array::from(vec![Some(-2.), None, Some(1.5)])),
        ),
        (
            "reverse-maybe-s64s",
            ValueType::Int64,
            Arc::new(Int64Array::from(vec![Some(i64::MIN), None, None])),
            Arc::new(Int64Array::from(vec![None, None, Some(i64::MIN)])),
        ),
        (
            "reverse-maybe-bools",
            ValueType::Boolean,
            Arc::new(BooleanArray::from(vec![Some(true), Some(false), None])),
            Arc::new(BooleanArray::from(vec![None, Some(false), Some(true)])),
        ),
        (
            "reverse-maybe-texts",
            ValueType::String,
            Arc::new(StringViewArray::from(vec![Some("é水"), None, Some("")])),
            Arc::new(StringViewArray::from(vec![Some(""), None, Some("é水")])),
        ),
    ];
    for (entry, ty, input, expected) in cases {
        let out = run(&owner, &reverses(entry, ty), input)?;
        assert_eq!(&out, &expected, "{entry}");
    }
    let failing = reverses("fail", ValueType::Float64);
    let error = run(&owner, &failing, Arc::new(Float64Array::from(vec![1., 2.]))).unwrap_err();
    assert!(error.to_string().contains("failed with 2 rows"), "{error}");
    Ok(())
}
