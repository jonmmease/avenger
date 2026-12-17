#![cfg(feature = "npm")]
use std::{fs, process::Command};

#[test]
fn vendor_replay_requires_project_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let manifest = root.join("avenger.toml");
    fs::write(&manifest, "[npm]\nvendor=true").unwrap();
    let src = "export const timesTwo=x=>x*2;";
    use sha2::{Digest, Sha512};
    let digest = Sha512::digest(src);
    use base64::{engine::general_purpose::STANDARD, Engine};
    let integrity = format!("sha512-{}", STANDARD.encode(digest));
    let hash = avenger_sql_js_functions_npm::filename(&integrity).unwrap();
    fs::write(root.join("avenger.lock"),format!("version=0\n[npm.specifiers]\na='a@1.0.0'\n[npm.modules.'a@1.0.0']\nsize={}\nintegrity='{integrity}'\n",src.len())).unwrap();
    let cache = root.join("cache/npm/jsdelivr");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join(&hash), src).unwrap();
    let file = root.join(avenger_sql_js_functions_npm::VENDOR).join(&hash);
    let sql="CREATE FUNCTION f(x FLOAT64) RETURNS FLOAT64 LANGUAGE js OPTIONS(library=['a']) AS 'return libraries[\"a\"].timesTwo(x)'; FROM UNNEST([4.0]) AS x |> SELECT f(x) AS answer;";
    let run = |args: &[&str], cache: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_avenger"));
        cmd.current_dir(root)
            .env_remove("HOME")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("LOCALAPPDATA")
            .env_remove("AVENGER_CACHE_DIR");
        if cache {
            cmd.env("AVENGER_CACHE_DIR", root.join("cache"));
        }
        cmd.args(args).output().unwrap()
    };
    let query = ["query", "--allow-js", "--output", "json", sql];
    assert!(!run(&query, true).status.success());
    let result = run(&["vendor", "--offline", "--locked"], true);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), src);
    let result = run(&query, false);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains('8'));
    fs::write(&file, "corrupt").unwrap();
    assert!(!run(&query, true).status.success());
    assert!(run(&["vendor", "--offline"], true).status.success());
    assert!(!run(&["update", "--offline"], true).status.success());
    assert!(!run(&["update", "--locked"], true).status.success());
    fs::write(manifest, "").unwrap();
    assert!(run(&["query", "--offline", "--allow-js", sql], true)
        .status
        .success());
}
