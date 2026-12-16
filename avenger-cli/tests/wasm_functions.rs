use std::{fs, process::Command};

#[test]
fn inspect_analyze_and_run_are_independent() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    fs::write(root.join("avenger.toml"), "").unwrap();
    let module = include_bytes!("../../avenger-wasm-guest/fixtures/square/square.wasm");
    fs::write(root.join("square.wasm"), module).unwrap();
    let sql="CREATE FUNCTION sq(x FLOAT64) RETURNS FLOAT64 LANGUAGE wasm AS FILE 'square.wasm'; FROM UNNEST([3.0]) AS x |> SELECT sq(x) AS y";
    fs::write(root.join("chart.av.sql"), sql).unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_avenger"))
            .current_dir(root)
            .args(args)
            .output()
            .unwrap()
    };
    let info = cli(&["wasm", "check", "square.wasm"]);
    assert!(info.status.success());
    let desc: serde_json::Value = serde_json::from_slice(&info.stdout).unwrap();
    assert_eq!(desc["signature"]["abi"], 0);
    assert_eq!(desc["memory_pages"]["maximum"], 4096);
    let checked = cli(&["check", "chart.av.sql"]);
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    for args in [vec!["query", sql], vec!["query", "--allow-js", sql]] {
        assert!(!cli(&args).status.success());
    }
    let output = cli(&["query", "--allow-wasm", sql]);
    if cfg!(feature = "wasm-functions") {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains('9'));
    } else {
        assert!(!output.status.success());
    }
    fs::write(
        root.join("avenger.toml"),
        "[wasm.build.square]\nmanifest='missing/Cargo.toml'\noutput='square.wasm'\n",
    )
    .unwrap();
    assert!(!cli(&["wasm", "build", "square", "--offline"])
        .status
        .success());
    assert_eq!(fs::read(root.join("square.wasm")).unwrap(), module);
}
