use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::{Parser, Subcommand};

mod table;

/// Free AI model allowance catalog.
#[derive(Parser)]
#[command(name = "caif", version)]
struct Cli {
    /// Path to free-allowance catalog (`farm.toml`).
    #[arg(long, global = true, default_value = "farm.toml")]
    farm: PathBuf,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List free AI model allowances from `farm.toml`.
    Farm {
        /// Filter to entries supporting this kind tag.
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

fn run_cli(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Cmd::Farm { kind, json } => {
            let entries = caif::load(&cli.farm)?;
            let filtered = caif::filter_by_kind(&entries, kind.as_deref());
            if json {
                println!("{}", serde_json::to_string_pretty(&filtered)?);
                return Ok(ExitCode::SUCCESS);
            }
            let rows: Vec<Vec<String>> = filtered
                .iter()
                .map(|a| {
                    vec![
                        a.vendor.clone(),
                        a.kinds.join(","),
                        a.renewal.clone(),
                        a.claim.clone(),
                        a.trains_on_prompts.clone(),
                        a.what.clone(),
                        a.limits.clone(),
                    ]
                })
                .collect();
            print!(
                "{}",
                table::render(
                    &["vendor", "kinds", "renewal", "claim", "trains", "what", "limits"],
                    &rows
                )
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    match run_cli(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("caif: {e:#}");
            ExitCode::from(2)
        }
    }
}
