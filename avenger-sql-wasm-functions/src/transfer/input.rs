use super::*;

impl Prepared<'_> {
    pub(super) fn convert<V: Lower>(&self, c: &mut Cost) -> Result<Vec<V>> {
        let d = self.plan.definition();
        let r = self.request;
        let f = self.plan.function(r.op)?;
        if let Rows::Table(layout) = self.rows {
            d.table.as_ref().ok_or_else(invalid)?.check(layout)?;
            return table(layout, r, f, c);
        }
        let mut args = Vec::with_capacity(f.params.len());
        let mut types = f.params.iter().map(|(_, t)| t);
        let mut next = || types.next().ok_or_else(invalid);
        let count = |n| u32::try_from(n).map_err(error);
        let mut params = &d.params[..];
        if d.kind == Kind::Aggregate {
            if r.groups == 0 {
                return Err(invalid());
            }
            if r.op != Op::Update {
                params = &params[params.partition_point(|p| !p.constant)..];
            }
            if matches!(r.op, Op::Update | Op::Merge) {
                let n = if r.op == Op::Merge {
                    r.states.len()
                } else {
                    r.rows
                };
                if r.ranges.len().checked_sub(1) != Some(r.groups)
                    || r.ranges[0] != 0
                    || !r.ranges.is_sorted()
                    || r.ranges.last() != Some(&count(n)?)
                {
                    return Err(invalid());
                }
            }
            if r.op != Op::Merge && r.op != Op::Initialize && r.states.len() != r.groups {
                return Err(invalid());
            }
            if r.op == Op::Initialize {
                next()?;
                c.slots(1)?;
                args.push(V::atom(Atom::U32(count(r.groups)?)));
            }
            if matches!(r.op, Op::Update | Op::Finalize) {
                args.push(state::load(next()?, r.states, c)?);
            }
            if matches!(r.op, Op::Update | Op::Merge) {
                next()?;
                c.slots(r.ranges.len())?;
                c.slots(1)?;
                args.push(V::list(
                    &T::U32,
                    r.ranges.iter().map(|n| Ok(V::atom(Atom::U32(*n)))),
                )?);
            }
            if r.op == Op::Merge {
                args.push(state::load(next()?, r.states, c)?);
            }
        } else if params.is_empty() {
            next()?;
            c.slots(1)?;
            args.push(V::atom(Atom::U32(count(r.rows)?)));
        }
        if params.len() != r.columns.len() {
            return Err(invalid());
        }
        for (j, (a, p)) in r.columns.iter().zip(params).enumerate() {
            let t = next()?;
            codec::check(&p.ty, a.data_type())?;
            if p.constant {
                if a.len() != 1 {
                    return Err(invalid());
                }
                check_allowed(p, &ScalarValue::try_from_array(a, 0)?)?;
                args.push(cell(a, 0, &p.ty, t, c)?);
                continue;
            }
            match self.rows {
                Rows::Exact if a.len() != r.rows => return Err(invalid()),
                Rows::Broadcast(b) if a.len() != if b[j] { 1 } else { r.rows } => {
                    return Err(invalid())
                }
                _ => {}
            }
            let index = |i: usize| -> Result<usize> {
                let k = match self.rows {
                    Rows::Exact => i,
                    Rows::Table(_) => return Err(invalid()),
                    Rows::Selected(indices) => *indices.get(i).ok_or_else(invalid)?,
                    Rows::Broadcast(b) => {
                        if *b.get(j).ok_or_else(invalid)? {
                            0
                        } else {
                            i
                        }
                    }
                };
                if k >= a.len() {
                    return Err(invalid());
                }
                if p.allowed.is_some() {
                    check_allowed(p, &ScalarValue::try_from_array(a, k)?)?;
                }
                Ok(k)
            };
            c.slots(1)?;
            if let T::List(e) = t {
                args.push(V::list(
                    e,
                    (0..r.rows).map(|i| cell(a, index(i)?, &p.ty, e, c)),
                )?);
            } else if shape::bitmap(t) {
                args.push(bitmap(
                    r.rows,
                    |i| {
                        let (a, k) = resolve(a, index(i)?)?;
                        if a.is_null(k) {
                            return Ok(None);
                        }
                        number(a, k).map(Some)
                    },
                    c,
                )?)
            } else if shape::fixed_size_list_f64_column(t) {
                let row = |i| -> Result<ArrayRef> {
                    let (a, k) = resolve(a, index(i)?)?;
                    if a.is_null(k) {
                        return Err(error("null list in fixed-size-list-f64-column"));
                    }
                    list(a, k)
                };
                if r.rows == 0 {
                    return Err(invalid());
                }
                let width = row(0)?.len();
                if width == 0 {
                    return Err(error("empty list in fixed-size-list-f64-column"));
                }
                let n = r.rows.checked_mul(width).ok_or_else(invalid)?;
                c.slots(n)?;
                c.slots(2)?;
                c.add(11)?;
                let mut current = row(0)?;
                let values = V::list(
                    &T::F64,
                    (0..n).map(|i| {
                        if i % width == 0 {
                            current = row(i / width)?;
                            if current.len() != width {
                                return Err(error(
                                    "fixed-size-list-f64-column requires equal list lengths",
                                ));
                            }
                        }
                        let (a, k) = resolve(&current, i % width)?;
                        Ok(V::atom(Atom::F64(number(a, k)?)))
                    }),
                )?;
                args.push(V::record(
                    [
                        Ok(("width".into(), V::atom(Atom::U32(count(width)?)))),
                        Ok(("values".into(), values)),
                    ]
                    .into_iter(),
                )?)
            } else {
                return Err(invalid());
            }
        }
        if types.next().is_some() {
            return Err(invalid());
        }
        Ok(args)
    }
}

pub(super) fn bitmap<V: Lower>(
    n: usize,
    mut get: impl FnMut(usize) -> Result<Option<f64>>,
    c: &mut Cost,
) -> Result<V> {
    c.slots(n)?;
    c.slots(2)?;
    c.add(14)?;
    let mut mask = vec![0; n.div_ceil(8)];
    let mut dense = true;
    let values = V::list(
        &T::F64,
        (0..n).map(|i| {
            let v = get(i)?;
            if v.is_some() {
                mask[i / 8] |= 1 << (i % 8)
            } else {
                dense = false
            }
            Ok(V::atom(Atom::F64(v.unwrap_or_default())))
        }),
    )?;
    if dense {
        mask.clear()
    }
    c.slots(mask.len())?;
    let validity = V::list(&T::U8, mask.into_iter().map(|b| Ok(V::atom(Atom::U8(b)))))?;
    V::record(
        [
            Ok(("values".into(), values)),
            Ok(("validity".into(), validity)),
        ]
        .into_iter(),
    )
}
fn resolve(mut a: &ArrayRef, mut i: usize) -> Result<(&ArrayRef, usize)> {
    while matches!(a.data_type(), DataType::Dictionary(..)) && !a.is_null(i) {
        let d = a.as_any_dictionary();
        let ScalarValue::UInt64(Some(k)) =
            ScalarValue::try_from_array(d.keys(), i)?.cast_to(&DataType::UInt64)?
        else {
            return Err(invalid());
        };
        i = usize::try_from(k).map_err(error)?;
        a = d.values();
        if i >= a.len() {
            return Err(invalid());
        }
    }
    Ok((a, i))
}
fn list(a: &ArrayRef, i: usize) -> Result<ArrayRef> {
    Ok(match a.data_type() {
        DataType::List(_) => a.as_list::<i32>().value(i),
        DataType::LargeList(_) => a.as_list::<i64>().value(i),
        DataType::ListView(_) => a.as_list_view::<i32>().value(i),
        DataType::LargeListView(_) => a.as_list_view::<i64>().value(i),
        DataType::FixedSizeList(_, _) => a.as_fixed_size_list().value(i),
        _ => return Err(invalid()),
    })
}
fn number(a: &ArrayRef, i: usize) -> Result<f64> {
    if a.is_null(i) {
        return Err(error("null in required f64 value"));
    }
    if let Some(x) = a.as_any().downcast_ref::<Float64Array>() {
        return Ok(x.value(i));
    }
    match ScalarValue::try_from_array(a, i)?.cast_to(&DataType::Float64)? {
        ScalarValue::Float64(Some(x)) => Ok(x),
        _ => Err(invalid()),
    }
}
fn cell<V: Lower>(a: &ArrayRef, i: usize, s: &S, t: &T, c: &mut Cost) -> Result<V> {
    let (a, i) = resolve(a, i)?;
    c.slots(1)?;
    if let T::Option(e) = t {
        return Ok(V::optional(if a.is_null(i) {
            None
        } else {
            Some(cell(a, i, s, e, c)?)
        }));
    }
    if a.is_null(i) {
        return exec_err!("NULL in required Wasm input at row {i}");
    }
    match (s, t) {
        (S::Struct(fields), T::Record(w)) => {
            V::record(w.iter().enumerate().map(|(j, (name, t))| {
                c.field(name)?;
                Ok((
                    name.clone(),
                    cell(a.as_struct().column(j), i, &fields[j].1, t, c)?,
                ))
            }))
        }
        (S::Array(s), T::List(t)) => {
            let values = list(a, i)?;
            V::list(t, (0..values.len()).map(|i| cell(&values, i, s, t, c)))
        }
        (S::String, _) => {
            let text = match a.data_type() {
                DataType::Utf8 => a.as_string::<i32>().value(i),
                DataType::LargeUtf8 => a.as_string::<i64>().value(i),
                DataType::Utf8View => a.as_string_view().value(i),
                _ => return Err(invalid()),
            };
            c.add(text.len())?;
            Ok(V::atom(Atom::String(text)))
        }
        (S::Bytes, _) => {
            let bytes = match a.data_type() {
                DataType::Binary => a.as_binary::<i32>().value(i),
                DataType::LargeBinary => a.as_binary::<i64>().value(i),
                DataType::BinaryView => a.as_binary_view().value(i),
                DataType::FixedSizeBinary(_) => a.as_fixed_size_binary().value(i),
                _ => return Err(invalid()),
            };
            c.slots(bytes.len())?;
            V::list(&T::U8, bytes.iter().map(|b| Ok(V::atom(Atom::U8(*b)))))
        }
        (S::Float64, _) => Ok(V::atom(Atom::F64(number(a, i)?))),
        _ => {
            let v = ScalarValue::try_from_array(a, i)?;
            let b = argument_bytes(&v)?;
            let data = &b[1..];
            Ok(match b[0] {
                1 | 2 => V::atom(Atom::Bool(b[0] == 2)),
                3 | 10 => V::atom(Atom::S64(i64::from_le_bytes(
                    data.try_into().map_err(error)?,
                ))),
                9 => V::atom(Atom::S32(i32::from_le_bytes(
                    data.try_into().map_err(error)?,
                ))),
                4 => {
                    let text = f64::from_le_bytes(data.try_into().map_err(error)?).to_string();
                    c.add(text.len())?;
                    V::atom(Atom::String(&text))
                }
                5 => {
                    let text = std::str::from_utf8(&data[4..]).map_err(error)?;
                    c.add(text.len())?;
                    V::atom(Atom::String(text))
                }
                8 => {
                    c.slots(data.len() - 4)?;
                    V::list(&T::U8, data[4..].iter().map(|b| Ok(V::atom(Atom::U8(*b)))))?
                }
                _ => return Err(invalid()),
            })
        }
    }
}

fn table<V: Lower>(
    layout: &table::Layout,
    r: Request<'_>,
    f: &Function,
    c: &mut Cost,
) -> Result<Vec<V>> {
    use table::Role;
    let mut columns = r.columns.iter();
    let mut next = |s: &S, n: usize| -> Result<&ArrayRef> {
        let a = columns.next().ok_or_else(invalid)?;
        if a.len() != n {
            return Err(invalid());
        }
        codec::check(s, a.data_type())?;
        Ok(a)
    };
    let mut args = Vec::new();
    for (role, (_, w)) in layout.inputs.iter().zip(&f.params) {
        c.slots(1)?;
        args.push(match role {
            Role::Rows => V::atom(Atom::U32(r.rows.try_into().map_err(error)?)),
            Role::Scalar(s) => cell(next(s, 1)?, 0, s, w, c)?,
            Role::Column(s) => table_column(next(s, r.rows)?, s, w, c)?,
            Role::Columns(types) => {
                let T::List(element) = w else {
                    return Err(invalid());
                };
                c.slots(types.len())?;
                V::list(
                    element,
                    types
                        .iter()
                        .map(|s| table_column(next(s, r.rows)?, s, element, c)),
                )?
            }
        })
    }
    if columns.next().is_some() {
        return Err(invalid());
    }
    Ok(args)
}
fn table_column<V: Lower>(a: &ArrayRef, s: &S, w: &T, c: &mut Cost) -> Result<V> {
    if let T::List(element) = w {
        V::list(element, (0..a.len()).map(|i| cell(a, i, s, element, c)))
    } else if shape::bitmap(w) {
        bitmap(
            a.len(),
            |i| {
                let (v, i) = resolve(a, i)?;
                if v.is_null(i) {
                    Ok(None)
                } else {
                    number(v, i).map(Some)
                }
            },
            c,
        )
    } else {
        Err(invalid())
    }
}
