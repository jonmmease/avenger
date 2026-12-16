#![cfg(all(feature = "javascript", feature = "wasm-functions", feature = "npm"))]
use std::{
    path::Path,
    process::{Command, Output},
};

fn query(sql: &str, flags: &[&str]) -> Output {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/js-wasm-hashes");
    let cache = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_avenger"))
        .current_dir(root)
        .env_remove("AVENGER_ALLOW_JS")
        .env_remove("AVENGER_ALLOW_WASM")
        .env("AVENGER_CACHE_DIR", cache.path())
        .args(["query", "--locked", "--offline", "--output", "json"])
        .args(flags)
        .arg(sql)
        .output()
        .unwrap()
}
fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
const BOTH: &[&str] = &["--allow-js", "--allow-wasm"];

#[test]
fn native_grants_are_independent() {
    let sql = r#"CREATE FUNCTION probe(x STRING) RETURNS STRING LANGUAGE js AS 'return typeof WebAssembly';
        FROM UNNEST(['abc']) AS x |> SELECT probe(x) AS result"#;
    assert!(success(query(sql, &["--allow-js"])).contains("undefined"));
    assert!(success(query(sql, BOTH)).contains("object"));
    assert!(
        String::from_utf8_lossy(&query(sql, &["--allow-wasm"]).stderr)
            .contains("JavaScript execution is disabled")
    );
}
#[test]
fn embedded_hashes() {
    let sql = include_str!("../../examples/js-wasm-hashes/hashes.av.sql");
    assert!(String::from_utf8_lossy(&query(sql, &["--allow-js"]).stderr)
        .contains("JavaScript initialization"));
    let result = success(query(sql, BOTH));
    let rows: serde_json::Value = serde_json::from_str(&result).unwrap();
    assert_eq!(
        rows,
        serde_json::json!([
            {"s":"abc","fingerprint":"44bc2cf5ad770999","digest":"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"},
            {"s":"","fingerprint":"ef46db3751d8e999","digest":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"},
            {"s":"⚽","fingerprint":"33fbcd5769219115","digest":"e5de5a517083c6eb8c22522487a7c8f00f7311d3438c41a5bebf4fa3a1807875"},
            {"s":null,"fingerprint":null,"digest":null}
        ])
    );
}
