//! One HTTP client for `POST /v1/ingest`, on ureq with rustls (ring) and the webpki roots.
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

use kb_contract::schema_tag::decode;
use kb_contract::{ErrorCode, ErrorResponse, IngestResponse};
use ureq::tls::TlsConfig;

use crate::endpoint::Endpoint;
use crate::error::Error;
use crate::token::Token;

/// The service's answers are small: a line per item, at most 100 items.
const MAX_ANSWER_BYTES: u64 = 1024 * 1024;

/// What the service said to one batch.
#[derive(Debug)]
pub enum Reply {
    /// `200`: a result per item.
    Accepted(IngestResponse),
    /// Anything else. A batch is atomic, so none of its items were written.
    Refused {
        status: u16,
        code: Option<ErrorCode>,
        item: Option<u32>,
    },
}

pub struct Client {
    agent: ureq::Agent,
    url: String,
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
            url: endpoint.url().to_owned(),
            authorization: token.header_value(),
        })
    }

    /// Posts one batch file as it is.
    ///
    /// # Errors
    /// The request did not complete (connection, TLS, time limit), or the answer is not what
    /// `/v1/ingest` returns. The batch may or may not have been applied; posting it again is safe.
    pub fn post(&self, body: &[u8]) -> Result<Reply, Error> {
        let fail = |why: &dyn std::fmt::Display| Error::new(&self.url, why);
        let mut response = self
            .agent
            .post(&self.url)
            .header("Authorization", &self.authorization)
            .header("Content-Type", "application/json")
            .send(body)
            .map_err(|err| fail(&err))?;
        let status = response.status().as_u16();
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER_BYTES)
            .read_to_vec()
            .map_err(|err| fail(&err))?;
        let value: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
        if status == 200 {
            let answer = value
                .and_then(|v| decode::<IngestResponse>(&v).ok())
                .ok_or_else(|| {
                    fail(&"answered 200 with something that is not ingest-response/v1")
                })?;
            return Ok(Reply::Accepted(answer));
        }
        let error = value.and_then(|v| decode::<ErrorResponse>(&v).ok());
        Ok(Reply::Refused {
            status,
            code: error.as_ref().map(|e| e.error.code),
            item: error.and_then(|e| e.error.item),
        })
    }
}
