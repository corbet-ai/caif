#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};

mod colab;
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
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Report stale, expiring, expired, and off-list entries.
        #[arg(long)]
        check_fresh: bool,
        /// Maximum age in days before an entry is considered stale.
        #[arg(long, default_value_t = 90)]
        max_age_days: u32,
    },
    /// Run one bounded job on a Colab GPU (needs a person's explicit go
    /// for this very run), or look at usage and sessions.
    Colab {
        #[command(subcommand)]
        command: ColabCmd,
    },
}

#[derive(Subcommand)]
enum ColabCmd {
    /// Run one job folder on a requested GPU, fetch its output, and
    /// always release the GPU. Nothing is booked without --go.
    Run {
        /// The person's own words for this very run. One go counts for
        /// one run only and is never accepted a second time.
        #[arg(long, required = true)]
        go: String,
        /// GPU kind to request (T4, L4, A100, G4, H100).
        #[arg(long, default_value = "T4")]
        gpu: String,
        /// Hard limit for the whole round in minutes (required, max 720).
        /// Releasing the GPU comes on top of this limit.
        #[arg(long = "max-minutes", required = true)]
        max_minutes: f64,
        /// Shorten the limit so the usage rate shown cannot use more
        /// units than this.
        #[arg(long = "max-units")]
        max_units: Option<f64>,
        /// Result folder, reused to continue an earlier output.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Copy a file into the job folder as SRC:DEST (DEST optional).
        #[arg(long = "with", value_name = "SRC:DEST")]
        with: Vec<String>,
        /// Folder containing job.py.
        job: PathBuf,
    },
    /// Print the compute-unit balance. Changes nothing else.
    Usage,
    /// List sessions on the account.
    Sessions,
    /// Stop a session by name or endpoint, and verify it is gone.
    Stop {
        /// Session name or endpoint.
        name: String,
    },
    /// Sign in (forwards to the tool's usage command, which starts the
    /// sign-in flow and then prints the balance).
    Login,
    /// Remove the sign-in token.
    Logout,
}

fn run_cli(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Cmd::Farm {
            kind,
            json,
            check_fresh,
            max_age_days,
        } => {
            if check_fresh && kind.is_some() {
                bail!("--kind cannot be combined with --check-fresh");
            }
            let entries = caif::load(&cli.farm)?;
            if check_fresh {
                let today = resolve_today()?;
                let report = caif::freshness(&entries, &today, max_age_days);
                let flagged = !report.expired.is_empty()
                    || !report.expiring.is_empty()
                    || !report.stale.is_empty()
                    || !report.off_list.is_empty();
                if json {
                    let out = serde_json::json!({
                        "expired": report.expired,
                        "expiring": report.expiring,
                        "stale": report.stale,
                        "off_list": report.off_list,
                    });
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    print!("{}", render_freshness_report(&report));
                }
                return Ok(if flagged { ExitCode::from(1) } else { ExitCode::SUCCESS });
            }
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
        Cmd::Colab { command } => {
            let code = match command {
                ColabCmd::Run {
                    go,
                    gpu,
                    max_minutes,
                    max_units,
                    out,
                    with,
                    job,
                } => colab::run(colab::RunArgs {
                    go,
                    gpu,
                    max_minutes,
                    max_units,
                    out,
                    with,
                    job,
                }),
                ColabCmd::Usage => colab::usage(),
                ColabCmd::Sessions => colab::sessions_cmd(),
                ColabCmd::Stop { name } => colab::stop(&name),
                ColabCmd::Login => colab::login(),
                ColabCmd::Logout => colab::logout(),
            };
            return Ok(ExitCode::from((code & 0xff) as u8));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn resolve_today() -> Result<String> {
    if let Ok(v) = std::env::var("CAIF_TODAY") {
        if caif::parse_iso_days(&v).is_none() {
            bail!("invalid CAIF_TODAY value {v:?}: expected ISO YYYY-MM-DD date");
        }
        return Ok(v);
    }
    Ok(system_today_utc())
}

fn system_today_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    civil_from_days(secs / 86_400)
}

/// Convert days since Unix epoch (1970-01-01) to an ISO `YYYY-MM-DD` string.
fn civil_from_days(days_since_epoch: i64) -> String {
    // Howard Hinnant civil_from_days algorithm (public domain).
    let z = days_since_epoch + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}")
}

fn render_freshness_report(report: &caif::Freshness) -> String {
    let mut out = String::new();
    render_bucket(&mut out, "expired", &report.expired, |a| {
        format!("expires={}", a.expires)
    });
    render_bucket(&mut out, "expiring", &report.expiring, |a| {
        format!("expires={}", a.expires)
    });
    render_bucket(&mut out, "stale", &report.stale, |a| format!("read_on={}", a.read_on));
    render_bucket(&mut out, "off-list", &report.off_list, |a| {
        let host = caif::source_host(&a.source_url).unwrap_or_else(|| "<none>".to_string());
        format!("host={host}")
    });
    out
}

fn render_bucket<F>(out: &mut String, name: &str, items: &[caif::Allowance], reason: F)
where
    F: Fn(&caif::Allowance) -> String,
{
    out.push_str(&format!("{name}: {}\n", items.len()));
    for a in items {
        out.push_str(&format!("{} — {} — {}\n", a.vendor, a.what, reason(a)));
    }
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
