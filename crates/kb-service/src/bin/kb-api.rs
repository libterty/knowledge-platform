//! The HTTP API. Connects with `KB_API_DATABASE_URL` (the `kb_api` role) and listens on
//! `KB_API_LISTEN` (default `127.0.0.1:8080`; put a TLS-terminating reverse proxy in front of it).
//! `KB_QUERY_MAX_MS` caps how long a query may run (default 5000).

use kb_service::config::{ApiSettings, DatabaseUrl};
use kb_service::http::{AppState, router};
use sqlx::postgres::PgPoolOptions;
use std::process::ExitCode;

const MAX_CONNECTIONS: u32 = 10;

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let url = DatabaseUrl::api_from_env()?;
    let settings = ApiSettings::from_env()?;
    // The driver's message can repeat parts of the connection string, so it is not printed.
    let pool = PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .connect(url.expose())
        .await
        .map_err(|_| "could not connect to the database")?;
    let listener = tokio::net::TcpListener::bind(settings.listen)
        .await
        .map_err(|_| "could not listen on KB_API_LISTEN")?;
    tracing::info!(listen = %settings.listen, "kb-api is listening");
    let state = AppState {
        pool: pool.clone(),
        query_max_ms: settings.query_max_ms,
    };
    axum::serve(listener, router(state))
        .with_graceful_shutdown(kb_service::shutdown::requested())
        .await
        .map_err(|_| "the server stopped with an error")?;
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
            eprintln!("kb-api failed: {error}");
            ExitCode::FAILURE
        }
    }
}
