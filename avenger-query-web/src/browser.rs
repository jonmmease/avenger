//! JavaScript values belong to the worker that registered them. Physical plans
//! carry only the generation number. Closing a graph revokes that generation.
use avenger_sql_js_functions::{Definition, Executor, Failure, Operation, Policy, MAX_BYTES};
use js_sys::{Array, Function, Uint8Array};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    sync::Arc,
};
use wasm_bindgen::{JsCast, JsValue};

thread_local! {
    static NEXT:Cell<u64>=const{Cell::new(0)};
    static MODULES:RefCell<BTreeMap<u64,BTreeMap<String,Function>>>=const{RefCell::new(BTreeMap::new())};
}

pub(crate) struct Registration(u64);
impl Drop for Registration {
    fn drop(&mut self) {
        MODULES.with(|modules| modules.borrow_mut().remove(&self.0));
    }
}

#[derive(Debug)]
struct Browser(u64);

impl Registration {
    pub(crate) fn new(functions: BTreeMap<String, Function>) -> Result<(Self, Policy), String> {
        let id = NEXT
            .with(|next| {
                let id = next.get().checked_add(1)?;
                next.set(id);
                Some(id)
            })
            .ok_or("JavaScript session limit")?;
        MODULES.with(|modules| modules.borrow_mut().insert(id, functions));
        Ok((Self(id), Policy(Arc::new(Browser(id)))))
    }
}
impl Executor for Browser {
    fn execute(
        &self,
        def: Arc<Definition>,
        reader: Option<String>,
        input: Vec<u8>,
        operation: &Operation,
    ) -> Result<Vec<u8>, Failure> {
        if operation
            .cancelled
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(def.failure("execution", "cancelled"));
        }
        let id = def.id();
        let callback = MODULES
            .with(|modules| modules.borrow().get(&self.0)?.get(&id).cloned())
            .ok_or_else(|| def.failure("resolution", "unapproved or expired JavaScript module"))?;
        let failed = || def.failure("execution", "invalid JavaScript reply");
        // Function.call1 or call2 is a wasm-bindgen catch import. The callback receives
        // an independent Uint8Array even if the Wasm memory grows during a call.
        let bytes = Uint8Array::from(input.as_slice());
        let reply = match reader {
            Some(reader) => {
                callback.call2(&JsValue::UNDEFINED, &bytes, &JsValue::from_str(&reader))
            }
            None => callback.call1(&JsValue::UNDEFINED, &bytes),
        }
        .map_err(|_| def.failure("execution", "JavaScript function threw"))?
        .dyn_into::<Array>()
        .map_err(|_| failed())?;
        let get = |index: u32| js_sys::Reflect::get_u32(&reply, index).map_err(|_| failed());
        match get(0)?.as_f64() {
            Some(0.0) if reply.length() == 2 => {
                let data = get(1)?.dyn_into::<Uint8Array>().map_err(|_| failed())?;
                if data.length() as usize > MAX_BYTES {
                    return Err(failed());
                }
                Ok(data.to_vec())
            }
            Some(code @ (1.0 | 2.0 | 3.0)) if reply.length() == 3 => {
                let value = get(1)?;
                let row = if value.is_null() {
                    None
                } else {
                    let index = value
                        .as_f64()
                        .filter(|v| (0.0..1_000_000.0).contains(v) && v.fract() == 0.0)
                        .ok_or_else(failed)?;
                    Some(index as usize)
                };
                let path = get(2)?.as_string().ok_or_else(failed)?;
                Err(def.reply_error(code as i32, row, &path))
            }
            _ => Err(failed()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use avenger_sql_js_functions::Parameter;
    use avenger_sql_js_functions::{Kind, ValueType};
    use wasm_bindgen::prelude::wasm_bindgen;
    use wasm_bindgen_test::wasm_bindgen_test;

    #[wasm_bindgen(inline_js = "
        export function fixedModule() {
            return bytes => {
                if (bytes.length !== 72) throw Error('bad input');
                const v = new DataView(bytes.buffer);
                const x = v.getBigInt64(64, true);
                if (x === 0n) throw Error('exception from guest');
                v.setBigInt64(64, x + 1n, true);
                v.setUint32(0, 0x80000000, true); return [0, bytes];
            }
        }
    ")]
    extern "C" {
        #[wasm_bindgen(js_name=fixedModule)]
        fn fixed_module() -> Function;
    }

    #[wasm_bindgen_test]
    fn dispatch_is_local_and_revocable() {
        let def = Arc::new(Definition {
            name: "increment".into(),
            kind: Kind::Scalar,
            module: None,
            origin: avenger_sql_js_functions::Source::Inline,
            output: ValueType::Int64,
            params: vec![Parameter {
                name: "x".into(),
                ty: ValueType::Int64,
                constant: false,
                allowed: None,
            }],
            source: "return x+1n".into(),
            table: None,
            layouts: vec![],
            order_required: None,
        });
        let (owner, policy) =
            Registration::new(BTreeMap::from([(def.id(), fixed_module())])).unwrap();
        let config =
            datafusion::prelude::SessionConfig::new().with_extension(Arc::new(policy.clone()));
        let op = Operation::start(&config).unwrap();
        let invoke = |x: i64| {
            let mut bytes = [0u32, 0, 1, 1, 1, 0, 72, 0, 1, 0, 0, 0, 0, 0, 64, 8]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>();
            bytes.extend(x.to_le_bytes());
            policy.0.execute(def.clone(), None, bytes, &op)
        };
        assert_eq!(&invoke(1).unwrap()[64..], &2i64.to_le_bytes());
        assert_eq!(invoke(0).unwrap_err().phase, "execution");
        drop(owner);
        assert_eq!(invoke(1).unwrap_err().phase, "resolution");
    }
}
