//! Attribute macros for Avenger functions in a cdylib.
use proc_macro::TokenStream;
use proc_macro2::{Literal, TokenStream as Tokens};
use quote::{format_ident, quote};
use serde_json::json;
use syn::{parse_macro_input, parse_quote, FnArg, ImplItem, ItemFn, ItemImpl, ReturnType, Type};
mod schema;
use schema::*;

#[derive(Default)]
struct Options {
    name: Option<String>,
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
        if meta.path.is_ident("name") {
            o.name = Some(s)
        } else if meta.path.is_ident("input") {
            o.input = Some(s)
        } else if meta.path.is_ident("output") {
            o.output = Some(s)
        } else {
            return Err(meta.error("expected name, input, output or single_call"));
        }
        Ok(())
    });
    syn::parse::Parser::parse(parser, attr).expect("invalid function attributes");
    o
}

struct Entry {
    item: Tokens,
    signature: serde_json::Value,
    invoke: Tokens,
    single: bool,
}
fn entry(
    item: Tokens,
    o: &Options,
    kind: &str,
    args: &[(TypeInfo, bool)],
    result: &TypeInfo,
    body: Tokens,
) -> Entry {
    let inputs = args
        .iter()
        .map(|(t, c)| json!({"ty":t.json,"constant":c}))
        .collect::<Vec<_>>();
    let schema = args.iter().map(|(t, c)| {
        let ty = &t.arrow;
        quote!((#ty,#c))
    });
    let output = &result.arrow;
    Entry {
        item,
        signature: json!({"name":o.name.as_deref().unwrap_or("default"), "inputs":inputs, "output":result.json,"kind":kind}),
        invoke: quote! {::avenger_wasm_guest::invoke(address,#kind,&[#(#schema),*],#output,|call|{#body})},
        single: o.single,
    }
}
fn exports(entries: Vec<Entry>) -> TokenStream {
    assert!(!entries.is_empty(), "expected at least one function");
    let single = entries.iter().any(|e| e.single);
    let mut names = std::collections::HashSet::new();
    for e in &entries {
        let name = e.signature["name"].as_str().unwrap();
        assert!(
            !name.is_empty() && names.insert(name),
            "empty or duplicate entry point {name}"
        );
    }
    let signatures = entries.iter().map(|e| &e.signature).collect::<Vec<_>>();
    let meta =
        json!({"abi":0,"functions":signatures,"lifetime":if single{"single_call"}else{"reusable"}})
            .to_string();
    assert!(meta.len() <= 64 * 1024, "Wasm metadata exceeds 64 KiB");
    let len = meta.len();
    let bytes = Literal::byte_string(meta.as_bytes());
    let items = entries.iter().map(|e| &e.item);
    let arms = entries.iter().enumerate().map(|(i, e)| {
        let i = i as u32;
        let call = &e.invoke;
        quote!(#i => #call,)
    });
    let release = (!single).then(|| {
        quote! {
           #[unsafe(no_mangle)] pub extern "C" fn av_release(){::avenger_wasm_guest::release()}
        }
    });
    quote! {
       #(#items)*
       #[cfg(target_arch="wasm32")]
       #[used]
       #[unsafe(link_section="avenger:function")]
       static AVENGER_SIGNATURE:[u8;#len]=*#bytes;
       #[unsafe(no_mangle)] pub extern "C" fn av_alloc(size:u32)->u32{::avenger_wasm_guest::allocate(size)}
       #[unsafe(no_mangle)] pub extern "C" fn av_call(address:u32)->u32{
          match ::avenger_wasm_guest::entry(address) { #(#arms)* _ => 0 }
       }
       #release
    }.into()
}

/// Group annotated functions and aggregate implementations in one Wasm module.
#[proc_macro]
pub fn module(input: TokenStream) -> TokenStream {
    let file = parse_macro_input!(input as syn::File);
    let entries = file
        .items
        .into_iter()
        .map(|mut item| {
            let attrs = match &mut item {
                syn::Item::Fn(f) => &mut f.attrs,
                syn::Item::Impl(i) => &mut i.attrs,
                _ => panic!("expected a function or aggregate implementation"),
            };
            let index = attrs
                .iter()
                .position(|a| {
                    ["scalar", "window", "aggregate"]
                        .iter()
                        .any(|k| a.path().is_ident(k))
                })
                .expect("expected #[scalar], #[window] or #[aggregate]");
            let attr = attrs.remove(index);
            let mut o = match &attr.meta {
                syn::Meta::Path(_) => Options::default(),
                syn::Meta::List(l) => options(l.tokens.clone().into()),
                _ => panic!("invalid function attributes"),
            };
            match item {
                syn::Item::Fn(f) if !attr.path().is_ident("aggregate") => {
                    o.name.get_or_insert_with(|| f.sig.ident.to_string());
                    column(
                        if attr.path().is_ident("scalar") {
                            "Scalar"
                        } else {
                            "Window"
                        },
                        o,
                        f,
                    )
                }
                syn::Item::Impl(i) if attr.path().is_ident("aggregate") => {
                    assert!(o.name.is_some(), "specify #[aggregate(name = ...)]");
                    aggregate_entry(o, i)
                }
                _ => panic!("invalid entry point"),
            }
        })
        .collect();
    exports(entries)
}
fn column(kind: &str, o: Options, f: ItemFn) -> Entry {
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
        values.push(quote!(::avenger_wasm_guest::Batch { rows: call.rows }))
    }
    for (i, (t, c)) in args.iter().enumerate() {
        values.push(argument(
            t,
            *c && name(&types[i]) == "Option",
            quote!(call.arg(#i)),
        ))
    }
    let id = &f.sig.ident;
    entry(
        quote!(#f),
        &o,
        kind,
        &args,
        &out,
        quote! {
           let array=#id(#(#values),*)?;
           Ok(::avenger_wasm_guest::Answer::Columns(vec![::std::sync::Arc::new(array)]))
        },
    )
}
#[proc_macro_attribute]
pub fn scalar(attr: TokenStream, item: TokenStream) -> TokenStream {
    exports(vec![column(
        "Scalar",
        options(attr),
        parse_macro_input!(item as ItemFn),
    )])
}
#[proc_macro_attribute]
pub fn window(attr: TokenStream, item: TokenStream) -> TokenStream {
    exports(vec![column(
        "Window",
        options(attr),
        parse_macro_input!(item as ItemFn),
    )])
}

#[proc_macro_attribute]
pub fn aggregate(attr: TokenStream, item: TokenStream) -> TokenStream {
    exports(vec![aggregate_entry(
        options(attr),
        parse_macro_input!(item as ItemImpl),
    )])
}
fn aggregate_entry(o: Options, mut f: ItemImpl) -> Entry {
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
        quote!(::avenger_wasm_guest::arrow::#class::from(vec![value]))
    } else {
        quote!(value)
    };
    let state = &f.self_ty;
    entry(
        quote!(#f),
        &o,
        "Aggregate",
        &args,
        &out,
        quote! {
           ::avenger_wasm_guest::run::<#state>(call,#n,#constant,|columns|#values,|value|::std::sync::Arc::new(#value))
        },
    )
}

#[proc_macro_derive(State)]
pub fn state(input: TokenStream) -> TokenStream {
    let item = parse_macro_input!(input as syn::ItemStruct);
    let id = item.ident;
    let fields = item.fields.members().collect::<Vec<_>>();
    quote! {
       impl ::avenger_wasm_guest::State for #id{
          fn encode(&self)->::avenger_wasm_guest::Result<Vec<u8>>{
              let mut bytes=vec![];
              #(::avenger_wasm_guest::Codec::write(&self.#fields,&mut bytes);)*
              Ok(bytes)
          }
          fn decode(mut bytes:&[u8])->::avenger_wasm_guest::Result<Self>{
              let state=Self{#(#fields: ::avenger_wasm_guest::Codec::read(&mut bytes)?,)*};
              if !bytes.is_empty(){return Err("trailing state bytes".into())}
              Ok(state)
          }
       }
    }
    .into()
}
