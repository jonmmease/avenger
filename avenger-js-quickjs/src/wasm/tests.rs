use super::*;
use rquickjs::{CatchResultExt, Context, Runtime};
use std::time::Duration;

fn run(src: &str, fatal: bool) {
    let runtime = Runtime::new().unwrap();
    runtime.set_memory_limit(128 << 20);
    runtime.set_max_stack_size(512 << 10);
    let engine = avenger_wasmtime::Runtime::new().unwrap();
    let realm = Realm::new(Owner::new(engine.compiler()));
    realm.begin(
        Arc::new(AtomicBool::new(false)),
        Instant::now() + Duration::from_secs(3),
    );
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| {
        crate::apis::register(&ctx, Some(realm.clone()))
            .catch(&ctx)
            .unwrap();
        ctx.eval::<(), _>(include_str!("fixture.js"))
            .catch(&ctx)
            .unwrap();
        ctx.eval::<rquickjs::Promise, _>(format!("(async()=>{{const W=WebAssembly;{src}}})()"))
            .catch(&ctx)
            .unwrap()
            .finish::<()>()
            .catch(&ctx)
            .unwrap();
    });
    assert_eq!(realm.finish().1.is_some(), fatal);
    runtime.run_gc();
    drop(context);
    drop(runtime);
    assert_eq!(realm.instances.get(), 0);
    assert_eq!(realm.modules.get(), 0);
}

#[test]
fn module_and_instance() {
    run(
        r#"
    const bytes=new Uint8Array(fixture.length+5);
    bytes.set(fixture,2);
    const view=new DataView(bytes.buffer,2,fixture.length);
    check(W.validate(view) && !W.validate(bytes));
    throws(()=>W.validate({}),TypeError);
    throws(()=>new W.Module(bytes), W.CompileError);
    const promise=W.compile(view);
    bytes.fill(0);
    const m=await promise;
    check(W.Module.exports(m).length===9 && W.Module.imports(m).length===0);
    throws(()=>new W.Instance(m,null),TypeError);
    throws(()=>new W.Instance(Object.create(W.Module.prototype)),TypeError);
    const a=await W.instantiate(m);
    const {instance:b}=await W.instantiate(fixture);
    const e=a.exports;
    check(e===a.exports && e.inc===e.alias && e.inc(true)===2 && e.inc(2147483647)===-2147483648);
    check(e.big(true)===1n && e.big("5")===5n && e.big(2n**64n)===0n);
    throws(()=>e.big(1),TypeError);
    check(Object.is(e.num(-0),-0) && Number.isNaN(e.num(NaN)));
    e.g.value=7;
    check(+e.g===7 && b.exports.g.value===0);
    "#,
        false,
    );
}

#[test]
fn observed_memory_survives_traps_and_rejects_transfers() {
    run(
        r#"
    const e=new W.Instance(new W.Module(fixture)).exports;
    const b=e.mem.buffer, v=new Uint8Array(b), other=new ArrayBuffer(4);
    v[1]=8;
    throws(()=>b.transfer(),TypeError);
    throws(()=>b.transferToImmutable(),TypeError);
    throws(()=>b.transferToFixedLength(),TypeError);
    throws(()=>structuredClone(v,{transfer:[other,b]}),Error);
    check(other.byteLength===4 && structuredClone(v)[1]===8);
    throws(()=>e.trap(),W.RuntimeError);
    check(b===e.mem.buffer && v[0]===42 && v[1]===8);
    check(e.grow(1)===1 && b.byteLength===0);
    const next=e.mem.buffer;
    check(new Uint8Array(next)[1]===8 && e.mem.grow(0)===2 && next.byteLength===0);
    check(e.grow(255)===-1);
    throws(()=>e.mem.grow(255),RangeError);
    e.mem.buffer.owner=e.mem;
    "#,
        false,
    );
}

#[test]
fn catching_a_quota_does_not_restore_the_realm() {
    run(
        r#"
    const m=new W.Module(fixture);
    const live=Array.from({length:4},()=>new W.Instance(m));
    throws(()=>new W.Instance(m),Error);
    "#,
        true,
    );
}

#[test]
fn collect_cycles_and_grow_empty_memory() {
    run(
        r#"
    const bytes=new Uint8Array([...header,...section(5,1,0,0),...section(7,1,...name("m"),2,0)]);
    const module=new W.Module(bytes);
    for (let i=0;i<10;i++){
      const memory=new W.Instance(module).exports.m;
      check(memory.buffer.byteLength===0);
      check(memory.grow(1)===0);
      memory.buffer.owner=memory;
    }
    "#,
        false,
    );
}
#[test]
fn interrupt_nonreturning_wasm() {
    let rt = Runtime::new().unwrap();
    let engine = avenger_wasmtime::Runtime::new().unwrap();
    let realm = Realm::new(Owner::new(engine.compiler()));
    realm.begin(
        Arc::new(AtomicBool::new(false)),
        Instant::now() + Duration::from_secs(3),
    );
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        crate::apis::register(&ctx, Some(realm.clone())).unwrap();
        ctx.eval::<(), _>(include_str!("fixture.js")).unwrap();
        ctx.eval::<(), _>(
            "const spin=new WebAssembly.Instance(new WebAssembly.Module(fixture)).exports.loop",
        )
        .unwrap();
        realm.finish();
        realm.begin(
            Arc::new(AtomicBool::new(false)),
            Instant::now() + Duration::from_millis(40),
        );
        ctx.eval::<(), _>("try{spin()}catch{}").unwrap();
    });
    assert!(realm.finish().1.is_some());
}
