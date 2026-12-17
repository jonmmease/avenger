use super::*;
use heck::ToLowerCamelCase;
use Type as W;
use ValueType as S;

pub fn bitmap(w: &W) -> bool {
    matches!(w,W::Record(f) if matches!(f.as_slice(),[(x,W::List(a)),(y,W::List(b))] if x=="values" && **a==W::F64 && y=="validity" && **b==W::U8))
}
pub fn fixed_size_list_f64_column(w: &W) -> bool {
    matches!(w,W::Record(f) if matches!(f.as_slice(),[(x,W::U32),(y,W::List(b))] if x=="width" && y=="values" && **b==W::F64))
}
fn fields(s: &[(String, S)], w: &[(String, W)], matches: fn(&S, &W) -> bool) -> bool {
    s.len() == w.len()
        && s.iter().zip(w).all(|((sn, st), (wn, wt))| {
            sn.eq_ignore_ascii_case(&wn.replace('-', "_")) && matches(st, wt)
        })
}
fn value(s: &S, w: &W) -> bool {
    let w = if let W::Option(v) = w { v } else { w };
    match (s, w) {
        (S::Boolean, W::Bool)
        | (S::Int64 | S::Timestamp, W::S64)
        | (S::Float64, W::F64)
        | (S::String | S::Numeric | S::BigNumeric, W::String)
        | (S::Date, W::S32) => true,
        (S::Bytes, W::List(e)) => **e == W::U8,
        (S::Array(a), W::List(b)) => value(a, b),
        (S::Struct(a), W::Record(b)) => fields(a, b, value),
        _ => false,
    }
}
fn column(s: &S, w: &W) -> bool {
    matches!(w,W::List(e) if value(s,e)) || (*s == S::Float64 && bitmap(w))
}
fn output(s: &S, w: &W) -> bool {
    column(s, w) || matches!((s,w),(S::Struct(a),W::Record(b)) if fields(a,b,output))
}
fn state_value(w: &W) -> bool {
    match w {
        W::Option(x) => !matches!(**x, W::Option(_)) && state_value(x),
        W::List(x) => state_value(x),
        W::Record(f) => !f.is_empty() && f.iter().all(|(_, t)| state_value(t)),
        W::Result { .. } => false,
        _ => true,
    }
}
fn state(w: &W) -> bool {
    bitmap(w)
        || match w {
            W::List(x) => state_value(x),
            W::Record(f) => !f.is_empty() && f.iter().all(|(_, t)| state(t)),
            _ => false,
        }
}
pub fn success(f: &Function) -> Result<&W> {
    match &f.result {
        Some(W::Result {
            ok: Some(v),
            err: Some(e),
        }) if **e == W::String => Ok(v),
        _ => exec_err!("Wasm component must return result<T, string>"),
    }
}
fn size(w: &W, depth: usize, left: &mut usize) -> Result<()> {
    if depth > 32 || *left == 0 {
        return exec_err!("WIT type too deep or wide");
    }
    *left -= 1;
    match w {
        W::List(t) | W::Option(t) => size(t, depth + 1, left)?,
        W::Record(f) => {
            let mut names = std::collections::HashSet::new();
            if f.iter().any(|(name, _)| {
                name.to_lower_camel_case().is_empty()
                    || name == "__proto__"
                    || !names.insert(name.to_lower_camel_case())
            }) {
                return exec_err!("Duplicate or empty WIT field");
            }
            for (_, t) in f {
                size(t, depth + 1, left)?;
            }
        }
        W::Result { ok, err } => {
            for t in [ok, err].into_iter().flatten() {
                size(t, depth + 1, left)?;
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn validate(d: &Definition) -> Result<()> {
    let agg = d.kind == Kind::Aggregate;
    if d.functions.len() != if agg { 4 } else { 1 } {
        return exec_err!("Wrong number of Wasm exports");
    }
    for f in &d.functions {
        let mut left = 1024;
        for (_, w) in &f.params {
            size(w, 1, &mut left)?;
        }
        size(f.result.as_ref().ok_or_else(invalid)?, 1, &mut left)?;
    }
    let first = &d.functions[0];
    if let Some(signature) = &d.table {
        use avenger_sql_external_functions::table::Input;
        if first.params.len() != signature.inputs.len()
            || !first
                .params
                .iter()
                .zip(&signature.inputs)
                .all(|((_, w), (_, role))| match role {
                    Input::Rows => *w == W::U32,
                    Input::Column(Some(t)) => column(t, w),
                    Input::Columns(Some(t)) => matches!(w,W::List(v) if column(t,v)),
                    Input::Scalar(t) => value(t, w),
                    _ => false,
                })
        {
            return exec_err!("Wasm table parameters do not match the declared SQL roles");
        }
        let W::Record(result) = success(first)? else {
            return exec_err!("Expected a Wasm table result record");
        };
        let fields_out = if signature.gather {
            let Some(((name, W::List(t)), tail)) = result.split_first() else {
                return Err(invalid());
            };
            if name != "source-rows" || **t != W::U32 {
                return exec_err!("Expected source-rows: list<u32>");
            }
            match tail {
                [] if signature.outputs.is_empty() => return Ok(()),
                [(key, W::Record(fields))] if key == "columns" && !signature.outputs.is_empty() => {
                    fields
                }
                _ => return exec_err!("Expected source-rows and the declared columns record"),
            }
        } else {
            result
        };
        if !fields(&signature.outputs, fields_out, output) {
            return exec_err!("Wasm table result fields do not match RETURNS TABLE");
        }
        return Ok(());
    }
    let (args, ret) = if agg {
        let s = success(first)?;
        if !state(s) {
            return exec_err!("Invalid Wasm group state shape");
        }
        let constants = usize::from(d.params.last().is_some_and(|p| p.constant));
        let ranges = W::List(Box::new(W::U32));
        let mut constant = None;
        for (i, (f, prefix)) in d
            .functions
            .iter()
            .zip([vec![&W::U32], vec![s, &ranges], vec![&ranges, s], vec![s]])
            .enumerate()
        {
            let n = if i == 1 { d.params.len() } else { constants };
            if f.params.len() != prefix.len() + n
                || prefix.iter().zip(&f.params).any(|(p, (_, w))| **p != *w)
                || (i != 3 && success(f)? != s)
            {
                return exec_err!(
                    "Invalid Wasm aggregate phase {}",
                    avenger_sql_wasm_functions_interface::PHASES[i]
                );
            }
            if constants == 1 {
                let w = &f.params.last().unwrap().1;
                if constant.replace(w).is_some_and(|v| v != w) {
                    return exec_err!("Inconsistent Wasm aggregate constant");
                }
            }
        }
        (&d.functions[1].params[2..], success(&d.functions[3])?)
    } else if d.params.is_empty() {
        if !matches!(first.params.as_slice(), [(_, W::U32)]) {
            return exec_err!("Zero-argument Wasm scalar needs a u32 row count");
        }
        (&first.params[1..], success(first)?)
    } else {
        (&first.params[..], success(first)?)
    };
    if args.len() != d.params.len() || !output(&d.output, ret) {
        return exec_err!("Wasm export arity or result does not match SQL");
    }
    for (p, (_, w)) in d.params.iter().zip(args) {
        let ok = if p.constant {
            value(&p.ty, w)
        } else {
            column(&p.ty, w)
                || (d.kind == Kind::Window
                    && matches!(&p.ty,S::Array(t) if **t==S::Float64)
                    && fixed_size_list_f64_column(w))
        };
        if !ok {
            return exec_err!("Wasm type mismatch for parameter {}", p.name);
        }
    }
    Ok(())
}
