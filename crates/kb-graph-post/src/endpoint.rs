//! Where to post. The URL is the service's base URL; `/v1/ingest` and `/v1/checkpoint` are appended.
//!
//! The token goes in a header of every request, so the URL decides who can read it: `https`
//! always, and plain `http` only to a loopback address written as an IP literal (a name such as
//! `localhost` is resolved by something else, so it proves nothing). No credentials in the URL,
//! no query: either would end up in an error message or a log.

use std::net::IpAddr;

use ureq::http::Uri;

use crate::error::Error;

const INGEST_PATH: &str = "/v1/ingest";
const CHECKPOINT_PATH: &str = "/v1/checkpoint";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    url: String,
    checkpoint_url: String,
    https: bool,
}

impl Endpoint {
    /// # Errors
    /// The URL is not `https`, or `http` to a loopback IP address, or it has credentials, a query
    /// or a fragment. The message never repeats the URL.
    pub fn parse(base: &str) -> Result<Self, Error> {
        let err = |why: &str| Error::new("--url", why);
        if base.contains('#') {
            return Err(err("must not have a fragment"));
        }
        let uri: Uri = base
            .parse()
            .map_err(|_| err("is not a valid URL (give https://host[:port][/prefix])"))?;
        let authority = uri.authority().ok_or_else(|| err("needs a host"))?;
        if authority.as_str().contains('@') {
            return Err(err(
                "must not contain credentials; use --token-file or --token-env",
            ));
        }
        if uri.query().is_some() {
            return Err(err("must not have a query"));
        }
        let https = match uri.scheme_str() {
            Some("https") => true,
            Some("http") if is_loopback_ip(authority.host()) => false,
            Some("http") => {
                return Err(err(
                    "http is only allowed for a loopback IP address (127.0.0.0/8 or [::1]); use https",
                ));
            }
            _ => return Err(err("must start with https://")),
        };
        let prefix = uri.path().trim_end_matches('/');
        let scheme = if https { "https" } else { "http" };
        Ok(Self {
            url: format!("{scheme}://{authority}{prefix}{INGEST_PATH}"),
            checkpoint_url: format!("{scheme}://{authority}{prefix}{CHECKPOINT_PATH}"),
            https,
        })
    }

    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub fn checkpoint_url(&self) -> &str {
        &self.checkpoint_url
    }

    #[must_use]
    pub fn is_https(&self) -> bool {
        self.https
    }
}

fn is_loopback_ip(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_and_loopback_http_are_accepted_and_get_the_ingest_path() {
        for (base, url) in [
            (
                "https://kb.example.invalid",
                "https://kb.example.invalid/v1/ingest",
            ),
            (
                "https://kb.example.invalid:8443/kb/",
                "https://kb.example.invalid:8443/kb/v1/ingest",
            ),
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080/v1/ingest"),
            ("http://127.9.9.9", "http://127.9.9.9/v1/ingest"),
            ("http://[::1]:3000/", "http://[::1]:3000/v1/ingest"),
        ] {
            assert_eq!(Endpoint::parse(base).expect(base).url(), url, "{base}");
        }
    }

    #[test]
    fn the_checkpoint_url_has_the_same_base_and_prefix_as_the_ingest_url() {
        for (base, url) in [
            (
                "https://kb.example.invalid:8443/kb/",
                "https://kb.example.invalid:8443/kb/v1/checkpoint",
            ),
            (
                "http://127.0.0.1:8080",
                "http://127.0.0.1:8080/v1/checkpoint",
            ),
        ] {
            assert_eq!(
                Endpoint::parse(base).expect(base).checkpoint_url(),
                url,
                "{base}"
            );
        }
    }

    #[test]
    fn anything_else_is_refused_and_the_message_does_not_repeat_the_url() {
        for base in [
            "http://kb.example.invalid",
            "http://localhost:8080",
            "http://10.0.0.5",
            "http://127.0.0.1.example.invalid",
            "ftp://127.0.0.1",
            "kb.example.invalid",
            "",
            "https://user:secret@kb.example.invalid",
            "https://kb.example.invalid?token=secret",
            "https://kb.example.invalid/#secret",
            "https://",
        ] {
            let err = Endpoint::parse(base).expect_err(base).to_string();
            assert!(!err.contains("secret"), "{base}: {err}");
        }
    }
}
