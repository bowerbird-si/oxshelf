//! OxShelf's database boot, Laravel facade and mounted wiki web application.
#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod assets;
pub mod cli;
mod domain_repository;
mod telemetry;
pub use assets::RuntimeAssets;
pub use telemetry::init_telemetry;
mod theme_migrate;
mod web;
pub use web::{WebApp, web_router};

use laravel::{Application, config::Env, foundation::StartupError};
use oxshelf_cache::{CacheStore, FileCache, FileSessions, MemoryCache, SessionStore};
use oxshelf_core::{
    config::{ConfigError, OxShelfConfig},
    repository::Repository,
    schema::{Baseline, MigrationError},
};
use oxshelf_lang::Catalogs;
use oxshelf_mail::{MailConfig, MailTransport};
use std::path::Path;
use std::{sync::Arc, time::Duration};

/// Package version compiled into this binary.
///
/// ```
/// assert!(!oxshelf::version().is_empty());
/// ```
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Configured application services.
pub struct Services {
    /// Read-only runtime assets, shared with the web application.
    pub assets: Arc<RuntimeAssets>,
    /// Loaded translations for the application and its active theme.
    pub translations: Catalogs,
    /// Configured application cache.
    pub cache: Box<dyn CacheStore>,
    /// Configured file sessions.
    pub sessions: Box<dyn SessionStore>,
    /// Configured mail transport.
    pub mail: Box<dyn MailTransport>,
}

impl Services {
    /// Loads the adapters relative to an application directory.
    ///
    /// M0 supports `file` and `array` cache, and `file` sessions.
    pub fn load(config: &OxShelfConfig, root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let locale = config.get("APP_LANG").unwrap_or("en");
        let theme = config.get("APP_THEME").filter(|theme| !theme.is_empty());
        if theme.is_some_and(|theme| {
            !theme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        }) {
            return Err(ConfigError::Invalid("APP_THEME").into());
        }
        let theme_path = theme.map(|theme| root.join("themes").join(theme).join("lang"));
        let assets = RuntimeAssets::resolve(root)?;
        let translations = Catalogs::load(assets.root().join("lang"), theme_path.as_deref(), locale)?;
        let cache: Box<dyn CacheStore> = match config.get("CACHE_DRIVER").unwrap_or("file") {
            "file" => Box::new(FileCache::new(root.join("storage/framework/cache/data"))),
            "array" => Box::new(MemoryCache::default()),
            _ => return Err(ConfigError::Invalid("CACHE_DRIVER").into()),
        };
        if !matches!(config.get("SESSION_DRIVER"), Some("file") | None) {
            return Err(ConfigError::Invalid("SESSION_DRIVER").into());
        }
        let seconds = config
            .get("SESSION_LIFETIME")
            .unwrap_or("120")
            .parse::<u64>()
            .ok()
            .and_then(|minutes| minutes.checked_mul(60))
            .filter(|seconds| *seconds > 0)
            .ok_or(ConfigError::Invalid("SESSION_LIFETIME"))?;
        let sessions = Box::new(FileSessions::new(
            root.join("storage/framework/sessions"),
            Duration::from_secs(seconds),
        ));
        let mail = MailConfig::from_env(|key| config.get(key)).and_then(|cfg| cfg.transport())?;
        Ok(Self {
            assets,
            translations,
            cache,
            sessions,
            mail,
        })
    }
}

/// Opens the database, installs or recognizes the baseline, and returns a repository.
pub async fn boot_database(config: &OxShelfConfig) -> Result<(Repository, Baseline), MigrationError> {
    Repository::boot(config).await
}

/// Validates the database prerequisites for serving GitHub-only sign-in.
///
/// Run this after database boot and before accepting traffic. The CLI remains available
/// so the operator can replace the default administrator account.
///
/// ```no_run
/// # async fn example(config: &oxshelf_core::config::OxShelfConfig, repo: &oxshelf_core::repository::Repository) -> oxshelf_core::DomainResult<()> {
/// oxshelf::validate_server_auth(config, repo).await?;
/// # Ok(())
/// # }
/// ```
pub async fn validate_server_auth(
    config: &OxShelfConfig,
    repo: &Repository,
) -> oxshelf_core::DomainResult<()> {
    let social = config.social();
    if social.github_login_only() {
        if repo
            .verify_standard_credentials("admin@admin.com", "password")
            .await?
            .is_some()
        {
            return Err(oxshelf_core::DomainError::Invalid(
                "GitHub-only mode refuses the default credentials for admin@admin.com. Run bookstack:create-admin --initial or delete the account.",
            ));
        }
        if social.github_allowed_orgs().is_empty()
            && social
                .driver(oxshelf_core::config::SocialDriver::Github)
                .auto_register
        {
            log::warn!(
                "GitHub-only mode with GITHUB_AUTO_REGISTER=true and no GITHUB_ALLOWED_ORGS allows registration by any GitHub account"
            );
        }
    }
    Ok(())
}

/// Returns a startup warning when `mfa_values` rows exist in the database while `APP_KEY` is absent.
pub async fn startup_mfa_warning(config: &OxShelfConfig, repo: &Repository) -> Option<String> {
    if config.app_key().is_some() {
        return None;
    }
    let count = oxshelf_core::access::mfa::MfaValueRepo::new(repo)
        .count_rows()
        .await
        .ok()?;
    (count > 0).then(|| {
        format!(
            "Warning: {count} mfa_values row(s) exist in the database, but APP_KEY is not configured; MFA enrollment and verification will fail closed until APP_KEY is set."
        )
    })
}

/// Returns startup warnings whenever any SSO debug-dump flag is enabled (threat-model T24).
pub fn startup_dump_warnings(config: &OxShelfConfig) -> Vec<String> {
    let mut warnings = Vec::new();
    if config.oidc().dump_user_details {
        warnings.push(
            "Warning: OIDC_DUMP_USER_DETAILS is enabled; OIDC callbacks will return validated claims JSON instead of completing sign-in. Disable in production."
                .to_owned(),
        );
    }
    if config.saml2().dump_user_details {
        warnings.push(
            "Warning: SAML2_DUMP_USER_DETAILS is enabled; SAML2 callbacks will return validated attributes JSON instead of completing sign-in. Disable in production."
                .to_owned(),
        );
    }
    if config.ldap().dump_user_details {
        warnings.push(
            "Warning: LDAP_DUMP_USER_DETAILS is enabled; LDAP logins will return user details JSON instead of completing sign-in. Disable in production."
                .to_owned(),
        );
    }
    if config.ldap().dump_user_groups {
        warnings.push(
            "Warning: LDAP_DUMP_USER_GROUPS is enabled; LDAP logins will return group trace JSON instead of completing sign-in. Disable in production."
                .to_owned(),
        );
    }
    if config.ldap().tls_insecure {
        warnings.push(
            "Warning: LDAP_TLS_INSECURE is enabled; LDAP TLS certificate verification is disabled. Disable in production."
                .to_owned(),
        );
    }
    if config
        .saml2()
        .overrides
        .security
        .as_ref()
        .is_some_and(|sec| sec.reject_deprecated_algorithm == Some(false))
    {
        warnings.push(
            "Warning: SAML2_ONELOGIN_OVERRIDES sets security.rejectDeprecatedAlgorithm=false; deprecated SHA-1 algorithms remain rejected by OxShelf's SAML2 verifier."
                .to_owned(),
        );
    }
    warnings
}

/// Builds a Laravel application with a liveness endpoint at `<mount>/status`.
///
/// The framework does not reinterpret BookStack's `.env`. OxShelf owns the
/// configuration mapping and the status route does not query the database.
///
/// ```
/// use oxshelf_core::config::OxShelfConfig;
/// let config = OxShelfConfig::from_pairs([("APP_URL", "https://wiki.example.test/kb")])?;
/// let app = oxshelf::application(&config)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn application(config: &OxShelfConfig) -> Result<Application, StartupError> {
    let mount = config.mount_path().to_owned();
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "production")]))
        .with_routing(move |routing, _| {
            routing.health(&format!("{mount}/status"));
        })
        .try_create()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn status_only_at_the_configured_mount() -> Result<(), Box<dyn std::error::Error>> {
        let config = OxShelfConfig::from_pairs([("APP_ENV", "testing"), ("APP_URL", "http://localhost/kb")])?;
        let app = application(&config)?;
        app.boot()
            .await
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        let router = app.into_router();
        let mounted = router
            .clone()
            .oneshot(Request::builder().uri("/kb/status").body(Body::empty())?)
            .await?;
        assert_eq!(mounted.status(), StatusCode::OK);
        let root = router
            .oneshot(Request::builder().uri("/status").body(Body::empty())?)
            .await?;
        assert_eq!(root.status(), StatusCode::NOT_FOUND);
        Ok(())
    }
}
