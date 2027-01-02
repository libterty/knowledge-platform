//! Operator commands for a restore (decision C10; design-docs/operations.md "Backup and restore").
//! Connects with `KB_OWNER_DATABASE_URL` (the `kb_owner` role).
//!
//! - `kb-restore export <file>`: on the live database, writes the revocation ledger to a new file
//!   (mode 0600; an existing file is never overwritten). Keep the file outside the data backups.
//! - `kb-restore quarantine`: on a restored database, before `kb-api` starts: `kb-api` refuses
//!   every request until the ledger is replayed.
//! - `kb-restore replay <file> [--confirm-current] [--sources-rechecked] [--reserve-generations <n>]`:
//!   on a quarantined database, replays the ledger rows it has not seen and lifts the quarantine
//!   when nothing is missing. `--confirm-current` states that the file was exported after every
//!   ledger writer of the live service (revocations and ingestion with deletes) was stopped and
//!   drained. `--sources-rechecked` states that each binding's permissions were rechecked against
//!   its live source (#153). Without both it never lifts. At release it fences every `building`
//!   or `ready` snapshot and reserves `n` generation numbers per repository (default 10000).
//! - `kb-restore status`: prints whether the database is quarantined.
//!
//! The file holds the reasons of revocations, text a person wrote: treat it like a backup.

use kb_service::config::DatabaseUrl;
use kb_service::restore::{
    LedgerExport, ReplayOptions, export_ledger, is_quarantined, quarantine, replay,
};
use sqlx::postgres::{PgPool, PgPoolOptions};
use std::process::ExitCode;

const USAGE: &str = "usage: kb-restore export <file> | quarantine | status | replay <file> [--confirm-current] [--sources-rechecked] [--reserve-generations <n>]";
/// Generation numbers reserved per repository at release unless the operator says otherwise:
/// more than the rebuilds the live service can have accepted since a backup (operations.md).
const DEFAULT_RESERVED_GENERATIONS: u32 = 10_000;

async fn connect() -> Result<PgPool, Box<dyn std::error::Error>> {
    let url = DatabaseUrl::owner_from_env()?;
    Ok(PgPoolOptions::new()
        // Two: `replay` keeps one connection for its lock and revokes on another.
        .max_connections(2)
        .connect(url.expose())
        .await
        .map_err(|_| "could not connect to the database")?)
}

/// `replay <file>` with its flags: `--confirm-current`, `--sources-rechecked` and
/// `--reserve-generations <n>` (default 10000).
fn replay_options(flags: &[String]) -> Result<ReplayOptions, Box<dyn std::error::Error>> {
    let mut options = ReplayOptions {
        confirm_current: false,
        sources_rechecked: false,
        reserve_generations: DEFAULT_RESERVED_GENERATIONS,
    };
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--confirm-current" => options.confirm_current = true,
            "--sources-rechecked" => options.sources_rechecked = true,
            "--reserve-generations" => {
                options.reserve_generations =
                    flags.next().and_then(|n| n.parse().ok()).ok_or(USAGE)?;
            }
            _ => return Err(USAGE.into()),
        }
    }
    Ok(options)
}

async fn replay_file(file: &str, flags: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    let options = replay_options(flags)?;
    let text = std::fs::read_to_string(file).map_err(|_| "could not read the file")?;
    let export = LedgerExport::from_json(&text)?;
    let report = replay(&connect().await?, &export, options).await?;
    println!("replayed {} revocations", report.replayed);
    for blocker in &report.blockers {
        println!("blocked: {blocker}");
    }
    println!(
        "{}",
        if report.released {
            "quarantine lifted"
        } else {
            "still quarantined"
        }
    );
    Ok(report.released)
}

async fn run(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    match args {
        [command, file] if command == "export" => {
            let pool = connect().await?;
            let export = export_ledger(&pool).await?;
            export.write_new(std::path::Path::new(file))?;
            println!(
                "exported {} revocations of {} repositories",
                export.revocations.len(),
                export.repositories.len()
            );
            Ok(true)
        }
        [command] if command == "quarantine" => {
            quarantine(&connect().await?).await?;
            println!(
                "quarantined: kb-api refuses every request until `kb-restore replay` lifts it"
            );
            Ok(true)
        }
        [command] if command == "status" => {
            let quarantined = is_quarantined(&connect().await?).await?;
            println!("{}", if quarantined { "quarantined" } else { "open" });
            Ok(true)
        }
        [command, file, rest @ ..] if command == "replay" => replay_file(file, rest).await,
        _ => Err(USAGE.into()),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args).await {
        Ok(true) => ExitCode::SUCCESS,
        // A replay that leaves the database quarantined is not a success: scripts must see it.
        Ok(false) => ExitCode::from(2),
        Err(error) => {
            eprintln!("kb-restore failed: {error}");
            ExitCode::FAILURE
        }
    }
}
