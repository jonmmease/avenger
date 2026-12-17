#![cfg(feature = "inspect")]

use avenger_sql_wasm_functions_interface::{inspect, Type};

#[test]
fn resolve_roles_before_type_matching() {
    let component = inspect(&include_bytes!("fixtures/demo.wasm")[..]).unwrap();
    let api = component.interface();
    assert_eq!(api.select(true, None).unwrap(), "avenger:demo/grouped-sum");
    assert!(api.select(false, None).is_err());
    assert!(api
        .select(false, Some("avenger:demo/grouped-sum#merge"))
        .is_err());
    let path = api
        .select(false, Some("avenger:demo/functions#square"))
        .unwrap();
    assert!(matches!(api.functions[path].params[0].1, Type::Record(_)));
}

#[test]
fn composed_guest_keeps_exported_types() {
    let component = inspect(&include_bytes!("fixtures/closed.wasm")[..]).unwrap();
    let api = component.interface();
    assert_eq!(
        api.entries(false),
        [
            "avenger:fixture/identity#same",
            "avenger:fixture/math#square"
        ]
    );
}

#[test]
fn versioned_selector_and_inert_start() {
    let bytes = wat::parse_str(
        r#"(component
   (core module $m (func $trap unreachable) (start $trap) (func (export "go")))
   (core instance $i (instantiate $m))
   (func $go (canon lift (core func $i "go")))
   (instance $api (export "go" (func $go)))
   (export "acme:test/math@1.2.3" (instance $api)))"#,
    )
    .unwrap();
    let component = inspect(bytes).unwrap();
    assert_eq!(
        component.interface().select(false, None).unwrap(),
        "acme:test/math@1.2.3#go"
    );
}

#[test]
fn reject_open_or_unsupported_artifacts() {
    for wat in [
        r#"(module)"#,
        r#"(component (import "api" (instance (export "run" (func)))))"#,
        r#"(component (core module (memory i64 1)))"#,
        r#"(component (core module (memory 1 2 shared)))"#,
        r#"(component (type $r (resource (rep i32))) (export "handle" (type $r)))"#,
    ] {
        assert!(inspect(wat::parse_str(wat).unwrap()).is_err(), "{wat}");
    }
    assert!(inspect(&include_bytes!("fixtures/demo.wasm")[..24]).is_err());
}

#[test]
fn reject_expansion_of_empty_instances() {
    let mut text = "(component (component $c0)".to_owned();
    for i in 1..19 {
        text.push_str(&format!("(component $c{i} (alias outer 1 $c{} (component $n)) (instance (instantiate $n)) (instance (instantiate $n)))",i-1));
    }
    text.push_str(" (instance (instantiate $c18)))");
    let err = inspect(wat::parse_str(text).unwrap()).unwrap_err();
    assert!(err.to_string().contains("instantiation graph"), "{err:#}");
}

#[test]
fn reject_component_start() {
    let wat = r#"(component (core module $m (func (export "go")))
        (core instance $i (instantiate $m))
        (func $go (canon lift (core func $i "go"))) (start $go))"#;
    assert!(inspect(wat::parse_str(wat).unwrap()).is_err());
}
