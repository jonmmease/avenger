//! Typed Arrow adapters for Avenger functions in core Wasm modules.
pub use arrow_array as arrow;
use arrow_array::*;
pub use arrow_schema as schema;
use arrow_schema::{DataType, Field};
use avenger_wasm_abi as abi;
pub use avenger_wasm_guest_macros::{aggregate, module, scalar, window, State};
use std::{cell::RefCell, sync::Arc};

mod input;
mod output;
mod state;
pub use state::{run, Aggregate, Codec, State};

pub type Result<T> = std::result::Result<T, String>;

/// Row count for this invocation, including functions with no inputs.
pub struct Batch {
    pub rows: usize,
}

struct Arena {
    raw: Vec<u128>,
    input: Option<Arc<Vec<u128>>>,
    output: output::Storage,
    replied: bool,
}
thread_local! {static FRAME: RefCell<Option<Arena>>=const{RefCell::new(None)};}

#[doc(hidden)]
pub fn allocate(size: u32) -> u32 {
    if !(abi::REQUEST..=abi::FRAME_LIMIT).contains(&(size as usize)) {
        return 0;
    }
    FRAME.with_borrow_mut(|slot| {
        if slot.is_some() {
            return 0;
        }
        let mut words = vec![0u128; (size as usize).div_ceil(16)];
        let p = words.as_mut_ptr() as u32;
        *slot = Some(Arena {
            raw: words,
            input: None,
            output: output::Storage::default(),
            replied: false,
        });
        p
    })
}

#[doc(hidden)]
pub fn release() {
    FRAME.with_borrow_mut(|slot| {
        let frame = slot.take().expect("release without allocation");
        assert!(frame.replied);
        drop(frame.output);
        assert!(
            Arc::try_unwrap(frame.input.unwrap()).is_ok(),
            "input escaped the call"
        );
    })
}

#[doc(hidden)]
pub enum Answer {
    Columns(Vec<ArrayRef>),
    States(Vec<Vec<u8>>),
}

/// Read the entry index only from the active request allocation.
#[doc(hidden)]
pub fn entry(address: u32) -> u32 {
    FRAME.with_borrow(|slot| {
        let frame = slot.as_ref().unwrap();
        assert_eq!(frame.raw.as_ptr() as u32, address);
        (frame.raw[2] >> 64) as u32
    })
}

#[doc(hidden)]
pub fn invoke(
    p: u32,
    kind: &str,
    inputs: &[(DataType, bool)],
    output: DataType,
    call: impl FnOnce(&input::Call) -> Result<Answer>,
) -> u32 {
    FRAME.with_borrow_mut(|slot| {
        let frame = slot.as_mut().unwrap();
        assert!(!frame.replied && frame.raw.as_ptr() as u32 == p);
        frame.replied = true;
        let result = (|| {
            // Freeze the allocation only once the host has finished writing.
            let input = frame.input.insert(Arc::new(std::mem::take(&mut frame.raw)));
            let args = input::Call::read(input, kind, inputs)?;
            let count = if args.groups > 0 {
                args.groups
            } else {
                args.rows
            };
            match call(&args)? {
                Answer::States(s) if args.op.returns_states() && s.len() == count => {
                    frame.output.states(s)
                }
                Answer::Columns(a) if !args.op.returns_states() => {
                    frame.output.array(&a, &output, count)
                }
                _ => Err("wrong result kind or length".into()),
            }
        })();
        if let Err(e) = result {
            frame.output.error(e);
        }
        frame.output.address()
    })
}

#[doc(hidden)]
pub fn typed<T: Array + 'static>(a: &ArrayRef) -> &T {
    a.as_any()
        .downcast_ref::<T>()
        .expect("incorrect guest type")
}
#[doc(hidden)]
pub fn constant<T: arrow::ArrayAccessor>(array: T) -> Option<T::Item> {
    array.is_valid(0).then(|| array.value(0))
}
/// A nullable field for nested Arrow results.
pub fn field(name: &str, ty: DataType) -> Arc<Field> {
    Arc::new(Field::new(name, ty, true))
}
