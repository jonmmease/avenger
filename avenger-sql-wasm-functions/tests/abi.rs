use avenger_sql_wasm_functions::{abi::*, frame::*, validate, Kind, Signature, ValueType};
use datafusion::arrow::{array::*, datatypes::*};
use std::sync::Arc;

const META: &str = r#"{"abi":0,"functions":[{"name":"default","kind":"Scalar","inputs":[{"ty":"Float64","constant":false}],"output":"Float64"}],"lifetime":"reusable"}"#;
fn module(json: &str) -> Vec<u8> {
    // Two identity functions and an empty release. The memory holds 1..2 pages.
    let mut m=b"\0asm\x01\0\0\0\x01\x09\x02\x60\x01\x7f\x01\x7f\x60\0\0\x03\x04\x03\0\0\x01\x05\x04\x01\x01\x01\x02\x07\x2c\x04\x06memory\x02\0\x08av_alloc\0\0\x07av_call\0\x01\x0aav_release\0\x02\x0a\x0e\x03\x04\0\x20\0\x0b\x04\0\x20\0\x0b\x02\0\x0b".to_vec();
    let n = 1 + SECTION.len() + json.len();
    m.extend([0, (n as u8) | 128, (n >> 7) as u8, SECTION.len() as u8]);
    m.extend(SECTION.as_bytes());
    m.extend(json.as_bytes());
    m
}
#[test]
fn check_entire_module() {
    let bytes = module(META);
    assert_eq!(validate(&bytes).unwrap().functions[0].kind, Kind::Scalar);
    let mut duplicate: serde_json::Value = serde_json::from_str(META).unwrap();
    let names = duplicate["functions"].as_array_mut().unwrap();
    names.push(names[0].clone());
    for json in [
        duplicate.to_string(),
        META.replace("default", ""),
        META.replace("reusable", "auto"),
        META.replace("\"abi\":0", "\"abi\":0,\"abi\":1"),
        META.replace("0", "1"),
        META.replace("\"abi\"", "\"extra\":false,\"abi\""),
    ] {
        assert!(validate(&module(&json)).is_err())
    }
    let mut broken = bytes.clone();
    broken.push(0);
    assert!(validate(&broken).is_err());
    let mut broken = bytes.clone();
    broken[31] = 0x21;
    assert!(validate(&broken).is_err());
    let mut broken = bytes.clone();
    broken[30] = 0xff;
    assert!(validate(&broken).is_err());
    let mut broken = bytes.clone();
    broken.extend(&bytes[bytes.len() - META.len() - SECTION.len() - 4..]);
    assert!(validate(&broken).is_err());
}
fn echo(ty: ValueType, a: ArrayRef) -> (Frame, Vec<u8>) {
    let m = Signature {
        name: "default".into(),
        kind: Kind::Scalar,
        inputs: vec![Input {
            ty: ty.clone(),
            constant: false,
        }],
        output: ty,
    };
    let mut f = Frame::build(
        (0, &m),
        Request {
            op: Op::Scalar,
            rows: a.len(),
            columns: std::slice::from_ref(&a),
            groups: 0,
            ranges: &[],
            states: &[],
        },
    )
    .unwrap();
    let mut mem = vec![0; 64];
    mem.extend(f.relocate(64).unwrap());
    mem[16] = 1;
    mem[20..24].copy_from_slice(&(a.len() as u32).to_le_bytes());
    // The first argument points at the descriptor at offset 128.
    mem[24] = 128;
    let Output::Column(actual) = f.decode(&mem.as_slice(), 16).unwrap() else {
        panic!()
    };
    assert_eq!(actual.to_data(), a.to_data());
    (f, mem)
}
#[test]
fn nullable_vectors_and_bad_addresses() {
    let (f, mut mem) = echo(
        ValueType::Float64,
        Arc::new(Float64Array::from(vec![Some(9.), None, Some(2.)]).slice(1, 2)),
    );
    assert_eq!(&mem[64..72], &[1, 0, 0, 0, 2, 0, 0, 0]);
    for pos in [0, 1, 128, u32::MAX - 3] {
        assert!(f.decode(&mem.as_slice(), pos).is_err())
    }
    for end in [17, 64, 150, mem.len() - 1] {
        assert!(f.decode(&&mem[..end], 16).is_err())
    }
    for at in [20, 24, 132, 136, 144, 152, 160, 168, 176, 192, 208, 224] {
        mem[at] ^= 1;
        assert!(f.decode(&mem.as_slice(), 16).is_err(), "offset {at}");
        mem[at] ^= 1;
    }
}
#[test]
fn all_leaf_types() {
    use ValueType::*;
    let a = |t, v: ArrayRef| {
        echo(t, v);
    };
    a(
        Boolean,
        Arc::new(BooleanArray::from(vec![Some(true), None])),
    );
    a(Int64, Arc::new(Int64Array::from(vec![i64::MIN])));
    a(String, Arc::new(StringViewArray::from(vec!["é", ""])));
    a(Bytes, Arc::new(BinaryArray::from(vec![b"hi".as_slice()])));
    a(
        Numeric,
        Arc::new(
            Decimal128Array::from(vec![43])
                .with_precision_and_scale(38, 9)
                .unwrap(),
        ),
    );
    a(
        BigNumeric,
        Arc::new(
            Decimal256Array::from(vec![i256::from_i128(45)])
                .with_precision_and_scale(76, 38)
                .unwrap(),
        ),
    );
    a(Date, Arc::new(Date32Array::from(vec![0])));
    a(
        Timestamp,
        Arc::new(TimestampMicrosecondArray::from(vec![12345]).with_timezone("UTC")),
    );
}
#[test]
fn larger_than_the_js_child_limit() {
    let a =
        ListArray::from_iter_primitive::<Int64Type, _, _>([Some((0..1_000_001).map(Some)), None]);
    let (f, mut bytes) = echo(ValueType::Array(Box::new(ValueType::Int64)), Arc::new(a));
    let children = u32::from_le_bytes(bytes[172..176].try_into().unwrap()) as usize;
    bytes[children..children + 4].copy_from_slice(&128u32.to_le_bytes());
    assert!(f.decode(&bytes.as_slice(), 16).is_err());
}
