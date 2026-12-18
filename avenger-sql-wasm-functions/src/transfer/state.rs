//! One schema-directed payload per group. Column boundaries are reconstructed
//! only while invoking a component. There are no guest pointers in spill data.
use super::*;

pub(super) fn load<V: Lower>(t: &T, states: &[&[u8]], c: &mut Cost) -> Result<V> {
    if states.len() > MAX_BYTES / 40 {
        return Err(invalid());
    }
    let mut data = states.to_vec();
    let v = read_columns(t, &mut data, c)?;
    if data.iter().any(|s| !s.is_empty()) {
        return exec_err!("Trailing bytes in Wasm state");
    }
    Ok(v)
}
fn read_columns<V: Lower>(t: &T, data: &mut [&[u8]], c: &mut Cost) -> Result<V> {
    c.slots(1)?;
    match t {
        T::List(e) => V::list(e, data.iter_mut().map(|b| read(e, b, c))),
        _ if shape::bitmap(t) => input::bitmap(
            data.len(),
            |i| {
                let b = &mut data[i];
                Ok(match take::<1>(b)?[0] {
                    0 => None,
                    1 => Some(f64::from_le_bytes(take(b)?)),
                    _ => return Err(invalid()),
                })
            },
            c,
        ),
        T::Record(f) => V::record(f.iter().map(|(k, t)| {
            c.field(k)?;
            Ok((k.clone(), read_columns(t, data, c)?))
        })),
        _ => Err(invalid()),
    }
}
fn take<const N: usize>(b: &mut &[u8]) -> Result<[u8; N]> {
    let Some((x, tail)) = b.split_first_chunk() else {
        return Err(invalid());
    };
    *b = tail;
    Ok(*x)
}
fn read<V: Lower>(t: &T, b: &mut &[u8], c: &mut Cost) -> Result<V> {
    c.slots(1)?;
    Ok(match t {
        T::Bool => V::atom(Atom::Bool(match take::<1>(b)?[0] {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        })),
        T::U8 => V::atom(Atom::U8(take::<1>(b)?[0])),
        T::U32 => V::atom(Atom::U32(u32::from_le_bytes(take(b)?))),
        T::U64 => V::atom(Atom::U64(u64::from_le_bytes(take(b)?))),
        T::S32 => V::atom(Atom::S32(i32::from_le_bytes(take(b)?))),
        T::S64 => V::atom(Atom::S64(i64::from_le_bytes(take(b)?))),
        T::F64 => V::atom(Atom::F64(f64::from_le_bytes(take(b)?))),
        T::String => {
            let n = u32::from_le_bytes(take(b)?) as usize;
            c.add(n)?;
            let (text, tail) = b.split_at_checked(n).ok_or_else(invalid)?;
            *b = tail;
            V::atom(Atom::String(std::str::from_utf8(text).map_err(error)?))
        }
        T::Option(e) => V::optional(match take::<1>(b)?[0] {
            0 => None,
            1 => Some(read(e, b, c)?),
            _ => return Err(invalid()),
        }),
        T::List(e) if **e == T::U8 => {
            let n = u32::from_le_bytes(take(b)?) as usize;
            if n > MAX_BYTES / 40 {
                return Err(invalid());
            }
            let (bytes, tail) = b.split_at_checked(n).ok_or_else(invalid)?;
            *b = tail;
            c.slots(n)?;
            V::bytes(bytes)?
        }
        T::List(e) => {
            let n = u32::from_le_bytes(take(b)?) as usize;
            if n > MAX_BYTES / 40 {
                return Err(invalid());
            }
            V::list(e, (0..n).map(|_| read(e, b, c)))?
        }
        T::Record(f) => V::record(f.iter().map(|(k, t)| {
            c.field(k)?;
            Ok((k.clone(), read(t, b, c)?))
        }))?,
        _ => return Err(invalid()),
    })
}

pub(super) fn save<V: Lift>(t: &T, v: &V, n: usize, c: &mut Cost) -> Result<Vec<Vec<u8>>> {
    if n > MAX_BYTES / 40 {
        return Err(invalid());
    }
    let mut out = vec![Vec::new(); n];
    write_columns(t, v, &mut out, c)?;
    Ok(out)
}
fn write_columns<V: Lift>(t: &T, v: &V, out: &mut [Vec<u8>], c: &mut Cost) -> Result<()> {
    c.slots(1)?;
    match t {
        T::List(e) => {
            if v.length()? != out.len() {
                return exec_err!("Wasm group count mismatch");
            }
            for (i, b) in out.iter_mut().enumerate() {
                write(e, &v.item(i)?, b, c)?;
            }
        }
        _ if shape::bitmap(t) => output::bitmap(v, out.len(), c, |i, x| {
            out[i].push(x.is_some() as u8);
            if let Some(x) = x {
                out[i].extend(x.to_le_bytes())
            }
        })?,
        T::Record(f) => {
            for (i, (k, t)) in f.iter().enumerate() {
                c.field(k)?;
                write_columns(t, &v.field(i, k)?, out, c)?;
            }
        }
        _ => return Err(invalid()),
    }
    Ok(())
}
fn write<V: Lift>(t: &T, v: &V, b: &mut Vec<u8>, c: &mut Cost) -> Result<()> {
    c.slots(1)?;
    match t {
        T::Option(e) => {
            let x = v.present()?;
            b.push(x.is_some() as u8);
            if let Some(x) = x {
                write(e, &x, b, c)?
            }
        }
        T::List(e) if **e == T::U8 => {
            let bytes = v.bytes()?;
            c.slots(bytes.len())?;
            b.extend(u32::try_from(bytes.len()).map_err(error)?.to_le_bytes());
            b.extend(bytes);
        }
        T::List(e) => {
            let n = v.length()?;
            b.extend(u32::try_from(n).map_err(error)?.to_le_bytes());
            for i in 0..n {
                write(e, &v.item(i)?, b, c)?
            }
        }
        T::Record(f) => {
            for (i, (k, t)) in f.iter().enumerate() {
                c.field(k)?;
                write(t, &v.field(i, k)?, b, c)?;
            }
        }
        _ => match (t, v.atom(t)?) {
            (T::Bool, ScalarValue::Boolean(Some(x))) => b.push(x as u8),
            (T::U8, ScalarValue::UInt8(Some(x))) => b.push(x),
            (T::U32, ScalarValue::UInt32(Some(x))) => b.extend(x.to_le_bytes()),
            (T::U64, ScalarValue::UInt64(Some(x))) => b.extend(x.to_le_bytes()),
            (T::S32, ScalarValue::Int32(Some(x))) => b.extend(x.to_le_bytes()),
            (T::S64, ScalarValue::Int64(Some(x))) => b.extend(x.to_le_bytes()),
            (T::F64, ScalarValue::Float64(Some(x))) => b.extend(x.to_le_bytes()),
            (T::String, ScalarValue::Utf8View(Some(x))) => {
                c.add(x.len())?;
                b.extend((x.len() as u32).to_le_bytes());
                b.extend(x.as_bytes())
            }
            _ => return Err(invalid()),
        },
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value that records how a host got it.
    #[derive(Clone, Debug, PartialEq)]
    enum Value {
        Byte(u8),
        Bytes(Vec<u8>),
        Maybe(Option<Box<Value>>),
        List(Vec<Value>),
    }
    impl Lower for Value {
        fn atom(a: Atom<'_>) -> Self {
            match a {
                Atom::U8(x) => Self::Byte(x),
                _ => unreachable!(),
            }
        }
        fn optional(v: Option<Self>) -> Self {
            Self::Maybe(v.map(Box::new))
        }
        fn list(_: &T, items: impl ExactSizeIterator<Item = Result<Self>>) -> Result<Self> {
            items.collect::<Result<_>>().map(Self::List)
        }
        fn record(_: impl Iterator<Item = Result<(String, Self)>>) -> Result<Self> {
            unreachable!()
        }
        fn bytes(bytes: &[u8]) -> Result<Self> {
            Ok(Self::Bytes(bytes.to_vec()))
        }
    }
    impl Lift for Value {
        fn atom(&self, _: &T) -> Result<ScalarValue> {
            match self {
                Self::Byte(x) => Ok(ScalarValue::UInt8(Some(*x))),
                _ => Err(invalid()),
            }
        }
        fn present(&self) -> Result<Option<Self>> {
            match self {
                Self::Maybe(x) => Ok(x.as_deref().cloned()),
                _ => Err(invalid()),
            }
        }
        fn length(&self) -> Result<usize> {
            match self {
                Self::List(items) => Ok(items.len()),
                _ => Err(invalid()),
            }
        }
        fn item(&self, i: usize) -> Result<Self> {
            match self {
                Self::List(items) => items.get(i).cloned().ok_or_else(invalid),
                _ => Err(invalid()),
            }
        }
        fn field(&self, _: usize, _: &str) -> Result<Self> {
            Err(invalid())
        }
        fn bytes(&self) -> Result<Vec<u8>> {
            match self {
                Self::Bytes(bytes) => Ok(bytes.clone()),
                _ => Err(invalid()),
            }
        }
    }

    #[test]
    fn the_lists_of_bytes_of_a_state_pass_whole() {
        let bytes = || Box::new(T::List(Box::new(T::U8)));
        let some = |b: &[u8]| Value::Maybe(Some(Box::new(Value::Bytes(b.to_vec()))));
        for (ty, value) in [
            (
                T::List(bytes()),
                Value::List(vec![Value::Bytes(vec![1, 2]), Value::Bytes(vec![])]),
            ),
            (
                T::List(Box::new(T::Option(bytes()))),
                Value::List(vec![some(&[3]), Value::Maybe(None)]),
            ),
            // A list of bytes at the top has one byte for each group.
            (
                T::List(Box::new(T::U8)),
                Value::List(vec![Value::Byte(7), Value::Byte(8)]),
            ),
        ] {
            let states = save(&ty, &value, 2, &mut Cost::default()).unwrap();
            let states: Vec<&[u8]> = states.iter().map(Vec::as_slice).collect();
            let loaded: Value = load(&ty, &states, &mut Cost::default()).unwrap();
            assert_eq!(loaded, value);
        }
        // A length past the end of the state is an error.
        let short: &[u8] = &[2, 0, 0, 0, 1];
        let loaded = load::<Value>(&T::List(bytes()), &[short], &mut Cost::default());
        assert!(loaded.is_err());
    }
}
