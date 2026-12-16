//! Project templates and explicit local builds. Nothing on the analysis or execution path runs Cargo.
mod init;
use super::Status;
use avenger_sql_project::{Analysis, ProjectFiles};
use avenger_sql_syntax::ast::{AstNode, CreateFunctionStmt, WasmFile};
use avenger_sql_wasm_functions::Module;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(clap::Subcommand)]
pub enum Action {
    /// Create a new C or Rust project without installing tools or building code.
    Init {
        #[arg(long, value_enum)]
        language: init::Language,
        directory: PathBuf,
    },
    /// Inspect a local module without executing it.
    Check { path: PathBuf },
    /// Run trusted Cargo build scripts, then validate and replace one module.
    Build {
        name: String,
        #[arg(long, default_value = ".")]
        project: PathBuf,
    },
}
type Error = Box<dyn std::error::Error>;
pub async fn run(action: Action, offline: bool) -> Result<Status, String> {
    checked(action, offline)
        .await
        .map(|()| Status::Ok)
        .map_err(|e| e.to_string())
}
fn inspect(path: &Path) -> Result<Module, Error> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err("Expected a regular Wasm file".into());
    }
    let bytes = fs::read(path)?;
    Ok(Module::parse(bytes.into())?)
}
async fn checked(action: Action, offline: bool) -> Result<(), Error> {
    let (name, project) = match action {
        Action::Init {
            language,
            directory,
        } => return Ok(init::create(language, &directory)?),
        Action::Check { path } => {
            let module = inspect(&path)?;
            let (min, max) = module.memory_pages();
            println!(
                "{}",
                serde_json::json!({"sha256":format!("{:x}",Sha256::digest(module.bytes())),"imports":[],"memory_pages":{"minimum":min,"maximum":max},"signature":module.metadata()})
            );
            return Ok(());
        }
        Action::Build { name, project } => (name, project),
    };
    let files = ProjectFiles::find(&project).await?;
    let root = files
        .source()
        .base()
        .to_file_path()
        .map_err(|_| "Expected a local project")?
        .canonicalize()?;
    let config = files
        .manifest()
        .wasm
        .build
        .get(&name)
        .ok_or_else(|| format!("Expected [wasm.build.{name}] in avenger.toml"))?;
    let local = |path: &str| -> Result<PathBuf, Error> {
        if files.in_nested_project(path) {
            return Err("Wasm build path crosses a child project".into());
        }
        let mut full = root.clone();
        for part in path.split('/') {
            full.push(part);
            if full.is_symlink() {
                return Err("A Wasm build path cannot follow a symlink".into());
            }
        }
        Ok(full)
    };
    let manifest = local(&config.manifest)?;
    let output = local(&config.output)?;
    let dir = manifest.parent().ok_or("Expected the package directory")?;
    let pin = dir
        .ancestors()
        .take_while(|path| path.starts_with(&root))
        .map(|path| path.join("rust-toolchain.toml"))
        .find(|p| p.is_file())
        .ok_or("Pin an installed Rust toolchain in rust-toolchain.toml")?;
    let pin: toml::Value = toml::from_str(&fs::read_to_string(pin)?)?;
    let channel = pin
        .get("toolchain")
        .and_then(|t| t.get("channel"))
        .and_then(|c| c.as_str())
        .ok_or("Missing toolchain.channel")?;
    if channel.split('.').count() != 3 || !channel.split('.').all(|n| n.parse::<u32>().is_ok()) {
        return Err("Pin a Rust release such as 1.96.0".into());
    }
    let cache = crate::cache::root()?
        .ok_or("Set AVENGER_CACHE_DIR")?
        .join("wasm");
    fs::create_dir_all(&cache)?;
    let cache = cache.canonicalize()?;
    if cache.starts_with(&root) {
        return Err("Use an Avenger cache outside the watched project".into());
    }
    let target = cache.join(format!(
        "{:x}",
        Sha256::digest(manifest.as_os_str().as_encoded_bytes())
    ));
    let mut cargo = Command::new("rustup");
    cargo
        .current_dir(dir)
        .args([
            "run",
            channel,
            "cargo",
            "build",
            "--release",
            "--locked",
            "--lib",
            "--target",
            "wasm32-unknown-unknown",
            "--message-format=json-render-diagnostics",
            "--manifest-path",
        ])
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .env_remove("CARGO_BUILD_BUILD_DIR")
        .env_remove("RUSTUP_TOOLCHAIN");
    if offline {
        cargo.arg("--offline");
    }
    let result = cargo.stderr(std::process::Stdio::inherit()).output()?;
    if !result.status.success() {
        return Err("Wasm build failed. Install the pinned toolchain and wasm32-unknown-unknown target and check Cargo.lock".into());
    }
    let mut binaries = Vec::new();
    for line in result
        .stdout
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
    {
        let msg: serde_json::Value = serde_json::from_slice(line)?;
        if msg["reason"] == "compiler-artifact"
            && msg["manifest_path"].as_str().map(Path::new) == Some(&manifest)
            && msg["target"]["crate_types"]
                .as_array()
                .is_some_and(|types| types.iter().any(|ty| ty == "cdylib"))
        {
            for file in msg["filenames"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str())
                .filter(|f| f.ends_with(".wasm"))
            {
                binaries.push(PathBuf::from(file))
            }
        }
    }
    let [binary] = binaries.as_slice() else {
        return Err("Expected one cdylib Wasm artifact".into());
    };
    let module = inspect(binary)?;
    let analysis =
        Analysis::with_staged_wasm(&files, Some((&config.output, module.bytes().to_vec()))).await?;
    let project = analysis.project();
    for path in project.files() {
        let Some(doc) = project.document(path) else {
            continue;
        };
        let parsed = if files.modules().iter().any(|m| m.path == path) {
            avenger_sql_syntax::parse_module(doc.text())
        } else {
            avenger_sql_syntax::parse(doc.text())
        };
        for file in parsed.syntax().descendants().filter_map(WasmFile::cast) {
            if file.literal().and_then(|l| l.string_value()).as_deref() != Some(&config.output) {
                continue;
            }
            let decl = file
                .syntax()
                .ancestors()
                .find_map(CreateFunctionStmt::cast)
                .ok_or("Invalid Wasm declaration")?;
            if let Some(d) = project.diagnostics(path).iter().find(|d| {
                d.severity == avenger_sql_language::Severity::Error
                    && decl.syntax().text_range().contains(d.range.start())
            }) {
                return Err(format!("{path}: {}", d.message).into());
            }
        }
    }
    if inspect(&output).is_ok_and(|old| old.digest() == module.digest()) {
        println!("Unchanged {}", config.output);
        return Ok(());
    }
    let parent = output.parent().ok_or("Expected a project directory")?;
    fs::create_dir_all(parent)?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    stage.write_all(module.bytes())?;
    stage.as_file().sync_all()?;
    stage.persist(local(&config.output)?)?;
    println!("Updated {}", config.output);
    Ok(())
}
