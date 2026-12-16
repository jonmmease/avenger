use avenger_sql_wasm_functions::{abi::Lifetime, validate, Kind};

#[test]
fn independent_guest_signatures() {
    for (path, kind, lifetime) in [
        ("square/square", Kind::Scalar, Lifetime::Reusable),
        ("c/square", Kind::Scalar, Lifetime::SingleCall),
        ("borrow/borrow", Kind::Scalar, Lifetime::Reusable),
        ("squares/squares", Kind::Aggregate, Lifetime::Reusable),
        ("partition/partition", Kind::Window, Lifetime::Reusable),
    ] {
        let bytes = std::fs::read(format!("../avenger-wasm-guest/fixtures/{path}.wasm")).unwrap();
        let m = validate(&bytes).unwrap_or_else(|e| panic!("{path}: {e}"));
        assert_eq!((m.functions[0].kind, m.lifetime), (kind, lifetime));
        assert_eq!(
            m.functions[0].inputs.len(),
            if kind == Kind::Window { 2 } else { 1 }
        );
    }
}
