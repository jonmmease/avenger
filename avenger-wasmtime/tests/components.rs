#![cfg(not(target_arch = "wasm32"))]
use avenger_sql_wasm_functions::{
    transfer::{Output, Prepared, Request, Rows},
    Budget, Definition, Instance, Kind, Op, Owner, Parameter, ValueType,
};
use avenger_wasm_component::inspect;
use avenger_wasmtime::Runtime;
use datafusion::{
    arrow::array::{ArrayRef, Float64Array},
    common::Result,
};
use std::sync::Arc;

const RUST: &[u8] = include_bytes!("../../avenger-wasm-component/tests/fixtures/demo.wasm");
const CPP: &[u8] = include_bytes!("../../avenger-wasm-component/tests/fixtures/closed.wasm");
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
