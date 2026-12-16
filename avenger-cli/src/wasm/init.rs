use clap::ValueEnum;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, ValueEnum)]
pub enum Language {
    C,
    Rust,
}

type Asset = (&'static str, &'static [u8]);

macro_rules! template {
    ($name:literal, $source:literal) => {
        (
            $name,
            include_bytes!(concat!("../../templates/wasm/", $source)),
        )
    };
}

macro_rules! vendor {
    ($source:literal) => {
        (
            concat!("guest/vendor/", $source),
            include_bytes!(concat!("../../../", $source)),
        )
    };
}

const C: &[Asset] = &[
    template!("avenger.toml", "c/avenger.toml.in"),
    template!("README.md", "c/README.md"),
    template!("avenger.h", "c/avenger.h"),
    template!("function.c", "c/function.c"),
    template!("Makefile", "c/Makefile"),
];

const RUST: &[Asset] = &[
    template!("avenger.toml", "rust/avenger.toml.in"),
    template!("README.md", "rust/README.md"),
    template!("guest/Cargo.toml", "rust/Cargo.toml.in"),
    template!("guest/Cargo.lock", "rust/Cargo.lock.in"),
    template!("guest/rust-toolchain.toml", "rust/rust-toolchain.toml.in"),
    template!("guest/build.rs", "rust/build.rs.in"),
    template!("guest/src/lib.rs", "rust/lib.rs.in"),
    vendor!("LICENSE"),
    vendor!("avenger-wasm-abi/Cargo.toml"),
    vendor!("avenger-wasm-abi/src/lib.rs"),
    vendor!("avenger-wasm-guest-macros/Cargo.toml"),
    vendor!("avenger-wasm-guest-macros/src/lib.rs"),
    vendor!("avenger-wasm-guest-macros/src/schema.rs"),
    vendor!("avenger-wasm-guest/Cargo.toml"),
    vendor!("avenger-wasm-guest/src/input.rs"),
    vendor!("avenger-wasm-guest/src/lib.rs"),
    vendor!("avenger-wasm-guest/src/output.rs"),
    vendor!("avenger-wasm-guest/src/state.rs"),
];

pub(super) fn create(language: Language, root: &Path) -> io::Result<()> {
    let (files, build) = match language {
        Language::C => (
            C,
            "set WASI_SDK_PATH to the WASI SDK directory and run make",
        ),
        Language::Rust => (RUST, "run avenger wasm build square"),
    };
    let sql: Asset = template!("example.av.sql", "example.av.sql");
    write_project(root, files.iter().copied().chain([sql]))?;
    println!("Created {}. In that directory, {build}.", root.display());
    println!("Then run avenger query --allow-wasm -f example.av.sql");
    Ok(())
}

// Only the destination's parent may already exist. Never remove an entire tree on failure.
fn write_project(root: &Path, assets: impl Iterator<Item = Asset>) -> io::Result<()> {
    fs::create_dir(root).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "Expected a new directory under an existing parent. Cannot create {}. {e}",
                root.display()
            ),
        )
    })?;
    let mut dirs = vec![root.to_owned()];
    let mut files = Vec::new();
    for (name, contents) in assets {
        let path = root.join(name);
        let mut write = || -> io::Result<()> {
            let mut dir = root.to_owned();
            for component in Path::new(name).parent().unwrap().components() {
                dir.push(component);
                if !dirs.contains(&dir) {
                    fs::create_dir(&dir)?;
                    dirs.push(dir.clone());
                }
            }
            let mut file = File::create_new(&path)?;
            files.push(path.clone());
            file.write_all(contents)
        };
        if let Err(e) = write() {
            let mut message = format!("Cannot write {}. {e}", path.display());
            let mut cleanup = |p: PathBuf, result: io::Result<()>| {
                if let Err(reason) = result {
                    message.push_str(&format!(" Could not remove {}. {reason}", p.display()));
                }
            };
            for file in files.into_iter().rev() {
                let result = fs::remove_file(&file);
                cleanup(file, result);
            }
            for dir in dirs.into_iter().rev() {
                let result = fs::remove_dir(&dir);
                cleanup(dir, result);
            }
            return Err(io::Error::new(e.kind(), message));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_writes_remove_only_created_paths() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("new");
        let file: Asset = ("guest/src/lib.rs", b"");
        assert_eq!(
            write_project(&root, [file, file].into_iter())
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(!root.exists());
        assert!(parent.path().is_dir());
    }
}
