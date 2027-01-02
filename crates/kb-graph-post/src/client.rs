//! One HTTP client for `POST /v1/ingest` and `POST /v1/checkpoint`, on ureq with rustls (ring) and the webpki roots.
//!
//! Choices that matter for a client that holds a token:
//! - No redirects. A 3xx would send the token to whatever host it names; it is an error here.
//! - HTTP status is data, not an error, so the service's `error/v1` answer can be shown.
//! - A proxy from the environment is used for https only. Plain http is loopback, and a proxy
//!   would read the token there.
//! - Certificates are verified against the bundled webpki roots, and there is no switch to turn
//!   that off.
//! - The answer is read up to a limit, so a wrong server cannot fill memory.

use std::sync::Arc;
use std::time::Duration;

use kb_contract::schema_tag::{Tag, decode};
use kb_contract::{
    CheckpointRequest, CheckpointResponse, ErrorCode, ErrorResponse, IngestResponse,
};
use ureq::tls::TlsConfig;

use crate::endpoint::Endpoint;
use crate::error::Error;
use crate::token::Token;

/// The service's answers are small: a line per item, at most 100 items.
const MAX_ANSWER_BYTES: u64 = 1024 * 1024;

/// What the service said to a request. `T` is what a `200` carries.
#[derive(Debug)]
pub enum Reply<T> {
    /// `200` with a valid answer.
    Accepted(T),
    /// Anything else. Only when `code` is set did the service itself answer with `error/v1`, and
    /// then nothing of the request was written (a batch is written entirely or not at all).
    /// Without it the answer may come from a proxy, or the body could not be read, and the batch
    /// may or may not have been applied.
    Refused {
        status: u16,
        code: Option<ErrorCode>,
        item: Option<u32>,
        /// Why the body could not be read, when that is why there is no `code`.
        read_error: Option<String>,
    },
}

pub struct Client {
    agent: ureq::Agent,
    ingest_url: String,
    checkpoint_url: String,
    authorization: String,
}

impl Client {
    /// # Errors
    /// The TLS configuration cannot be built.
    pub fn new(endpoint: &Endpoint, token: &Token, timeout: Duration) -> Result<Self, Error> {
        // rustls deprecates the ring provider because it has no post-quantum key exchange. The
        // handshake is classical (X25519, P-256) with TLS 1.2 and 1.3 and certificate checks
        // intact. The alternative, aws-lc-rs, adds a C build that needs cmake, for a CLI that
        // posts to a service the operator runs. Revisit when that changes.
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let tls = TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let mut config = ureq::Agent::config_builder()
            .tls_config(tls)
            .https_only(endpoint.is_https())
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(timeout));
        if !endpoint.is_https() {
            config = config.proxy(None);
        }
        Ok(Self {
            agent: config.build().into(),
            ingest_url: endpoint.url().to_owned(),
            checkpoint_url: endpoint.checkpoint_url().to_owned(),
            authorization: token.header_value(),
        })
    }

    /// Posts one batch (a file's JSON with its checkpoint).
    ///
    /// # Errors
    /// The request did not complete (connection, TLS, time limit), or the answer is not what
    /// `/v1/ingest` returns. The batch may or may not have been applied; posting it again is safe.
    pub fn post(&self, body: &[u8]) -> Result<Reply<IngestResponse>, Error> {
        self.exchange(&self.ingest_url, body, "ingest-response/v1", |v| {
            decode::<IngestResponse>(v).ok()
        })
    }

    /// Reads the cursor of the token's binding.
    ///
    /// # Errors
    /// The request did not complete, or the answer is not `checkpoint-response/v1`.
    pub fn checkpoint(&self) -> Result<Reply<CheckpointResponse>, Error> {
        let body = serde_json::to_vec(&CheckpointRequest {
            schema: Tag::default(),
        })
        .map_err(|err| Error::new(&self.checkpoint_url, err))?;
        self.exchange(&self.checkpoint_url, &body, "checkpoint-response/v1", |v| {
            decode::<CheckpointResponse>(v).ok()
        })
    }

    fn exchange<T>(
        &self,
        url: &str,
        body: &[u8],
        schema: &str,
        parse: impl FnOnce(&serde_json::Value) -> Option<T>,
    ) -> Result<Reply<T>, Error> {
        let fail = |why: &dyn std::fmt::Display| Error::new(url, why);
        let mut response = self
            .agent
            .post(url)
            .header("Authorization", &self.authorization)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(|err| fail(&err))?;
        let status = response.status().as_u16();
        let read = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER_BYTES)
            .read_to_vec();
        let bytes = match read {
            Ok(bytes) => bytes,
            // Keep the status: it says more than the read error alone.
            Err(err) if status != 200 => {
                return Ok(Reply::Refused {
                    status,
                    code: None,
                    item: None,
                    read_error: Some(err.to_string()),
                });
            }
            Err(err) => return Err(fail(&err)),
        };
        let value: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
        if status == 200 {
            let answer = value.and_then(|v| parse(&v)).ok_or_else(|| {
                fail(&format!("answered 200 with something that is not {schema}"))
            })?;
            return Ok(Reply::Accepted(answer));
        }
        let error = value.and_then(|v| decode::<ErrorResponse>(&v).ok());
        Ok(Reply::Refused {
            status,
            code: error.as_ref().map(|e| e.error.code),
            item: error.and_then(|e| e.error.item),
            read_error: None,
        })
    }
}
