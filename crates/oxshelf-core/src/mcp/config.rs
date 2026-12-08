//! Validated MCP settings and discovery URLs.

use crate::config::{ConfigError, OxShelfConfig, bool_setting};
use laravel_rust_mcp_oauth::protocol::metadata::Urls;
use url::Url;

/// Supported tool scopes in discovery order. The protocol adds `offline_access`.
pub const SUPPORTED_SCOPES: [&str; 3] = ["mcp:read", "mcp:write", "mcp:delete"];

/// MCP server settings, parsed alongside the wiki configuration.
///
/// ```
/// use oxshelf_core::config::OxShelfConfig;
/// let config = OxShelfConfig::from_pairs([("APP_ENV", "local"), ("MCP_OAUTH_DCR", "false")])?;
/// assert!(config.mcp().enabled && !config.mcp().dcr);
/// # Ok::<(), oxshelf_core::config::ConfigError>(())
/// ```
#[derive(Clone, Debug)]
pub struct McpConfig {
    /// Enable OAuth discovery and MCP access.
    pub enabled: bool,
    /// Allow dynamic client registration.
    pub dcr: bool,
    /// Allow client identifier metadata documents.
    pub cimd: bool,
    /// Access token lifetime in seconds.
    pub access_ttl_seconds: u32,
    /// Refresh token lifetime in days.
    pub refresh_days: u32,
    /// Refresh retry window in seconds.
    pub refresh_grace_seconds: u32,
    /// Authorization code lifetime in seconds.
    pub code_ttl_seconds: u32,
    /// Pending approval lifetime in seconds.
    pub pending_ttl_seconds: u32,
    /// Client metadata cache lifetime in hours.
    pub metadata_cache_hours: u32,
    /// Maximum stale metadata age after cache expiry, in hours.
    pub metadata_max_stale_hours: u32,
    /// Retention for expired or revoked records, in days.
    pub retention_days: u32,
    /// Prefix on generated OAuth credentials.
    pub token_prefix: String,
    /// Prefix on dynamic client identifiers.
    pub client_id_prefix: String,
    /// Authorization attempts per hour.
    pub authorizations_per_hour: u32,
    /// Registration attempts per hour.
    pub registrations_per_hour: u32,
    /// Token requests per minute.
    pub tokens_per_minute: u32,
    /// Approval attempts per hour.
    pub approvals_per_hour: u32,
    /// Additional canonical browser origins.
    pub allowed_origins: Vec<String>,
}

impl McpConfig {
    pub(crate) fn parse<'a>(get: impl Fn(&str) -> Option<&'a str>) -> Result<Self, ConfigError> {
        let positive = |key, default| {
            get(key).map_or(Ok(default), |value| {
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or(ConfigError::Invalid(key))
            })
        };
        let prefix = |key, default| {
            let value = get(key).unwrap_or(default);
            if !(1..=64).contains(&value.len())
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err(ConfigError::Invalid(key));
            }
            Ok(value.to_owned())
        };
        Ok(Self {
            enabled: bool_setting(get("MCP_ENABLED"), "MCP_ENABLED", true)?,
            dcr: bool_setting(get("MCP_OAUTH_DCR"), "MCP_OAUTH_DCR", true)?,
            cimd: bool_setting(get("MCP_OAUTH_CIMD"), "MCP_OAUTH_CIMD", true)?,
            access_ttl_seconds: positive("MCP_OAUTH_ACCESS_TTL", 3600)?,
            refresh_days: positive("MCP_OAUTH_REFRESH_DAYS", 180)?,
            refresh_grace_seconds: positive("MCP_OAUTH_REFRESH_GRACE", 120)?,
            code_ttl_seconds: positive("MCP_OAUTH_CODE_TTL", 300)?,
            pending_ttl_seconds: positive("MCP_OAUTH_PENDING_TTL", 1800)?,
            metadata_cache_hours: positive("MCP_OAUTH_METADATA_CACHE_HOURS", 24)?,
            metadata_max_stale_hours: positive("MCP_OAUTH_METADATA_MAX_STALE_HOURS", 168)?,
            retention_days: positive("MCP_OAUTH_RETENTION_DAYS", 90)?,
            token_prefix: prefix("MCP_OAUTH_TOKEN_PREFIX", "oxshelf_")?,
            client_id_prefix: prefix("MCP_OAUTH_CLIENT_ID_PREFIX", "oxshelf_c_")?,
            authorizations_per_hour: positive("MCP_OAUTH_AUTHORIZATIONS_PER_HOUR", 60)?,
            registrations_per_hour: positive("MCP_OAUTH_REGISTRATIONS_PER_HOUR", 30)?,
            tokens_per_minute: positive("MCP_OAUTH_TOKENS_PER_MINUTE", 60)?,
            approvals_per_hour: positive("MCP_OAUTH_APPROVALS_PER_HOUR", 10)?,
            allowed_origins: origins(get("MCP_ALLOWED_ORIGINS").unwrap_or_default())?,
        })
    }

    /// Rejects insecure transport at MCP startup outside local and testing environments.
    pub fn validate_https(&self, app_url: &str, app_env: &str) -> Result<(), ConfigError> {
        if self.enabled
            && !matches!(app_env, "local" | "testing")
            && !Url::parse(app_url).is_ok_and(|url| url.scheme() == "https" && url.host().is_some())
        {
            return Err(ConfigError::Invalid("APP_URL (MCP requires HTTPS)"));
        }
        Ok(())
    }
}

fn origins(value: &str) -> Result<Vec<String>, ConfigError> {
    let bad = ConfigError::Invalid("MCP_ALLOWED_ORIGINS");
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    value
        .split(',')
        .map(|value| {
            let value = value.trim();
            let authority = value
                .strip_prefix("https://")
                .or_else(|| value.strip_prefix("http://"))
                .ok_or(ConfigError::Invalid("MCP_ALLOWED_ORIGINS"))?;
            if authority.is_empty()
                || authority.contains(['/', '\\', '?', '#', '@'])
                || authority.ends_with(':')
                || authority.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(ConfigError::Invalid("MCP_ALLOWED_ORIGINS"));
            }
            let url = Url::parse(value).map_err(|_| ConfigError::Invalid("MCP_ALLOWED_ORIGINS"))?;
            Ok(url.origin().ascii_serialization())
        })
        .collect::<Result<Vec<_>, _>>()
        .and_then(|origins| {
            if origins.iter().any(|origin| origin == "null") {
                Err(bad)
            } else {
                Ok(origins)
            }
        })
}

/// Builds discovery and endpoint URLs from the configured public mount.
pub fn urls(config: &OxShelfConfig) -> Urls {
    Urls::new(config.app_url().as_str(), "/mcp", "/oauth")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_mount_aware_urls() -> Result<(), ConfigError> {
        let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.example.test/kb/")])?;
        let mcp = config.mcp();
        assert!(mcp.enabled && mcp.cimd && mcp.dcr);
        assert_eq!(mcp.token_prefix, "oxshelf_");
        assert_eq!(mcp.client_id_prefix, "oxshelf_c_");
        assert_eq!(mcp.access_ttl_seconds, 3600);
        assert_eq!(mcp.refresh_grace_seconds, 120);
        let urls = urls(&config);
        assert_eq!(urls.issuer, "https://wiki.example.test/kb");
        assert_eq!(urls.resource, "https://wiki.example.test/kb/mcp");
        assert_eq!(urls.token, "https://wiki.example.test/kb/oauth/token");
        assert_eq!(
            urls.resource_metadata,
            "https://wiki.example.test/.well-known/oauth-protected-resource/kb/mcp"
        );
        Ok(())
    }

    #[test]
    fn validates_origins_prefixes_and_lifetimes() -> Result<(), ConfigError> {
        for origin in [
            "https://agent.example.test/",
            "https://agent.example.test/open",
            "https://agent.example.test?",
            "https://agent.example.test#",
            "https://@agent.example.test",
            "https://agent.example.test:",
            "https://agent.example.test:65536",
            "https://",
            "https://agent.example.test\\path",
            "https://agent.example.test,",
            "https:/agent.example.test",
            "null",
            "*",
        ] {
            assert!(
                OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("MCP_ALLOWED_ORIGINS", origin)]).is_err(),
                "{origin}"
            );
        }
        let config = OxShelfConfig::from_pairs([
            ("APP_ENV", "testing"),
            (
                "MCP_ALLOWED_ORIGINS",
                " https://Agent.Example.test:443, http://[::1]:8080 ",
            ),
            ("MCP_OAUTH_ACCESS_TTL", "120"),
            ("MCP_OAUTH_CLIENT_ID_PREFIX", "wiki-test_"),
            ("MCP_OAUTH_CIMD", "false"),
        ])?;
        assert_eq!(
            config.mcp().allowed_origins,
            ["https://agent.example.test", "http://[::1]:8080"]
        );
        assert_eq!(config.mcp().access_ttl_seconds, 120);
        assert!(!config.mcp().cimd);
        for (key, value) in [
            ("MCP_OAUTH_CODE_TTL", "0"),
            ("MCP_OAUTH_REFRESH_DAYS", "-1"),
            ("MCP_OAUTH_APPROVALS_PER_HOUR", "0"),
            ("MCP_OAUTH_TOKEN_PREFIX", "https://"),
            ("MCP_OAUTH_CLIENT_ID_PREFIX", ""),
            ("MCP_ENABLED", "maybe"),
        ] {
            assert!(
                OxShelfConfig::from_pairs([("APP_ENV", "testing"), (key, value)]).is_err(),
                "{key}"
            );
        }
        Ok(())
    }

    #[test]
    fn enforces_https_only_at_explicit_production_config_or_mcp_boot() -> Result<(), ConfigError> {
        let http = "http://localhost/kb";
        let config = OxShelfConfig::from_pairs([("APP_URL", http), ("APP_ENV", "local")])?;
        assert!(config.mcp().validate_https(http, "").is_err());
        assert!(config.mcp().validate_https(http, "staging").is_err());
        assert!(config.mcp().validate_https(http, "local").is_ok());
        assert!(config.mcp().validate_https(http, "testing").is_ok());
        assert!(OxShelfConfig::from_pairs([("APP_URL", http), ("APP_ENV", "production")]).is_err());
        assert!(
            OxShelfConfig::from_pairs([
                ("APP_URL", http),
                ("APP_ENV", "production"),
                ("MCP_ENABLED", "false")
            ])
            .is_ok()
        );
        Ok(())
    }
}
