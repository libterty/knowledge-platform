//! Applies the database migrations. Connects with `KB_OWNER_DATABASE_URL` (the `kb_owner` role).

use kb_service::config::DatabaseUrl;
use sqlx::postgres::PgPoolOptions;
use std::process::ExitCode;

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let url = DatabaseUrl::owner_from_env()?;
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect(url.expose())
        .await?;
    kb_service::db::migrate(&pool).await?;
    pool.close().await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => {
            println!("migrations are up to date");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("kb-migrate failed: {error}");
            ExitCode::FAILURE
        }
    }
}
