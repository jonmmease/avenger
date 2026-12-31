fn main() {
    compile_macos_recorder();
    #[cfg(feature = "embed-runtime")]
    configure_embedded_runtime();
}

fn compile_macos_recorder() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let source = "src/interact/avfoundation.m";
    println!("cargo:rerun-if-changed={source}");
    cc::Build::new()
        .file(source)
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("avenger_record");
    for framework in ["AVFoundation", "CoreMedia", "CoreVideo", "Foundation"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}

#[cfg(feature = "embed-runtime")]
fn configure_embedded_runtime() {
    use std::path::PathBuf;

    println!("cargo:rerun-if-env-changed=AVENGER_QUARTO2_RUNTIME_DIR");
    let dir = match std::env::var_os("AVENGER_QUARTO2_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("../target/quarto2-runtime"),
    };

    for (env_key, filename) in [
        (
            "AVENGER_EMBEDDED_CHART_WASM",
            "avenger_chart_web_bg.wasm.gz",
        ),
        ("AVENGER_EMBEDDED_CHART_JS", "avenger_chart_web.js"),
        (
            "AVENGER_EMBEDDED_QUERY_WASM",
            "avenger_query_web_bg.wasm.gz",
        ),
        ("AVENGER_EMBEDDED_QUERY_JS", "avenger_query_web.js"),
    ] {
        let path = dir.join(filename);
        if !path.is_file() {
            panic!(
                "embed-runtime requires {} (not found). Run avenger-cli/quarto2/scripts/fetch-runtime.sh or avenger-cli/quarto2/scripts/build-runtime.sh, or set AVENGER_QUARTO2_RUNTIME_DIR.",
                path.display()
            );
        }
        let resolved = path.canonicalize().unwrap_or(path);
        println!("cargo:rerun-if-changed={}", resolved.display());
        println!("cargo:rustc-env={env_key}={}", resolved.display());
    }
}
