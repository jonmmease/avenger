use avenger_wasm_guest::{
    arrow::{Array, Float64Array},
    Result,
};
use std::cell::RefCell;
thread_local! {static ESCAPE:RefCell<Option<Float64Array>>=const{RefCell::new(None)};}

#[avenger_wasm_guest::scalar]
fn identity(x: &Float64Array) -> Result<Float64Array> {
    if !x.is_empty() && x.is_valid(0) {
        match x.value(0) as i32 {
            -1 => ESCAPE.with_borrow_mut(|slot| *slot = Some(x.clone())),
            -2 => return Err("fixture error".into()),
            -3 => loop {
                std::hint::spin_loop()
            },
            -4 => panic!("fixture trap"),
            -5 => {
                std::hint::black_box(vec![1u8; 10 << 20]);
            }
            _ => (),
        }
    }
    Ok(x.clone())
}
