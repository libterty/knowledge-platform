//! Database settings, read from the environment.
//!
//! There is one URL per database identity. A missing or empty value is an error: the service never
//! falls back to a default connection. `Debug` never prints a URL.

use std::fmt;

const OWNER_VAR: &str = "KB_OWNER_DATABASE_URL";
const API_VAR: &str = "KB_API_DATABASE_URL";
const WORKER_VAR: &str = "KB_WORKER_DATABASE_URL";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// The named environment variable is not set, or is empty.
    Missing(&'static str),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "environment variable {name} is not set"),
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
    fn debug_output_does_not_contain_a_url() {
        let config = Config::from_lookup(lookup_without("OTHER")).unwrap();
        let shown = format!("{config:?}");
        assert!(!shown.contains(SECRET_HOST), "{shown}");
        assert!(!shown.contains("postgres://"), "{shown}");
        let url = DatabaseUrl::from_lookup("KB_API_DATABASE_URL", lookup_without("OTHER")).unwrap();
        assert!(!format!("{url:?}").contains(SECRET_HOST));
    }
}
