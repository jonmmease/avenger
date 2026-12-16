use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn init(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_avenger"))
        .current_dir(dir)
        .args(["wasm", "init", "--offline"])
        .args(args)
        .env_remove("AVENGER_CACHE_DIR")
        .env("PATH", "")
        .output()
        .unwrap()
}

fn files(root: &Path) -> BTreeSet<PathBuf> {
    let mut result = BTreeSet::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let name = path.strip_prefix(root).unwrap();
        if path.is_dir() {
            result.extend(files(&path).into_iter().map(|child| name.join(child)));
        } else {
            result.insert(name.to_owned());
        }
    }
    result
}

#[test]
fn standalone_starters_need_no_build_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // The enclosing project must not influence the starter.
    fs::write(root.join("avenger.toml"), "invalid").unwrap();
    for (language, name) in [("c", "with spaces/"), ("rust", "guest")] {
        let result = init(root, &["--language", language, name]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!init(root, &["--language", language, name]).status.success());
    }
    let c = root.join("with spaces");
    let rust = root.join("guest");
    assert_eq!(
        fs::read_to_string(root.join("avenger.toml")).unwrap(),
        "invalid"
    );
    assert_eq!(
        fs::read(c.join("example.av.sql")).unwrap(),
        fs::read(rust.join("example.av.sql")).unwrap()
    );
    assert_eq!(
        files(&c),
        [
            "Makefile",
            "README.md",
            "avenger.h",
            "avenger.toml",
            "example.av.sql",
            "function.c"
        ]
        .map(PathBuf::from)
        .into()
    );

    let read_toml = |p: PathBuf| {
        fs::read_to_string(p)
            .unwrap()
            .parse::<toml::Value>()
            .unwrap()
    };
    let manifest = read_toml(rust.join("guest/Cargo.toml"));
    let lock = read_toml(rust.join("guest/Cargo.lock"));
    let mut expected: BTreeSet<PathBuf> = [
        "avenger.toml",
        "README.md",
        "example.av.sql",
        "guest/build.rs",
        "guest/rust-toolchain.toml",
        "guest/Cargo.toml",
        "guest/Cargo.lock",
        "guest/src/lib.rs",
        "guest/vendor/LICENSE",
    ]
    .map(PathBuf::from)
    .into();
    let vendor = rust.join("guest/vendor");
    for name in [
        "avenger-wasm-abi",
        "avenger-wasm-guest",
        "avenger-wasm-guest-macros",
    ] {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name);
        let dir = vendor.join(name);
        for path in files(&src.join("src"))
            .into_iter()
            .map(|p| Path::new("src").join(p))
            .chain([PathBuf::from("Cargo.toml")])
        {
            expected.insert(dir.strip_prefix(&rust).unwrap().join(&path));
            assert_eq!(
                fs::read(src.join(&path)).unwrap(),
                fs::read(dir.join(&path)).unwrap()
            );
        }
        let data = read_toml(dir.join("Cargo.toml"));
        assert!(
            !src.join("build.rs").exists(),
            "{name} needs a build script"
        );
        for key in ["target", "test", "bin", "example", "bench"] {
            assert!(
                data.get(key).is_none(),
                "review {name} {key} for the guest snapshot"
            );
        }
        for (key, spec) in data["package"].as_table().unwrap() {
            assert!(
                spec.get("workspace").is_none(),
                "mirror {name} package.{key}"
            );
        }
        assert!(lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |p| p["name"].as_str() == Some(name) && p["version"] == data["package"]["version"]
            ));
        for (key, value) in data.as_table().unwrap() {
            if key.ends_with("dependencies") {
                for (dep, spec) in value.as_table().unwrap() {
                    if spec.get("workspace").is_some() {
                        assert!(manifest["workspace"]["dependencies"].get(dep).is_some());
                    }
                    if let Some(path) = spec.get("path") {
                        assert!(dir
                            .join(path.as_str().unwrap())
                            .canonicalize()
                            .unwrap()
                            .starts_with(vendor.canonicalize().unwrap()));
                    }
                }
            }
        }
    }
    assert_eq!(files(&rust), expected);
}

#[test]
fn init_requires_a_language_and_new_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("empty")).unwrap();
    fs::write(dir.join("file"), "keep").unwrap();
    for args in [
        &["new"][..],
        &["--language", "cpp", "new"],
        &["--language", "rust"],
    ] {
        assert!(!init(dir, args).status.success());
    }
    for path in ["", ".", "..", "empty", "file", "missing/child"] {
        assert!(!init(dir, &["--language", "c", path]).status.success());
    }
    #[cfg(unix)]
    for (link, target) in [("link", "empty"), ("dangling", "missing")] {
        std::os::unix::fs::symlink(target, dir.join(link)).unwrap();
        assert!(!init(dir, &["--language", "rust", link]).status.success());
    }
    assert!(fs::read_dir(dir.join("empty")).unwrap().next().is_none());
    assert_eq!(fs::read_to_string(dir.join("file")).unwrap(), "keep");
    assert!(!dir.join("missing").exists());
    assert!(!dir.join("new").exists());
}
