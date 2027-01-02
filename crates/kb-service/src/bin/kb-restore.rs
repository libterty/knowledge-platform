//! Operator commands for a restore (decision C10; design-docs/operations.md "Backup and restore").
//! Connects with `KB_OWNER_DATABASE_URL` (the `kb_owner` role).
//!
//! - `kb-restore export <file>`: on the live database, writes the revocation ledger to a new file
//!   (mode 0600; an existing file is never overwritten). Keep the file outside the data backups.
//! - `kb-restore quarantine`: on a restored database, before `kb-api` starts: `kb-api` refuses
//!   every request until the ledger is replayed.
//! - `kb-restore replay <file> [--confirm-current]`: replays the revocations the restored
//!   database has not seen, and lifts the quarantine when nothing is missing. `--confirm-current`
//!   states that the file was exported after the live service stopped taking revocations.
//! - `kb-restore status`: prints whether the database is quarantined.
//!
//! The file holds the reasons of revocations, text a person wrote: treat it like a backup.

use kb_service::config::DatabaseUrl;
use kb_service::restore::{LedgerExport, export_ledger, is_quarantined, quarantine, replay};
use sqlx::postgres::{PgPool, PgPoolOptions};
use std::io::Write;
use std::process::ExitCode;

const USAGE: &str =
    "usage: kb-restore export <file> | quarantine | replay <file> [--confirm-current] | status";

async fn connect() -> Result<PgPool, Box<dyn std::error::Error>> {
    let url = DatabaseUrl::owner_from_env()?;
    Ok(PgPoolOptions::new()
        .max_connections(1)
        .connect(url.expose())
        .await
        .map_err(|_| "could not connect to the database")?)
}

fn write_new_file(path: &str, text: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

async fn replay_file(file: &str, flags: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    let confirm = match flags {
        [] => false,
        [flag] if flag == "--confirm-current" => true,
        _ => return Err(USAGE.into()),
    };
    let text = std::fs::read_to_string(file).map_err(|_| "could not read the file")?;
    let export = LedgerExport::from_json(&text)?;
    let report = replay(&connect().await?, &export, confirm).await?;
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
            write_new_file(file, &export.to_json()?)
                .map_err(|_| "could not create the file (it must not exist yet)")?;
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
