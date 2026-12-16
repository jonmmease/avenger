use avenger_wasm_guest::State;
#[derive(State, PartialEq, Debug)]
struct Pair {
    sum: Option<f64>,
    n: u64,
}

#[test]
fn reject_bad_state() {
    let state = Pair {
        sum: Some(3.25),
        n: 17,
    };
    let mut bytes = state.encode().unwrap();
    assert_eq!(Pair::decode(&bytes).unwrap(), state);
    assert!(Pair::decode(&bytes[..8]).is_err());
    bytes.push(0);
    assert!(Pair::decode(&bytes).is_err());
    bytes[0] = 9;
    assert!(Pair::decode(&bytes).is_err());
}
