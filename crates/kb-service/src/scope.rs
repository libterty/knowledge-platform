//! The tenant a request may touch. It comes from the server, never from the request body.

/// The tenant of the authenticated client, derived on the server.
///
/// Every function in `db` takes one as its first argument and puts its tenant in the query. There
/// is no public constructor: the authentication layer (a later phase) builds it from the client
/// row that matches the token hash. Nothing builds one from an email address or a request field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TenantScope {
    tenant_key: String,
}

impl TenantScope {
    // Unused until the authentication layer of the next phase calls it; the tests call it today.
    #[allow(dead_code)]
    pub(crate) fn new(tenant_key: impl Into<String>) -> Self {
        Self {
            tenant_key: tenant_key.into(),
        }
    }

    /// For the integration tests under `tests/`, which cannot reach `pub(crate)`. Only built with
    /// the `db-tests` feature.
    #[cfg(feature = "db-tests")]
    #[must_use]
    pub fn for_tests(tenant_key: &str) -> Self {
        Self::new(tenant_key)
    }

    #[must_use]
    pub fn tenant_key(&self) -> &str {
        &self.tenant_key
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_carries_the_tenant_key() {
        assert_eq!(TenantScope::new("tenant-a").tenant_key(), "tenant-a");
    }
}
