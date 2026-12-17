use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum Language {
    Rust,
    C,
    Cpp,
}

type File = (&'static str, &'static [u8]);
macro_rules! template {
    ($dir:literal,$name:literal) => {
        (
            $name,
            include_bytes!(concat!("templates/", $dir, "/", $name, ".in")),
        )
    };
}

fn files(language: Language) -> Vec<File> {
    let mut out: Vec<File> = vec![
        template!("common", "api.wit"),
        template!("common", "usage.av.sql"),
    ];
    match language {
        Language::Rust => out.extend_from_slice(&[
            template!("rust", ".cargo/config.toml"),
            template!("rust", ".gitignore"),
            template!("rust", "Cargo.toml"),
            template!("rust", "rust-toolchain.toml"),
            template!("rust", "README.md"),
            template!("rust", "src/lib.rs"),
        ]),
        Language::C | Language::Cpp => {
            out.extend_from_slice(&[
                template!("native", ".gitignore"),
                template!("native", "README.md"),
                template!("native", "FinishComponent.cmake"),
                template!("native", "conanfile.txt"),
                template!("native", "conan.lock"),
                template!("native", "settings_user.yml"),
            ]);
            if matches!(language, Language::C) {
                out.extend_from_slice(&[
                    template!("c", "CMakeLists.txt"),
                    template!("c", "guest.c"),
                    template!("c", "wasi"),
                ]);
            } else {
                out.extend_from_slice(&[
                    template!("cpp", "CMakeLists.txt"),
                    template!("cpp", "guest.cpp"),
                    template!("cpp", "wasi"),
                ]);
            }
        }
    }
    out
}

/// Never replace a user's file. Roll back only paths created by this invocation.
pub(super) fn create(directory: &Path, language: Language) -> io::Result<()> {
    if directory.as_os_str().is_empty() || directory.components().any(|c| c == Component::ParentDir)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a guest directory without ..",
        ));
    }
    let directory: PathBuf = directory.components().collect();
    let mut written = Vec::new();
    let mut dirs = Vec::new();
    let result = (|| {
        ensure_path(&directory, &mut dirs)?;
        for (name, source) in files(language) {
            let path = directory.join(name);
            ensure_path(path.parent().unwrap(), &mut dirs)?;
            let mut file = fs::File::create_new(&path)
                .map_err(|e| io::Error::new(e.kind(), format!("{name}: {e}")))?;
            written.push(path);
            file.write_all(source)?;
        }
        Ok(())
    })();
    if result.is_err() {
        for file in written.iter().rev() {
            let _ = fs::remove_file(file);
        }
        for dir in dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }
    result
}
fn ensure_path(dir: &Path, created: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut missing = Vec::new();
    for parent in dir.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
        match parent.symlink_metadata() {
            Ok(meta) if meta.is_dir() => break,
            // Allow system aliases such as /tmp in the destination prefix.
            // A symlink at the destination or at a template directory is a conflict.
            Ok(meta) if parent != dir && meta.is_symlink() && parent.is_dir() => break,
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Expected a directory at {}", parent.display()),
                ))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing.push(parent),
            Err(e) => return Err(e),
        }
    }
    for p in missing.into_iter().rev() {
        fs::create_dir(p)?;
        created.push(p.to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_a_new_nested_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("guest project/new/.");
        create(&dir, Language::Rust).unwrap();
        assert!(dir.join("src/lib.rs").is_file());
        assert!(dir.join(".cargo/config.toml").is_file());
        assert!(!dir.join("Cargo.lock").exists());
    }
    #[test]
    fn conflict_leaves_existing_project_intact() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap();
        fs::write(path.join("Cargo.toml"), "existing").unwrap();
        assert!(create(&path, Language::Rust).is_err());
        assert_eq!(
            fs::read_to_string(path.join("Cargo.toml")).unwrap(),
            "existing"
        );
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        assert!(create(&path.join("../escape"), Language::Rust).is_err());
    }
}
