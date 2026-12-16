//! Attribute macros for one Avenger function per cdylib.
use proc_macro::TokenStream;
use proc_macro2::{Literal, TokenStream as Tokens};
use quote::{format_ident, quote};
use serde_json::json;
use syn::{parse_macro_input, parse_quote, FnArg, ImplItem, ItemFn, ItemImpl, ReturnType, Type};
mod schema;
use schema::*;

#[derive(Default)]
struct Options {
    input: Option<String>,
    output: Option<String>,
    single: bool,
}
fn options(attr: TokenStream) -> Options {
    let mut o = Options::default();
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("single_call") {
            o.single = true;
            return Ok(());
        }
        let s = meta.value()?.parse::<syn::LitStr>()?.value();
        if meta.path.is_ident("input") {
            o.input = Some(s)
        } else if meta.path.is_ident("output") {
            o.output = Some(s)
        } else {
            return Err(meta.error("expected input, output or single_call"));
        }
        Ok(())
    });
    syn::parse::Parser::parse(parser, attr).expect("invalid function attributes");
    o
}

fn exports(
    o: &Options,
    kind: &str,
    args: &[(TypeInfo, bool)],
    result: &TypeInfo,
    body: Tokens,
) -> Tokens {
    let inputs = args
        .iter()
        .map(|(t, c)| json!({"ty":t.json,"constant":c}))
        .collect::<Vec<_>>();
    let meta=json!({"abi":0,"inputs":inputs,"output":result.json,"kind":kind,"lifetime":if o.single{"single_call"}else{"reusable"}}).to_string();
    let len = meta.len();
    let bytes = Literal::byte_string(meta.as_bytes());
    let schema = args.iter().map(|(t, c)| {
        let ty = &t.arrow;
        quote!((#ty,#c))
    });
    let output = &result.arrow;
    let release = (!o.single).then(|| {
        quote! {
           #[unsafe(no_mangle)] pub extern "C" fn av_release(){::avenger_guest::release()}
        }
    });
    quote! {
       #[cfg(target_arch="wasm32")]
       #[used]
       #[unsafe(link_section="avenger:function")]
       static AVENGER_SIGNATURE:[u8;#len]=*#bytes;
       #[unsafe(no_mangle)] pub extern "C" fn av_alloc(size:u32)->u32{::avenger_guest::allocate(size)}
       #[unsafe(no_mangle)] pub extern "C" fn av_call(address:u32)->u32{
          ::avenger_guest::invoke(address,#kind,&[#(#schema),*],#output,|call|{#body})
       }
       #release
    }
}
fn column(kind: &str, attr: TokenStream, item: TokenStream) -> TokenStream {
    let o = options(attr);
    let f = parse_macro_input!(item as ItemFn);
    let mut types = vec![];
    let mut batch = false;
    for arg in &f.sig.inputs {
        let FnArg::Typed(v) = arg else {
            panic!("expected a free function")
        };
        if name(&v.ty) == "Batch" {
            assert!(types.is_empty() && !batch, "Batch must come first");
            batch = true
        } else {
            types.push(*v.ty.clone())
        }
    }
    let args = input_types(&types, o.input.as_deref());
    assert!(
        kind != "Scalar" || !args.iter().any(|(_, c)| *c),
        "scalar arguments must be columns"
    );
    let ReturnType::Type(_, t) = &f.sig.output else {
        panic!("expected Result<Array>")
    };
    assert_eq!(name(t), "Result");
    let out = resolve(inner(t), o.output.as_deref());
    assert_ne!(name(inner(t)), "Option", "return a whole array");
    let mut values = vec![];
    if batch {
        values.push(quote!(::avenger_guest::Batch { rows: call.rows }))
    }
    for (i, (t, c)) in args.iter().enumerate() {
        values.push(argument(
            t,
            *c && name(&types[i]) == "Option",
            quote!(call.arg(#i)),
        ))
    }
    let id = &f.sig.ident;
    let wire = exports(
        &o,
        kind,
        &args,
        &out,
        quote! {
           let array=#id(#(#values),*)?;
           Ok(::avenger_guest::Answer::Columns(vec![::std::sync::Arc::new(array)]))
        },
    );
    quote!(#f #wire).into()
}
#[proc_macro_attribute]
pub fn scalar(attr: TokenStream, item: TokenStream) -> TokenStream {
    column("Scalar", attr, item)
}
#[proc_macro_attribute]
pub fn window(attr: TokenStream, item: TokenStream) -> TokenStream {
    column("Window", attr, item)
}

#[proc_macro_attribute]
pub fn aggregate(attr: TokenStream, item: TokenStream) -> TokenStream {
    let o = options(attr);
    let mut f = parse_macro_input!(item as ItemImpl);
    let get = |name: &str| {
        f.items.iter().find_map(|i| match i {
            ImplItem::Type(t) if t.ident == name => Some(t.ty.clone()),
            _ => None,
        })
    };
    let t = get("Input").expect("expected Input<'a>");
    let output = get("Output").expect("expected Output");
    let opts = get("Options");
    let tuple = matches!(t, Type::Tuple(_));
    let mut ts = match t {
        Type::Tuple(t) => t.elems.into_iter().collect::<Vec<_>>(),
        _ => vec![t],
    };
    let n = ts.len();
    assert!(n > 0, "aggregates need at least one varying input");
    if let Some(t) = opts {
        if !matches!(&t,Type::Tuple(tuple) if tuple.elems.is_empty()) {
            ts.push(t);
        }
    } else {
        f.items.push(parse_quote!(
            type Options = ();
        ));
        for item in &mut f.items {
            if let ImplItem::Fn(m) = item {
                m.sig.inputs.push(parse_quote!(_:()));
            }
        }
    }
    let args = input_types(&ts, o.input.as_deref());
    assert!(
        !args[..n].iter().any(|(_, c)| *c),
        "declare constants in Options"
    );
    let out = resolve(&output, o.output.as_deref());
    let constant = args
        .get(n)
        .map(|(ty, c)| {
            assert!(c, "Options requires a trailing NOT AGGREGATE input");
            if name(&ts[n]) == "Option" {
                argument(ty, true, quote!(call.arg(#n)))
            } else {
                let value = argument(ty, false, quote!(call.arg(#n)));
                quote!((#value).clone())
            }
        })
        .unwrap_or_else(|| quote!(()));
    let values = args[..n]
        .iter()
        .enumerate()
        .map(|(i, (t, _))| argument(t, false, quote!(&columns[#i])))
        .collect::<Vec<_>>();
    let values = if tuple {
        quote!((#(#values,)*))
    } else {
        values[0].clone()
    };
    let class = format_ident!("{}", out.class);
    let value = if name(&output) == "Option" {
        quote!(::avenger_guest::arrow::#class::from(vec![value]))
    } else {
        quote!(value)
    };
    let state = &f.self_ty;
    let wire = exports(
        &o,
        "Aggregate",
        &args,
        &out,
        quote! {
           ::avenger_guest::run::<#state>(call,#n,#constant,|columns|#values,|value|::std::sync::Arc::new(#value))
        },
    );
    quote!(#f #wire).into()
}

#[proc_macro_derive(State)]
pub fn state(input: TokenStream) -> TokenStream {
    let item = parse_macro_input!(input as syn::ItemStruct);
    let id = item.ident;
    let fields = item.fields.members().collect::<Vec<_>>();
    quote! {
       impl ::avenger_guest::State for #id{
          fn encode(&self)->::avenger_guest::Result<Vec<u8>>{
              let mut bytes=vec![];
              #(::avenger_guest::Codec::write(&self.#fields,&mut bytes);)*
              Ok(bytes)
          }
          fn decode(mut bytes:&[u8])->::avenger_guest::Result<Self>{
              let state=Self{#(#fields: ::avenger_guest::Codec::read(&mut bytes)?,)*};
              if !bytes.is_empty(){return Err("trailing state bytes".into())}
              Ok(state)
          }
       }
    }
    .into()
}
