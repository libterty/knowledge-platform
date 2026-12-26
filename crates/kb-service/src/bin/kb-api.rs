//! The HTTP API. Connects with `KB_API_DATABASE_URL` (the `kb_api` role) and listens on
//! `KB_API_LISTEN` (default `127.0.0.1:8080`; put a TLS-terminating reverse proxy in front of it).
//! `KB_QUERY_MAX_MS` is the longest a query may run, in milliseconds (default 5000): it caps
//! `deadline_ms` and is the deadline of a query that names none. The database enforces it with
//! `statement_timeout`, and a query that runs out of time is answered with an empty result and the
//! gap `deadline_exceeded`.
//!
//! Run it behind a reverse proxy. The service reads a request body for at most 10 seconds, but it
//! sets no timeout on reading headers and no limit on connections or on requests per client, and
//! it does not terminate TLS. The proxy MUST terminate TLS, enforce a header read timeout, cap
//! connections and rate-limit per client. That is why it listens on loopback by default.

use kb_service::config::{ApiSettings, DatabaseUrl};
use kb_service::http::{AppState, router};
use sqlx::postgres::PgPoolOptions;
use std::process::ExitCode;
use std::time::Duration;

const MAX_CONNECTIONS: u32 = 10;
/// How long a request waits for a free connection. It is as long as the default query deadline, so
/// a burst of queries that all run to their deadline still clears; past it the request fails fast
/// instead of waiting the driver's default 30 seconds.
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);
/// A backstop on every statement of every connection, ingest included. The per-query limit
/// (`KB_QUERY_MAX_MS`) is set for each query on top of it and is the one that normally fires.
const STATEMENT_BACKSTOP_MS: u64 = 30_000;

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let url = DatabaseUrl::api_from_env()?;
    let settings = ApiSettings::from_env()?;
    // The driver's message can repeat parts of the connection string, so it is not printed.
    let backstop = STATEMENT_BACKSTOP_MS.max(settings.query_max_ms).to_string();
    let pool = PgPoolOptions::new()
        .max_connections(MAX_CONNECTIONS)
        .acquire_timeout(ACQUIRE_TIMEOUT)
        .after_connect(move |conn, _| {
            let backstop = backstop.clone();
            Box::pin(async move {
                sqlx::query("SELECT set_config('statement_timeout', $1, false)")
                    .bind(backstop)
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url.expose())
        .await
        .map_err(|_| "could not connect to the database")?;
    let listener = tokio::net::TcpListener::bind(settings.listen)
        .await
        .map_err(|_| "could not listen on KB_API_LISTEN")?;
    tracing::info!(listen = %settings.listen, "kb-api is listening");
    let state = AppState::new(pool.clone(), settings.query_max_ms);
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
