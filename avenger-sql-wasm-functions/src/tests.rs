use super::*;
use avenger_sql_wasm_functions_interface::inspect;
use datafusion::arrow::array::{ArrayRef, Float64Array, ListArray};
use datafusion::arrow::datatypes::Float64Type;
use transfer::{Prepared, Request, Rows};

pub(crate) fn def(kind: Kind) -> Definition {
    let m = inspect(
        &include_bytes!("../../avenger-sql-wasm-functions-interface/tests/fixtures/demo.wasm")[..],
    )
    .unwrap();
    let entry = match kind {
        Kind::Table => unreachable!("the demo component has only expression exports"),
        Kind::Scalar => "avenger:demo/functions#square",
        Kind::Window => "avenger:demo/functions#project",
        Kind::Aggregate => "avenger:demo/grouped-sum",
    };
    let mut d = Definition {
        name: "square".into(),
        module: None,
        path: "guest.wasm".into(),
        kind,
        params: vec![Parameter {
            name: "x".into(),
            ty: ValueType::Float64,
            allowed: None,
            constant: false,
        }],
        output: ValueType::Float64,
        table: None,
        order_required: None,
        instance: Instance::Reuse,
        entry_point: entry.into(),
        digest: m.interface().digest,
        functions: Definition::signatures(m.interface(), kind, entry).unwrap(),
        artifact: Some(Arc::new(m)),
    };
    if kind == Kind::Window {
        d.params[0].ty = ValueType::Array(Box::new(ValueType::Float64));
        d.params.push(Parameter {
            name: "neighbors".into(),
            ty: ValueType::Int64,
            allowed: None,
            constant: true,
        });
        d.output = ValueType::Struct(vec![
            ("X".into(), ValueType::Float64),
            ("y".into(), ValueType::Float64),
        ]);
    }
    d
}
#[test]
fn identity_and_snapshot_are_independent() {
    for kind in [Kind::Scalar, Kind::Window, Kind::Aggregate] {
        let d = Arc::new(def(kind));
        let plan = d.bind().unwrap();
        let mut decoded: Definition =
            serde_json::from_slice(&serde_json::to_vec(&*d).unwrap()).unwrap();
        assert_eq!(plan.id(), decoded.id());
        assert!(decoded.checked().is_err());
        decoded.instance = Instance::Fresh;
        assert_ne!(plan.id(), decoded.id());
        decoded.functions[0].params.clear();
        assert!(Arc::new(decoded).bind().is_err());
    }
}
#[test]
fn fixed_size_lists_have_equal_lengths_and_fields_are_ordered() {
    let mut d = def(Kind::Window);
    let plan = Arc::new(d.clone()).bind().unwrap();
    let ValueType::Struct(fields) = &mut d.output else {
        unreachable!()
    };
    fields.reverse();
    assert!(Arc::new(d).bind().is_err());
    for n in 1..=2 {
        let m = ListArray::from_iter_primitive::<Float64Type, _, _>([
            Some(vec![Some(1.)]),
            Some(vec![Some(2.); n]),
        ]);
        let a: [ArrayRef; 2] = [
            Arc::new(m),
            Arc::new(datafusion::arrow::array::Int64Array::from(vec![
                None::<i64>,
            ])),
        ];
        let r = Request {
            op: Op::Partition,
            rows: 2,
            columns: &a,
            groups: 0,
            ranges: &[],
            states: &[],
        };
        assert_eq!(Prepared::new(&plan, r, Rows::Exact).is_ok(), n == 1);
    }
}
#[test]
fn preflight_charges_repeated_rows_and_rebases_mask() {
    let plan = Arc::new(def(Kind::Scalar)).bind().unwrap();
    let a: [ArrayRef; 1] = [Arc::new(
        Float64Array::from(vec![Some(2.), None, Some(1.)]).slice(1, 2),
    )];
    let r = Request {
        op: Op::Scalar,
        rows: 2,
        columns: &a,
        groups: 0,
        ranges: &[],
        states: &[],
    };
    let p = Prepared::new(&plan, r, Rows::Exact).unwrap();
    assert_eq!(p.cost(), 6 * 40 + 14);
    assert!(Prepared::new(
        &plan,
        Request {
            rows: usize::MAX,
            ..r
        },
        Rows::Broadcast(&[true])
    )
    .is_err());
}
#[test]
fn state_is_typed_and_consumed_exactly() {
    let mut d = def(Kind::Aggregate);
    let plan = Arc::new(d.clone()).bind().unwrap();
    d.functions[2].params[1].1 = Type::List(Box::new(Type::U8));
    assert!(Arc::new(d).bind().is_err());
    for (payload, valid) in [
        (&[0][..], true),
        (&[1, 0], false),
        (&[0, 0], false),
        (&[2], false),
    ] {
        let r = Request {
            op: Op::Finalize,
            groups: 1,
            columns: &[],
            states: &[payload],
            ranges: &[],
            rows: 0,
        };
        assert_eq!(Prepared::new(&plan, r, Rows::Exact).is_ok(), valid);
    }
}

#[test]
fn initialize_preflights_group_count() {
    let plan = Arc::new(def(Kind::Aggregate)).bind().unwrap();
    let req = Request {
        op: Op::Initialize,
        groups: u32::MAX as usize,
        columns: &[],
        states: &[],
        ranges: &[],
        rows: 0,
    };
    assert!(Prepared::new(&plan, req, Rows::Exact).is_err());
}
