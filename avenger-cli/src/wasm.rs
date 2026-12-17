mod init;
#[cfg(feature = "component-publisher")]
pub(crate) mod transpile;
use std::{path::PathBuf, process::ExitCode};
#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Write a standalone component project.
    Init {
        #[arg(long, value_enum)]
        language: init::Language,
        directory: PathBuf,
    },
    /// Print the component digest and exported function signatures as JSON.
    Check { path: PathBuf },
}
pub(crate) fn run(action: Action) -> ExitCode {
    let path = match action {
        Action::Check { path } => path,
        Action::Init {
            language,
            directory,
        } => {
            return match init::create(&directory, language) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("{}: {e}", directory.display());
                    ExitCode::FAILURE
                }
            }
        }
    };
    let result = (|| -> anyhow::Result<String> {
        anyhow::ensure!(
            std::fs::metadata(&path)?.is_file(),
            "Expected a regular component file"
        );
        let component = avenger_sql_wasm_functions_interface::inspect(std::fs::read(&path)?)?;
        Ok(serde_json::to_string_pretty(component.interface())?)
    })();
    match result {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}: {e:#}", path.display());
            ExitCode::FAILURE
        }
    }
}
