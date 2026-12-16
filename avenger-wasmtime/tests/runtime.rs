#![cfg(not(target_arch = "wasm32"))]
use avenger_wasm::{
    abi::Op,
    frame::{Output, Request},
    Budget, Lease, Module, Owner,
};
use avenger_wasmtime::Runtime;
use datafusion::{
    arrow::{array::*, datatypes::*},
    common::Result,
};
use std::{
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

fn fixture(name: &str) -> Module {
    let path = format!("../avenger-guest/fixtures/{name}.wasm");
    Module::parse(std::fs::read(path).unwrap().into()).unwrap()
}
fn scalar(lease: &Lease, m: &Module, id: &str, x: f64, b: &Budget) -> Result<Option<f64>> {
    let cols = [Arc::new(Float64Array::from(vec![Some(x), None])) as ArrayRef];
    let Output::Column(y) = lease.call(
        id,
        m,
        b,
        Request {
            op: Op::Scalar,
            columns: &cols,
            rows: 2,
            groups: 0,
            ranges: &[],
            states: &[],
        },
    )?
    else {
        panic!()
    };
    assert!(y.is_null(1));
    Ok(y.as_primitive::<Float64Type>().iter().next().unwrap())
}
#[test]
fn reuse_and_isolation() {
    let engine = Arc::new(Runtime::new().unwrap());
    let owner = Owner::new(engine.clone());
    let lease = owner.lease();
    let m = fixture("square/square");
    engine
        .compiler()
        .package(
            m.bytes().to_vec(),
            Instant::now() + Duration::from_secs(5),
            &std::sync::atomic::AtomicBool::new(false),
            |_| true,
        )
        .unwrap();
    assert_eq!(engine.stats().created, 0);
    let call = |id, x| scalar(&lease, &m, id, x, &Budget::default()).unwrap();
    assert_eq!(call("a", 3.), Some(9.));
    assert_eq!(call("a", 2.), Some(4.));
    assert_eq!(engine.stats().created, 1);
    call("b", 4.);
    assert_eq!(engine.stats().created, 2);
    let clone = owner.clone();
    drop(owner);
    call("a", 4.);
    assert_eq!(engine.stats().idle, 2);
    let sibling = Owner::new(engine.clone());
    scalar(&sibling.lease(), &m, "a", 1., &Budget::default()).unwrap();
    assert_eq!(engine.stats().created, 3);
    assert_eq!(engine.stats().compilations, 1);
    clone.close();
    assert!(scalar(&lease, &m, "a", 1., &Budget::default()).is_err());
    assert_eq!(engine.stats().idle, 1);
    drop(sibling);
    assert_eq!(engine.stats().idle, 0);
}
#[test]
fn failure_and_growth_discard_the_store() {
    let engine = Arc::new(Runtime::new().unwrap());
    let owner = Owner::new(engine.clone());
    let m = fixture("borrow/borrow");
    let call = |x| scalar(&owner.lease(), &m, "id", x, &Budget::default());
    for x in [-1., -2., -4., -5.] {
        assert_eq!(call(3.).unwrap(), Some(3.));
        assert_eq!(engine.stats().idle, 1);
        if x == -5. {
            assert_eq!(call(x).unwrap(), Some(x))
        } else {
            assert!(call(x).is_err())
        }
        assert_eq!(engine.stats().idle, 0);
    }
    let budget = Budget::default();
    budget
        .start
        .set(std::time::Instant::now() - Duration::from_secs(31))
        .unwrap();
    assert!(scalar(&owner.lease(), &m, "id", 1., &budget).is_err());
    assert_eq!(engine.stats().created, 4);
}
#[test]
fn portable_square_and_eviction() {
    for cap in [0, 32 << 20] {
        let engine = Arc::new(Runtime::with_idle_limit(cap).unwrap());
        let owner = Owner::new(engine.clone());
        let c = fixture("c/square");
        let rust = fixture("square/square");
        for i in 0..12 {
            let x = i as f64;
            let call = |m: &Module| {
                scalar(&owner.lease(), m, &i.to_string(), x, &Budget::default()).unwrap()
            };
            assert_eq!(call(&c), call(&rust));
            assert_eq!(
                engine.stats().idle,
                if cap == 0 { 0 } else { (i + 1).min(8) }
            );
            assert!(engine.stats().idle_bytes <= cap);
        }
    }
}
#[test]
fn groups_and_partition() {
    let engine = Arc::new(Runtime::new().unwrap());
    let owner = Owner::new(engine.clone());
    let lease = owner.lease();
    let m = fixture("squares/squares");
    let b = Budget::default();
    let run = |op, cols: &[ArrayRef], ranges: &[u32], s: &[Vec<u8>]| {
        let states = s.iter().map(Vec::as_slice).collect::<Vec<_>>();
        lease
            .call(
                "sum",
                &m,
                &b,
                Request {
                    op,
                    columns: cols,
                    rows: cols.first().map_or(0, |c| c.len()),
                    groups: 2,
                    ranges,
                    states: &states,
                },
            )
            .unwrap()
    };
    let Output::States(z) = run(Op::Initialize, &[], &[], &[]) else {
        panic!()
    };
    let Output::States(part) = run(
        Op::Update,
        &[Arc::new(Float64Array::from(vec![Some(2.), None, Some(3.)]))],
        &[0, 2, 3],
        &z,
    ) else {
        panic!()
    };
    let Output::States(merged) = run(Op::Merge, &[], &[0, 2, 2], &part) else {
        panic!()
    };
    let Output::Column(result) = run(Op::Finalize, &[], &[], &merged) else {
        panic!()
    };
    assert_eq!(
        result.as_primitive::<Float64Type>(),
        &Float64Array::from(vec![Some(13.), None])
    );
    assert_eq!(engine.stats().created, 1);
    let m = fixture("partition/partition");
    let rows = ListArray::from_iter_primitive::<Float64Type, _, _>([
        Some([Some(3.), None]),
        None,
        Some([Some(4.), Some(5.)]),
    ]);
    let Output::Column(result) = lease
        .call(
            "p",
            &m,
            &b,
            Request {
                op: Op::Partition,
                columns: &[Arc::new(rows), Arc::new(Int64Array::from(vec![2]))],
                rows: 3,
                groups: 0,
                ranges: &[],
                states: &[],
            },
        )
        .unwrap()
    else {
        panic!()
    };
    let s = result.as_struct();
    assert_eq!(
        s.column(1).as_primitive::<Float64Type>(),
        &Float64Array::from(vec![Some(24.), None, Some(24.)])
    );
    assert!(s.is_null(1));
}

#[test]
fn interrupt_loop() {
    if std::env::var_os("AVENGER_LOOP_CHILD").is_none() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "interrupt_loop"])
            .env("AVENGER_LOOP_CHILD", "1")
            .spawn()
            .unwrap();
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            if start.elapsed() > Duration::from_secs(12) {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("guest loop survived cancellation")
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    let engine = Arc::new(Runtime::new().unwrap());
    let owner = Owner::new(engine.clone());
    let m = fixture("borrow/borrow");
    let b = Budget::default();
    let call = |budget: &Budget, x| scalar(&owner.lease(), &m, "loop", x, budget);
    call(&b, 1.).unwrap();
    let flag = b.cancelled.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        flag.store(true, Ordering::Release)
    });
    assert!(call(&b, -3.).unwrap_err().to_string().contains("cancelled"));
    assert_eq!(engine.stats().idle, 0);
    assert_eq!(call(&Budget::default(), 5.).unwrap(), Some(5.));
}

#[test]
fn revoke_while_busy() {
    let engine = Arc::new(Runtime::new().unwrap());
    let owner = Owner::new(engine.clone());
    let m = fixture("borrow/borrow");
    let b = Budget::default();
    scalar(&owner.lease(), &m, "a", 1., &b).unwrap();
    let mut handles = vec![];
    for _ in 0..5 {
        let lease = owner.lease();
        let m = m.clone();
        let b = b.clone();
        handles.push(std::thread::spawn(move || scalar(&lease, &m, "a", -3., &b)));
    }
    let until = Instant::now() + Duration::from_secs(3);
    while engine.stats().active < 4 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2))
    }
    let active = engine.stats().active;
    owner.close();
    for handle in handles {
        assert!(handle.join().unwrap().is_err())
    }
    assert_eq!(active, 4);
    let stats = engine.stats();
    assert_eq!(stats.active, 0);
    assert_eq!(stats.idle, 0);
    assert_eq!(stats.compilations, 1);
}
