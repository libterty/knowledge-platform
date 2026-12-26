//! Database settings, read from the environment.
//!
//! There is one URL per database identity. A missing or empty value is an error: the service never
//! falls back to a default connection. `Debug` never prints a URL.

use std::fmt;
use std::net::SocketAddr;

const OWNER_VAR: &str = "KB_OWNER_DATABASE_URL";
const API_VAR: &str = "KB_API_DATABASE_URL";
const WORKER_VAR: &str = "KB_WORKER_DATABASE_URL";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// The named environment variable is not set, or is empty.
    Missing(&'static str),
    /// The named environment variable holds a value that is not usable. The value is not repeated.
    Invalid(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "environment variable {name} is not set"),
            Self::Invalid(name) => write!(f, "environment variable {name} has an unusable value"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// A connection string. It may carry a password, so `Debug` hides it.
#[derive(Clone)]
pub struct DatabaseUrl(String);

impl DatabaseUrl {
    /// # Errors
    /// [`ConfigError::Missing`] when `lookup` has no value, or an empty one, for `name`.
    pub fn from_lookup(
        name: &'static str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        lookup(name)
            .filter(|value| !value.is_empty())
            .map(Self)
            .ok_or(ConfigError::Missing(name))
    }

    /// The raw connection string. Pass it to the driver; do not log it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DatabaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DatabaseUrl(<redacted>)")
    }
}

/// The three database identities: `kb_owner` migrates, `kb_api` serves, `kb_worker` processes.
#[derive(Debug, Clone)]
pub struct Config {
    pub owner: DatabaseUrl,
    pub api: DatabaseUrl,
    pub worker: DatabaseUrl,
}

impl Config {
    /// # Errors
    /// [`ConfigError::Missing`] for the first of the three variables that is not set.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        Ok(Self {
            owner: DatabaseUrl::from_lookup(OWNER_VAR, &lookup)?,
            api: DatabaseUrl::from_lookup(API_VAR, &lookup)?,
            worker: DatabaseUrl::from_lookup(WORKER_VAR, &lookup)?,
        })
    }

    /// # Errors
    /// [`ConfigError::Missing`] for the first of the three variables that is not set.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }
}

impl DatabaseUrl {
    /// `KB_OWNER_DATABASE_URL` alone, for `kb-migrate`, which has no use for the other two.
    ///
    /// # Errors
    /// [`ConfigError::Missing`] when the variable is not set.
    pub fn owner_from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(OWNER_VAR, |name| std::env::var(name).ok())
    }
}

impl DatabaseUrl {
    /// `KB_API_DATABASE_URL` alone, for `kb-api`.
    ///
    /// # Errors
    /// [`ConfigError::Missing`] when the variable is not set.
    pub fn api_from_env() -> Result<Self, ConfigError> {
        Self::api_from_lookup(|name| std::env::var(name).ok())
    }

    /// `KB_WORKER_DATABASE_URL` alone, for `kb-worker`.
    ///
    /// # Errors
    /// [`ConfigError::Missing`] when the variable is not set.
    pub fn worker_from_env() -> Result<Self, ConfigError> {
        Self::worker_from_lookup(|name| std::env::var(name).ok())
    }

    /// # Errors
    /// [`ConfigError::Missing`] when `lookup` has no value for `KB_API_DATABASE_URL`.
    pub fn api_from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        Self::from_lookup(API_VAR, lookup)
    }

    /// # Errors
    /// [`ConfigError::Missing`] when `lookup` has no value for `KB_WORKER_DATABASE_URL`.
    pub fn worker_from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        Self::from_lookup(WORKER_VAR, lookup)
    }
}

const LISTEN_VAR: &str = "KB_API_LISTEN";
const QUERY_MAX_VAR: &str = "KB_QUERY_MAX_MS";
const DEFAULT_LISTEN: &str = "127.0.0.1:8080";
const DEFAULT_QUERY_MAX_MS: u64 = 5000;

/// What `kb-api` reads besides its database URL. TLS is the job of a reverse proxy, so the default
/// is loopback only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiSettings {
    pub listen: SocketAddr,
    /// The longest a query may run, in milliseconds: the cap on `deadline_ms` and the deadline of a
    /// query that names none. Enforced by the database as `statement_timeout`.
    pub query_max_ms: u64,
}

impl ApiSettings {
    /// # Errors
    /// [`ConfigError::Invalid`] when a variable is set but is not an address, or not a positive number.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let listen = lookup(LISTEN_VAR)
            .unwrap_or_else(|| DEFAULT_LISTEN.to_owned())
            .parse()
            .map_err(|_| ConfigError::Invalid(LISTEN_VAR))?;
        let query_max_ms = match lookup(QUERY_MAX_VAR) {
            None => DEFAULT_QUERY_MAX_MS,
            Some(text) => text
                .parse::<u64>()
                .ok()
                .filter(|ms| *ms > 0)
                .ok_or(ConfigError::Invalid(QUERY_MAX_VAR))?,
        };
        Ok(Self {
            listen,
            query_max_ms,
        })
    }

    /// # Errors
    /// See [`ApiSettings::from_lookup`].
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: [&str; 3] = [
        "KB_OWNER_DATABASE_URL",
        "KB_API_DATABASE_URL",
        "KB_WORKER_DATABASE_URL",
    ];
    const SECRET_HOST: &str = "db-host-that-must-not-leak.example.invalid";

    fn lookup_without(missing: &'static str) -> impl Fn(&str) -> Option<String> {
        move |name| (name != missing).then(|| format!("postgres://{name}@{SECRET_HOST}:5432/kb"))
    }

    #[test]
    fn all_three_urls_present_is_ok() {
        let config = Config::from_lookup(lookup_without("OTHER")).unwrap();
        assert!(config.owner.expose().contains("KB_OWNER_DATABASE_URL"));
        assert!(config.api.expose().contains("KB_API_DATABASE_URL"));
        assert!(config.worker.expose().contains("KB_WORKER_DATABASE_URL"));
    }

    #[test]
    fn each_missing_url_is_an_error_that_names_the_variable() {
        for name in NAMES {
            let err = Config::from_lookup(lookup_without(name)).unwrap_err();
            assert_eq!(err, ConfigError::Missing(name));
            assert!(err.to_string().contains(name));
        }
    }

    #[test]
    fn an_empty_value_counts_as_missing() {
        let err = Config::from_lookup(|name| {
            Some(if name == "KB_API_DATABASE_URL" {
                String::new()
            } else {
                "x".into()
            })
        })
        .unwrap_err();
        assert_eq!(err, ConfigError::Missing("KB_API_DATABASE_URL"));
    }

    #[test]
    fn the_api_and_the_worker_each_need_only_their_own_url() {
        let only = |var: &'static str| {
            move |name: &str| (name == var).then(|| "postgres://x@127.0.0.1/kb".to_owned())
        };
        assert!(DatabaseUrl::from_lookup(API_VAR, only(API_VAR)).is_ok());
        assert_eq!(
            DatabaseUrl::api_from_lookup(only(WORKER_VAR)).unwrap_err(),
            ConfigError::Missing(API_VAR)
        );
        assert_eq!(
            DatabaseUrl::worker_from_lookup(only(API_VAR)).unwrap_err(),
            ConfigError::Missing(WORKER_VAR)
        );
        assert!(DatabaseUrl::worker_from_lookup(only(WORKER_VAR)).is_ok());
        assert!(DatabaseUrl::api_from_lookup(|_| Some(String::new())).is_err());
    }

    fn settings(pairs: &[(&str, &str)]) -> Result<ApiSettings, ConfigError> {
        ApiSettings::from_lookup(|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn the_api_listens_on_loopback_and_caps_queries_at_five_seconds_by_default() {
        let s = settings(&[]).unwrap();
        assert_eq!(s.listen.to_string(), "127.0.0.1:8080");
        assert_eq!(s.query_max_ms, 5000);
    }

    #[test]
    fn the_listen_address_and_the_query_cap_can_be_set() {
        let s = settings(&[
            ("KB_API_LISTEN", "0.0.0.0:9000"),
            ("KB_QUERY_MAX_MS", "250"),
        ])
        .unwrap();
        assert_eq!(s.listen.to_string(), "0.0.0.0:9000");
        assert_eq!(s.query_max_ms, 250);
    }

    #[test]
    fn a_bad_listen_address_or_cap_is_an_error_that_does_not_echo_the_value() {
        for pairs in [
            &[("KB_API_LISTEN", "secret-looking-host")][..],
            &[("KB_API_LISTEN", "")],
            &[("KB_QUERY_MAX_MS", "0")],
            &[("KB_QUERY_MAX_MS", "abc")],
            &[("KB_QUERY_MAX_MS", "")],
        ] {
            let err = settings(pairs).unwrap_err();
            assert!(matches!(err, ConfigError::Invalid(_)), "{pairs:?}");
            assert!(!err.to_string().contains("secret-looking-host"));
        }
    }

    #[test]
    fn debug_output_does_not_contain_a_url() {
        let config = Config::from_lookup(lookup_without("OTHER")).unwrap();
        let shown = format!("{config:?}");
        assert!(!shown.contains(SECRET_HOST), "{shown}");
        assert!(!shown.contains("postgres://"), "{shown}");
        let url = DatabaseUrl::from_lookup("KB_API_DATABASE_URL", lookup_without("OTHER")).unwrap();
        assert!(!format!("{url:?}").contains(SECRET_HOST));
    }
}
