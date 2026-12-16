//! Native globals for synchronous JavaScript functions.
use llrt_utils::primordials::{BasePrimordials, Primordial};
use rquickjs::{Class, Ctx, Result};

pub(super) fn register<'js>(
    ctx: &Ctx<'js>,
    #[cfg(feature = "wasm")] wasm: Option<std::rc::Rc<crate::wasm::Realm>>,
) -> Result<()> {
    BasePrimordials::init(ctx)?;
    llrt_intl::init(ctx)?;
    llrt_url::init(ctx)?;
    let globals = ctx.globals();
    Class::<llrt_util::text_encoder::TextEncoder>::define(&globals)?;
    Class::<llrt_util::text_decoder::TextDecoder>::define(&globals)?;
    // The pinned encoder cannot establish bounds for every destination view.
    ctx.eval::<(), _>("'use strict'; delete TextEncoder.prototype.encodeInto;")?;
    #[cfg(feature = "wasm")]
    let installer = wasm
        .map(|realm| {
            ctx.eval::<rquickjs::Function, _>(include_str!("wasm/facade.js"))
                .map(|f| (realm, f))
        })
        .transpose()?;
    ctx.eval::<(), _>(include_str!("../polyfills/structured-clone.js"))?;
    #[cfg(feature = "wasm")]
    if let Some((realm, install)) = installer {
        crate::wasm::register(ctx, install, realm)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_only_the_selected_globals() {
        let rt = rquickjs::Runtime::new().unwrap();
        rt.set_memory_limit(128 << 20);
        rt.set_max_stack_size(512 << 10);
        let context = rquickjs::Context::full(&rt).unwrap();
        context.with(|ctx| {
            use rquickjs::CatchResultExt;
            ctx.eval::<(),_>("const before = Object.getOwnPropertyNames(globalThis)").unwrap();
            register(&ctx,#[cfg(feature="wasm")] None).catch(&ctx).unwrap();
            assert_eq!(ctx.eval::<String,_>("Object.getOwnPropertyNames(globalThis).filter(k=>!before.includes(k)).sort().join(',')").unwrap(),"Intl,TextDecoder,TextEncoder,URL,URLSearchParams,structuredClone");
            assert!(ctx.eval::<bool,_>(r#"
                const d = new TextDecoder('utf-8', {fatal: true});
                const bytes = new TextEncoder().encode('⚽');
                const ny = new Intl.DateTimeFormat('en-US',{timeZone:'America/New_York',hour:'numeric',hour12:false});
                const hours = [0,15724800000].map(t => ny.formatToParts(new Date(t)).find(p => p.type==='hour').value);
                !('encodeInto' in TextEncoder.prototype) &&
                d.decode(bytes.slice(0,1),{stream:true}) + d.decode(bytes.slice(1)) === '⚽' &&
                hours.join(',') === '19,20' &&
                new URL('../a?q=one+two','https://example.org/b/c').searchParams.get('q') === 'one two' &&
                !['fetch','process','require','setTimeout','ReadableStream'].some(k=>k in globalThis)
            "#).catch(&ctx).unwrap());
        });
    }

    #[test]
    fn clones_shared_views_and_transfers_buffers() {
        let rt = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&rt).unwrap();
        context.with(|ctx| {
            use rquickjs::CatchResultExt;
            register(&ctx,#[cfg(feature="wasm")] None).catch(&ctx).unwrap();
            assert!(ctx.eval::<bool,_>(r#"
                const b=new ArrayBuffer(8),v=new Uint8Array(b,2,3),d=new DataView(b,1,6);
                const x={b,v,d,again:v,items:[,1]};
                x.self=x;
                function rejected(value,transfer) {
                    try {structuredClone(value,{transfer});return false}
                    catch (e) {return e.name==='DataCloneError' && b.byteLength===8}
                }
                const failed=rejected(()=>1,[b]) && rejected(x,[b,b]) && rejected(Promise.resolve(1),[]);
                const y=structuredClone(x,{transfer:[b]});
                failed && b.byteLength===0 && y.b.byteLength===8 && y.self===y &&
                y.v===y.again && y.b===y.v.buffer && y.v.byteOffset===2 &&
                y.d.buffer===y.b && y.d.byteOffset===1 && !(0 in y.items)
            "#).catch(&ctx).unwrap());
        });
    }
}
