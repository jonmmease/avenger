#[cfg(feature = "component-publisher")]
pub(crate) mod translate;
use std::{path::PathBuf, process::ExitCode};
#[derive(clap::Subcommand)]
pub(crate) enum Action {
    /// Print the component digest and exported function signatures as JSON.
    Check { path: PathBuf },
}
pub(crate) fn run(action: Action) -> ExitCode {
    let Action::Check { path } = action;
    let result = (|| -> anyhow::Result<String> {
        anyhow::ensure!(
            std::fs::metadata(&path)?.is_file(),
            "Expected a regular component file"
        );
        let component = avenger_wasm_component::inspect(std::fs::read(&path)?)?;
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
