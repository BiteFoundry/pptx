use bitefoundry_runtime::cli::{run_with_adaptive_runtime, JsonErrorEnvelope};
use clap::CommandFactory;
use pptx_cli::cli::{self, Cli};
use std::process::ExitCode;
fn main() -> ExitCode {
    let matches = Cli::command().get_matches();
    let json = matches.get_flag("json");
    let multi = matches.subcommand_name() == Some("serve");
    match run_with_adaptive_runtime(multi, move || cli::run(matches)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if json {
                println!(
                    "{}",
                    JsonErrorEnvelope::from_anyhow("command_error", &e).to_json_string()
                )
            } else {
                eprintln!("{e:#}")
            }
            ExitCode::FAILURE
        }
    }
}
