//! The outbox worker. Connects with `KB_WORKER_DATABASE_URL` (the `kb_worker` role).

use kb_service::config::DatabaseUrl;
use sqlx::postgres::PgPoolOptions;
use std::process::ExitCode;

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let url = DatabaseUrl::worker_from_env()?;
    // The driver's message can repeat parts of the connection string, so it is not printed.
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(url.expose())
        .await
        .map_err(|_| "could not connect to the database")?;
    tracing::info!("kb-worker is running");
    kb_service::worker::run(&pool, kb_service::shutdown::requested()).await;
    pool.close().await;
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kb-worker failed: {error}");
            ExitCode::FAILURE
        }
    }
}
